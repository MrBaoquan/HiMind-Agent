use super::{Contract, Delivery, DeliveryStatus, Intent, Rule, Target};
use crate::agent_core_contracts::LocalRunStatus;
use crate::approval::manager::ApprovalManager;
use crate::capability::{
    plugin,
    service::CapabilityGateway,
    types::{InvocationContext, InvocationSource},
};
use crate::channels::contracts::ConversationKind;
use crate::store::{atomic_file, local_runs::LocalRunLedger, paths::agent_home};
use crate::workflow::{
    InstalledWorkflow, WorkflowPackage, WorkflowRunner, WorkflowStep, WorkflowStore,
};
use crate::workspace_registry::{normalize_path, Registry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Rules = BTreeMap<String, Rule>;
const RUN_PREFIX: &str = "workflow_run_channel-workflow-";
const MAX_VALIDITY_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::channels) struct Configure {
    pub conversation_id: String,
    pub sender_id: String,
    execute_command: String,
    status_command: String,
    valid_until_ms: i64,
    project_id: String,
    workspace_id: String,
    git_ref: String,
    workflow_id: String,
    input: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TriggerManifest {
    schema_version: String,
    step_id: String,
    project_subdirectory: String,
    input_schema: Value,
    write_parameters: Vec<String>,
    acceptance: BTreeMap<String, Value>,
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn rules_path() -> PathBuf {
    agent_home().join("data/channel-workflow-rules.json")
}

fn rules(path: &Path) -> Result<Rules> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn save(path: &Path, rows: &Rules) -> Result<()> {
    Ok(atomic_file::atomic_write(
        path,
        &serde_json::to_vec_pretty(rows)?,
    )?)
}

fn require_current(rule: &Rule) -> Result<()> {
    if !rule.is_current(now_ms()) {
        return Err("CHANNEL_WORKFLOW_RULE_INACTIVE".into());
    }
    ApprovalManager::global().verify_subject_approval(&rule.approval_id, &rule.subject()?)?;
    super::super::stream::supervisor::check_workflow_subscription(&rule.contract)?;
    Ok(())
}

fn workspace(project_id: &str, workspace_id: &str) -> Result<String> {
    let registry = Registry::load()?;
    let project = registry
        .project(project_id)
        .filter(|project| project.status != "archived")
        .ok_or("CHANNEL_WORKFLOW_PROJECT_UNAVAILABLE")?;
    let binding = registry
        .workspaces
        .iter()
        .find(|binding| binding.id == workspace_id && binding.project_id == project.id)
        .ok_or("CHANNEL_WORKFLOW_WORKSPACE_UNAVAILABLE")?;
    let path = normalize_path(&binding.path)?;
    if !Path::new(&path).is_dir() || registry.path_owner(&path) != project.id {
        return Err("CHANNEL_WORKFLOW_WORKSPACE_UNAVAILABLE".into());
    }
    let top = git(Path::new(&path), &["rev-parse", "--show-toplevel"])?;
    if normalize_path(&top)? != path {
        return Err("CHANNEL_WORKFLOW_WORKSPACE_MUST_BE_GIT_ROOT".into());
    }
    Ok(path)
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = crate::runtime::process::hidden_command("git")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .args(args)
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(format!("CHANNEL_WORKFLOW_GIT_FAILED: {}", args[0]).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn commit(root: &str, reference: &str) -> Result<String> {
    if !(reference.starts_with("refs/heads/")
        || reference.starts_with("refs/remotes/")
        || reference.starts_with("refs/tags/"))
    {
        return Err("CHANNEL_WORKFLOW_TRUSTED_GIT_REF_REQUIRED".into());
    }
    git(Path::new(root), &["check-ref-format", reference])?;
    git(
        Path::new(root),
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )
}

fn manifest(package: &WorkflowPackage) -> Result<TriggerManifest> {
    let config: TriggerManifest =
        serde_json::from_slice(&fs::read(package.source_root.join("channel-trigger.json"))?)?;
    if config.schema_version != "workflow_channel_trigger.v1"
        || config.acceptance.is_empty()
        || config.write_parameters.is_empty()
        || config
            .acceptance
            .values()
            .any(|value| value.is_null() || value.is_array() || value.is_object())
        || !relative_directory(&config.project_subdirectory)
    {
        return Err("CHANNEL_WORKFLOW_MANIFEST_INVALID".into());
    }
    Ok(config)
}

fn relative_directory(path: &str) -> bool {
    path == "."
        || (!path.is_empty()
            && Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_))))
}

fn provider_digest(
    gateway: &CapabilityGateway,
    package: &WorkflowPackage,
    manifest: &TriggerManifest,
) -> Result<(String, String)> {
    let available = gateway.list_capabilities(&InvocationContext::new(
        InvocationSource::Workflow,
        "channel-workflow",
    ))?;
    let mut inventory = BTreeMap::new();
    let mut action = None;
    if !package.capability_alternatives.is_empty() || package.candidate.is_none() {
        return Err("CHANNEL_WORKFLOW_GRAPH_UNSUPPORTED".into());
    }
    for step in &package.steps {
        if step.runtime.is_some()
            || step.loop_config.is_some()
            || step.delegate.is_some()
            || step.role_id != ""
            || step.when.is_some()
            || step.fail_when.is_some()
            || step.input.as_object().is_none_or(|input| !input.is_empty())
        {
            return Err("CHANNEL_WORKFLOW_GRAPH_UNSUPPORTED".into());
        }
        let descriptor = available
            .iter()
            .find(|descriptor| descriptor.id == step.capability_id)
            .ok_or("CHANNEL_WORKFLOW_CAPABILITY_UNAVAILABLE")?;
        let owner = descriptor.owner_id();
        if step.id == manifest.step_id {
            if !step.approval_required
                || step.candidate_action != "require"
                || owner.is_none()
                || package
                    .steps
                    .iter()
                    .any(|candidate| candidate.depends_on.contains(&step.id))
            {
                return Err("CHANNEL_WORKFLOW_ACTION_MUST_BE_FINAL_AND_APPROVED".into());
            }
            action = Some(step.capability_id.clone());
        } else if step.approval_required
            || descriptor.approval_required
            || descriptor.dashboard_provider
            || !matches!(
                step.risk_level.as_str(),
                "process" | "local_write" | "read_only"
            )
            || !matches!(
                descriptor.risk_level.as_str(),
                "process" | "local_write" | "read_only" | "R1"
            )
        {
            return Err("CHANNEL_WORKFLOW_ADDITIONAL_WRITE".into());
        }
        let artifact = if let Some(owner) = owner {
            let plugin = plugin::find_plugin(owner)?
                .filter(|row| row.enabled && row.status == "installed")
                .ok_or("CHANNEL_WORKFLOW_PROVIDER_UNAVAILABLE")?;
            json!([
                owner,
                plugin.version,
                crate::workflow::package_digest(&plugin::plugin_execution_dir(&plugin))?
            ])
        } else {
            if descriptor.source_kind() != "core" {
                return Err("CHANNEL_WORKFLOW_PROVIDER_UNAVAILABLE".into());
            }
            json!(["core", descriptor.version])
        };
        inventory.insert(
            &step.capability_id,
            json!([artifact, descriptor.input_schema]),
        );
    }
    let capability = action.ok_or("CHANNEL_WORKFLOW_ACTION_UNAVAILABLE")?;
    Ok((capability, super::hash(&inventory)?))
}

fn verify_input(manifest: &TriggerManifest, input: &BTreeMap<String, Value>) -> Result<()> {
    if input.keys().any(|key| {
        matches!(
            key.as_str(),
            "project_root"
                | "source_root"
                | "workspace_root"
                | "repository_root"
                | "artifact_dir"
                | "candidate"
                | "execution"
                | "entrypoint"
                | "exitpoint"
                | "execution_overrides"
                | "workflow_context"
                | "development_checkpoint"
        ) || key.starts_with('_')
    }) {
        return Err("CHANNEL_WORKFLOW_RESERVED_PARAMETER".into());
    }
    crate::capability::service::validate_capability_input_schema(
        &manifest.input_schema,
        &json!(input),
    )
}

fn verify_target(
    gateway: &CapabilityGateway,
    target: &Target,
) -> Result<(InstalledWorkflow, TriggerManifest)> {
    let workspace = workspace(&target.project_id, &target.workspace_id)?;
    if workspace != target.workspace_path || commit(&workspace, &target.git_ref)? != target.commit {
        return Err("CHANNEL_WORKFLOW_GIT_OR_WORKSPACE_CHANGED".into());
    }
    let item = WorkflowStore::open_default()?.load_enabled_for_run(&target.workflow_id)?;
    let manifest = manifest(&item.package)?;
    let (action, providers) = provider_digest(gateway, &item.package, &manifest)?;
    if item.package.version != target.workflow_version
        || item.package_digest != target.workflow_digest
        || crate::workflow::package_digest(&item.package.source_root)? != target.workflow_digest
        || manifest.step_id != target.step_id
        || action != target.capability_id
        || providers != target.provider_digest
    {
        return Err("CHANNEL_WORKFLOW_INSTALLATION_CHANGED".into());
    }
    verify_input(&manifest, &target.input)?;
    Ok((item, manifest))
}

pub(in crate::channels) fn configure(
    gateway: &CapabilityGateway,
    owner: &str,
    subscription_id: String,
    subscription_revision: u64,
    request: Configure,
) -> Result<Value> {
    let expires = request.valid_until_ms;
    let now = now_ms();
    if expires <= now || expires > now + MAX_VALIDITY_MS {
        return Err("CHANNEL_WORKFLOW_VALIDITY_INVALID".into());
    }
    let root = workspace(&request.project_id, &request.workspace_id)?;
    let commit = commit(&root, &request.git_ref)?;
    let item = WorkflowStore::open_default()?.load_enabled_for_run(&request.workflow_id)?;
    let spec = manifest(&item.package)?;
    verify_input(&spec, &request.input)?;
    let (action, provider_digest) = provider_digest(gateway, &item.package, &spec)?;
    let contract = Contract {
        owner: owner.into(),
        subscription_id,
        subscription_revision,
        conversation_id: request.conversation_id,
        sender_id: request.sender_id,
        execute_command: request.execute_command,
        status_command: request.status_command,
        valid_until_ms: expires,
        target: Target {
            project_id: request.project_id,
            workspace_id: request.workspace_id,
            workspace_path: root,
            git_ref: request.git_ref,
            commit,
            workflow_id: request.workflow_id,
            workflow_version: item.package.version,
            workflow_digest: item.package_digest,
            step_id: spec.step_id,
            capability_id: action,
            provider_digest,
            input: request.input,
        },
    };
    contract.validate()?;
    let id = format!(
        "channel-rule-{}",
        super::hash(&(
            owner,
            &contract.subscription_id,
            &contract.conversation_id,
            &contract.sender_id,
            &contract.target.workflow_id
        ))?
    );
    let path = rules_path();
    let _lock = atomic_file::lock(&path)?;
    let mut rows = rules(&path)?;
    if rows.values().any(|rule| {
        rule.id != id
            && !rule.approval_id.is_empty()
            && rule.contract.valid_until_ms > now
            && rule.contract.subscription_id == contract.subscription_id
            && rule.contract.conversation_id == contract.conversation_id
            && rule.contract.sender_id == contract.sender_id
            && [
                &rule.contract.execute_command,
                &rule.contract.status_command,
            ]
            .iter()
            .any(|command| {
                **command == contract.execute_command || **command == contract.status_command
            })
    }) {
        return Err("CHANNEL_WORKFLOW_COMMAND_ALREADY_CONFIGURED".into());
    }
    let revision = rows
        .get(&id)
        .map_or(Some(1), |row| row.revision.checked_add(1))
        .ok_or("CHANNEL_WORKFLOW_RULE_REVISION_INVALID")?;
    let mut rule = Rule {
        id: id.clone(),
        revision,
        approval_id: String::new(),
        activated_ms: None,
        contract,
    };
    let fact = ApprovalManager::global().begin_subject_approval(
        rule.subject()?,
        "批准会话触发固定 Workflow".into(),
        format!(
            "指定发送者发送完整触发口令时，允许对以下固定目标执行一次。\n{}",
            serde_json::to_string_pretty(&rule.contract)?
        ),
    )?;
    rule.approval_id = fact.id;
    rows.insert(id, rule.clone());
    save(&path, &rows)?;
    view(&rule)
}

fn view(rule: &Rule) -> Result<Value> {
    let subject = rule.subject()?;
    let approval = ApprovalManager::global()
        .subject_approval_fact(&rule.approval_id)?
        .filter(|fact| fact.subject.as_ref() == Some(&subject))
        .map(|fact| fact.status);
    Ok(
        json!({"id": rule.id, "contract":rule.contract, "active":rule.is_current(now_ms()), "approval": approval}),
    )
}

pub(in crate::channels) fn change(
    gateway: &CapabilityGateway,
    owner: &str,
    subscription_id: &str,
    id: &str,
    enable: bool,
) -> Result<Value> {
    let path = rules_path();
    let _lock = atomic_file::lock(&path)?;
    let mut rows = rules(&path)?;
    let rule = rows
        .get_mut(id)
        .filter(|rule| {
            rule.contract.owner == owner && rule.contract.subscription_id == subscription_id
        })
        .ok_or("CHANNEL_WORKFLOW_RULE_NOT_FOUND")?;
    if enable {
        super::super::stream::supervisor::check_workflow_subscription(&rule.contract)?;
        ApprovalManager::global().verify_subject_approval(&rule.approval_id, &rule.subject()?)?;
        verify_target(gateway, &rule.contract.target)?;
        if rule.contract.valid_until_ms <= now_ms() {
            return Err("CHANNEL_WORKFLOW_RULE_EXPIRED".into());
        }
        rule.activated_ms.get_or_insert_with(now_ms);
    } else if rule.activated_ms.is_some() || !rule.approval_id.is_empty() {
        rule.revision = rule
            .revision
            .checked_add(1)
            .ok_or("CHANNEL_WORKFLOW_RULE_REVISION_INVALID")?;
        rule.activated_ms = None;
        rule.approval_id.clear();
    }
    let snapshot = view(rule)?;
    save(&path, &rows)?;
    Ok(snapshot)
}

pub(in crate::channels) fn list(owner: &str, subscription_id: &str) -> Result<Vec<Value>> {
    rules(&rules_path())?
        .values()
        .filter(|row| {
            row.contract.owner == owner && row.contract.subscription_id == subscription_id
        })
        .map(view)
        .collect()
}

fn public_delivery(ledger: &LocalRunLedger, delivery: Delivery, rule: &Rule) -> Result<Value> {
    let run = ledger.get_run(&delivery.run_id())?;
    let state = match delivery.status {
        DeliveryStatus::Queued
            if !rule.is_current(now_ms()) || rule.revision != delivery.rule_revision =>
        {
            "revoked"
        }
        DeliveryStatus::Queued => "queued",
        DeliveryStatus::UploadUnknown => "needs_reconciliation",
        DeliveryStatus::Accepted => "accepted",
    };
    Ok(
        json!({"state":state, "run_id": delivery.run_id(), "run_status":run.map(|run| run.status),
        "receipt":delivery.receipt, "target": delivery.target}),
    )
}

pub(in crate::channels) fn message_status(
    ledger: &LocalRunLedger,
    owner: &str,
    subscription_id: &str,
    kind: ConversationKind,
    message: &crate::store::local_runs::channel_records::StreamInboxEntry,
) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for rule in rules(&rules_path())?.values().filter(|row| {
        row.contract.owner == owner && row.contract.subscription_id == subscription_id
    }) {
        if let Some(delivery) = ledger.channel_workflow_event(&message.request_id, &rule.id)? {
            result.push(public_delivery(ledger, delivery, rule)?);
        } else if rule.intent(kind, message, now_ms()) == Intent::Status {
            let latest = ledger.channel_workflow_delivery(&rule.contract.target.delivery_id()?)?;
            result.push(match latest {
                Some(delivery) => public_delivery(ledger, delivery, rule)?,
                None => json!({"state":"no_run", "target":rule.contract.target}),
            });
        } else if rule.intent(kind, message, now_ms()) == Intent::Execute {
            result.push(json!({"state":"pending_check", "target":rule.contract.target}));
        }
    }
    Ok(result)
}

pub(crate) fn start(gateway: CapabilityGateway) {
    let _ = thread::Builder::new()
        .name("himind-channel-workflows".into())
        .spawn(move || {
            let mut jobs: BTreeMap<String, thread::JoinHandle<()>> = BTreeMap::new();
            loop {
                jobs.retain(|_, job| !job.is_finished());
                let _ = scan(&gateway, &mut jobs);
                thread::sleep(Duration::from_secs(2));
            }
        });
}

fn scan(
    gateway: &CapabilityGateway,
    jobs: &mut BTreeMap<String, thread::JoinHandle<()>>,
) -> Result<()> {
    let path = rules_path();
    let rows = rules(&path)?;
    if rows.is_empty() {
        return Ok(());
    }
    let ledger = LocalRunLedger::open_default()?;
    for rule in rows.values().filter(|rule| rule.is_current(now_ms())) {
        if jobs.contains_key(&rule.id) {
            continue;
        }
        let Ok(scope) = super::super::stream::supervisor::workflow_scope(&rule.contract) else {
            continue;
        };
        let target_id = rule.contract.target.delivery_id()?;
        let delivery = {
            let _subscription =
                atomic_file::lock(&super::super::stream::supervisor::subscriptions_path())?;
            let _lock = atomic_file::lock(&path)?;
            if rules(&path)?.get(&rule.id) != Some(rule) || require_current(rule).is_err() {
                continue;
            }
            let mut delivery = ledger.channel_workflow_delivery(&target_id)?;
            let pending = ledger
                .list_channel_stream_entries(&rule.contract.subscription_id, &scope, 100)?
                .into_iter()
                .filter(|message| {
                    rule.intent(ConversationKind::Group, message, now_ms()) == Intent::Execute
                });
            let mut unchecked = true;
            for message in pending {
                if ledger
                    .channel_workflow_event(&message.request_id, &rule.id)?
                    .is_some()
                {
                    continue;
                }
                if unchecked {
                    if verify_target(gateway, &rule.contract.target).is_err() {
                        break;
                    }
                    unchecked = false;
                }
                if rule.intent(ConversationKind::Group, &message, now_ms()) != Intent::Execute {
                    continue;
                }
                let row = ledger.reserve_channel_workflow(rule, &message.request_id)?;
                if row.id == target_id {
                    delivery = Some(row);
                }
            }
            delivery
        };
        let Some(delivery) = delivery.filter(|row| {
            row.status == DeliveryStatus::Queued
                && row.rule_id == rule.id
                && row.rule_revision == rule.revision
        }) else {
            continue;
        };
        if ledger
            .get_run(&delivery.run_id())?
            .is_some_and(|run| run.status.is_terminal() || run.status == LocalRunStatus::Waiting)
        {
            continue;
        }
        let gateway = gateway.clone();
        let rule = rule.clone();
        let id = rule.id.clone();
        if let Ok(job) = thread::Builder::new()
            .name("himind-channel-workflow-run".into())
            .spawn(move || {
                if let Err(error) = run(&gateway, &rule, &delivery) {
                    eprintln!("channel Workflow {}: {error}", delivery.id);
                }
            })
        {
            jobs.insert(id, job);
        }
    }
    Ok(())
}

fn checkout(target: &Target, delivery: &Delivery) -> Result<String> {
    let parent = agent_home().join("workflow-channel-builds");
    fs::create_dir_all(&parent)?;
    let path = parent.join(&delivery.id);
    let path = normalize_path(&path.to_string_lossy())?;
    if !Path::new(&path).exists() {
        git(
            Path::new(&target.workspace_path),
            &["worktree", "add", "--detach", &path, &target.commit],
        )?;
    }
    let physical = Path::new(&path).canonicalize()?;
    if !physical.starts_with(parent.canonicalize()?)
        || git(Path::new(&path), &["rev-parse", "HEAD"])? != target.commit
    {
        return Err("CHANNEL_WORKFLOW_CHECKOUT_MISMATCH".into());
    }
    let clone_top = git(Path::new(&path), &["rev-parse", "--show-toplevel"])?;
    let original_common = git(
        Path::new(&target.workspace_path),
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let checkout_common = git(
        Path::new(&path),
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if normalize_path(&clone_top)? != path
        || normalize_path(&original_common)? != normalize_path(&checkout_common)?
    {
        return Err("CHANNEL_WORKFLOW_CHECKOUT_MISMATCH".into());
    }
    Ok(path)
}

fn run(gateway: &CapabilityGateway, rule: &Rule, delivery: &Delivery) -> Result<()> {
    require_current(rule)?;
    let (item, spec) = verify_target(gateway, &rule.contract.target)?;
    let workspace = checkout(&rule.contract.target, delivery)?;
    let project = normalize_path(
        &Path::new(&workspace)
            .join(&spec.project_subdirectory)
            .to_string_lossy(),
    )?;
    let mut input = json!(rule.contract.target.input);
    input["workspace_root"] = json!(workspace);
    input["project_root"] = json!(project);
    let ledger = LocalRunLedger::open_default()?;
    let runner = WorkflowRunner::open_default()?;
    let package = item.package;
    let plan = WorkflowRunner::build_execution_plan(&package, &input)?;
    if plan.active_step_ids.last() != Some(&rule.contract.target.step_id)
        || plan.active_step_ids.len() != package.steps.len()
    {
        return Err("CHANNEL_WORKFLOW_PLAN_EXCLUDES_APPROVED_ACTION".into());
    }
    let run = match ledger.get_run(&delivery.run_id())? {
        Some(run) => run,
        None => {
            runner.start_in_workspace("local-agent", &package, &delivery.id, &input, &workspace)?
        }
    };
    let context = InvocationContext::new(InvocationSource::Workflow, "channel-workflow")
        .with_trusted_workspace(workspace.as_str());
    let executor = crate::workflow::WorkflowGatewayExecutor::new(
        gateway.clone(),
        context,
        ledger,
        run.run_id.clone(),
    );
    runner.run_ready(&package, run, &input, &executor)?;
    Ok(())
}

pub(crate) fn is_channel_run(run_id: &str) -> bool {
    run_id.starts_with(RUN_PREFIX)
}

#[derive(Clone, Debug)]
pub(crate) struct WriteFence {
    id: String,
    step_id: String,
    args_digest: String,
    acceptance: BTreeMap<String, Value>,
}

pub(crate) fn authorize_step(
    gateway: &CapabilityGateway,
    ledger: &LocalRunLedger,
    run_id: &str,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    resolved_capability: &str,
    input: &Value,
) -> Result<Option<WriteFence>> {
    prepare_step(
        gateway,
        ledger,
        run_id,
        package,
        step,
        resolved_capability,
        input,
        false,
    )
}

fn prepare_step(
    gateway: &CapabilityGateway,
    ledger: &LocalRunLedger,
    run_id: &str,
    package: &WorkflowPackage,
    step: &WorkflowStep,
    resolved_capability: &str,
    input: &Value,
    begin_dispatch: bool,
) -> Result<Option<WriteFence>> {
    if !is_channel_run(run_id) {
        return Ok(None);
    }
    let id = run_id
        .strip_prefix("workflow_run_")
        .ok_or("CHANNEL_WORKFLOW_RUN_INVALID")?;
    let delivery = ledger
        .channel_workflow_delivery(id)?
        .ok_or("CHANNEL_WORKFLOW_RECEIPT_MISSING")?;
    let path = rules_path();
    let _subscription = atomic_file::lock(&super::super::stream::supervisor::subscriptions_path())?;
    let _lock = atomic_file::lock(&path)?;
    let rows = rules(&path)?;
    let rule = rows
        .get(&delivery.rule_id)
        .filter(|rule| rule.revision == delivery.rule_revision)
        .ok_or("CHANNEL_WORKFLOW_RULE_REVOKED")?;
    require_current(rule)?;
    let (installed, spec) = verify_target(gateway, &rule.contract.target)?;
    let target = &rule.contract.target;
    if package.id != target.workflow_id
        || package.source_root != installed.package.source_root
        || resolved_capability != step.capability_id
    {
        return Err("CHANNEL_WORKFLOW_EXECUTION_TARGET_CHANGED".into());
    }
    let workspace = checkout(target, &delivery)?;
    let project = normalize_path(
        &Path::new(&workspace)
            .join(&spec.project_subdirectory)
            .to_string_lossy(),
    )?;
    if input["workspace_root"] != workspace
        || input
            .get("project_root")
            .is_some_and(|path| path != &project)
    {
        return Err("CHANNEL_WORKFLOW_CHECKOUT_MISMATCH".into());
    }
    for (key, expected) in &target.input {
        if input.get(key).is_some_and(|actual| actual != expected) {
            return Err("CHANNEL_WORKFLOW_EXECUTION_INPUT_CHANGED".into());
        }
    }
    if step.id != target.step_id {
        return Ok(None);
    }
    if !Path::new(&project)
        .canonicalize()?
        .starts_with(Path::new(&workspace).canonicalize()?)
        || input["candidate"]["commit_sha"] != target.commit
        || input["project_root"] != project
        || input["candidate"]["repository_root"]
            .as_str()
            .and_then(|path| normalize_path(path).ok())
            .as_deref()
            != Some(workspace.as_str())
        || spec
            .write_parameters
            .iter()
            .any(|key| target.input.get(key).is_none() || input.get(key) != target.input.get(key))
    {
        return Err("CHANNEL_WORKFLOW_CANDIDATE_MISMATCH".into());
    }
    for connector in &package.connectors {
        if !connector
            .capabilities
            .iter()
            .any(|capability| capability == &step.capability_id)
        {
            continue;
        }
        for credential in &connector.credentials {
            let handle = target
                .input
                .get("credential_handles")
                .and_then(|value| value.get(&credential.target))
                .and_then(Value::as_str)
                .ok_or("CHANNEL_WORKFLOW_CREDENTIAL_HANDLE_REQUIRED")?;
            let resolved = crate::store::connector_credentials::resolve(handle)?
                .filter(|entry| entry.connector_id == connector.id)
                .ok_or("CHANNEL_WORKFLOW_CREDENTIAL_UNAVAILABLE")?;
            if input.get(&credential.target).and_then(Value::as_str)
                != Some(resolved.value.as_str())
            {
                return Err("CHANNEL_WORKFLOW_CREDENTIAL_CHANGED".into());
            }
        }
    }
    if begin_dispatch && !ledger.begin_channel_workflow_write(rule, id)? {
        return Err("CHANNEL_WORKFLOW_RECONCILE_BEFORE_RETRY".into());
    }
    Ok(Some(WriteFence {
        id: id.to_owned(),
        step_id: step.id.clone(),
        args_digest: crate::approval::policy::args_digest(input)?,
        acceptance: spec.acceptance,
    }))
}

impl WriteFence {
    pub(crate) fn begin_dispatch(
        &self,
        gateway: &CapabilityGateway,
        context: &InvocationContext,
        capability_id: &str,
        input: &Value,
    ) -> Result<()> {
        if context.source != InvocationSource::Workflow
            || !context.capability_chain.is_empty()
            || crate::approval::policy::args_digest(input)? != self.args_digest
        {
            return Err("CHANNEL_WORKFLOW_EXECUTION_TARGET_CHANGED".into());
        }
        let ledger = LocalRunLedger::open_default()?;
        let delivery = ledger
            .channel_workflow_delivery(&self.id)?
            .ok_or("CHANNEL_WORKFLOW_RECEIPT_MISSING")?;
        let run_id = delivery.run_id();
        let run = ledger
            .get_run(&run_id)?
            .ok_or("CHANNEL_WORKFLOW_RUN_INVALID")?;
        if run.status != LocalRunStatus::Running || run.current_step_id != self.step_id {
            return Err("CHANNEL_WORKFLOW_RUN_STOPPED".into());
        }
        let package = WorkflowStore::open_default()?
            .load_enabled_for_run(&delivery.target.workflow_id)?
            .package;
        let step = package
            .steps
            .iter()
            .find(|step| step.id == self.step_id)
            .ok_or("CHANNEL_WORKFLOW_ACTION_UNAVAILABLE")?;
        prepare_step(
            gateway,
            &ledger,
            &run_id,
            &package,
            step,
            capability_id,
            input,
            true,
        )?
        .ok_or("CHANNEL_WORKFLOW_ACTION_UNAVAILABLE")?;
        Ok(())
    }

    pub(crate) fn record(self, ledger: &LocalRunLedger, output: &Value) -> Result<()> {
        if !self
            .acceptance
            .iter()
            .all(|(key, expected)| output.get(key) == Some(expected))
        {
            return Err("CHANNEL_WORKFLOW_PLATFORM_RESULT_UNKNOWN".into());
        }
        let mut receipt = json!(self.acceptance);
        if let Some(artifacts) = output.get("artifacts") {
            receipt["artifacts"] = artifacts.clone();
        }
        if !ledger.record_channel_workflow_acceptance(&self.id, &receipt)? {
            return Err("CHANNEL_WORKFLOW_RECEIPT_MISSING".into());
        }
        Ok(())
    }
}
