//! Host-owned handoff and manual dispatch for the fixed personal IM index.
#![cfg(windows)]

use fs4::fs_std::FileExt;
use rusqlite::TransactionBehavior;
use serde_json::{json, Value};
use std::{error::Error, fs, fs::OpenOptions};

use super::{
    channel_workspace_grants::{resolve_channel_workspace_grant_on, WorkspaceOperationClass},
    personal_markdown_index::{INPUT_PATHS, STEP_ID, TASK_ID, WORKFLOW_ID},
    personal_mission_request_store::{
        personal_endpoint_for_admission, revalidate_personal_mission_request_on, SOURCE_CLIENT,
    },
    LocalRunLedger,
};
use crate::{
    agent_core_contracts::{LocalRun, LocalRunStatus},
    channels::{contracts::InboundEvent, local_identity::LocalChannelIdentity},
    mission::{
        entry::{self, MissionIntentInput},
        ExecutionBinding, MissionAdjustmentMode, MissionBudget, MissionHandoffInput,
        MissionPlanMode, MissionPlanProposal, MissionStatus, MissionStore, MissionTaskSpec,
        MissionView, MissionWorkflowPin, MissionWorkspace, TaskStatus,
    },
    workflow::{
        WorkflowArtifactOutput, WorkflowPackage, WorkflowRunner, WorkflowStep,
        WorkflowStepExecution, WorkflowStepExecutor, WorkflowStore,
    },
    workspace_registry::Registry,
};

pub(super) mod verification;

type Outcome<T> = Result<T, Box<dyn Error>>;
const VERSION: &str = "1.0.0";
pub(super) const EXECUTOR: &str = "himind.host.personal-markdown-index";
const ROLE: &str = "local-index";
const TITLE: &str = "建立 Markdown 分类索引";
const CRITERION: &str = "仅从已授权的六份文件生成索引和摘要，原件保持不变。";
const VERIFY_PENDING: &str = "索引和摘要已生成，等待独立核验";
const DENIED: &str = "PERSONAL_INDEX_HANDOFF_OR_PLAN_INVALID";

pub(crate) fn is_personal_source(mission: &MissionView) -> bool {
    mission
        .handoff
        .as_ref()
        .is_some_and(|handoff| handoff.source_client == SOURCE_CLIENT)
}

fn filenames() -> Vec<String> {
    INPUT_PATHS.iter().map(|name| (*name).into()).collect()
}

pub(super) fn task() -> MissionTaskSpec {
    MissionTaskSpec {
        id: TASK_ID.into(),
        title: TITLE.into(),
        objective: CRITERION.into(),
        depends_on: Vec::new(),
        read_paths: filenames(),
        write_paths: Vec::new(),
        acceptance_criteria: vec![CRITERION.into()],
        required_checks: Vec::new(),
        execution: ExecutionBinding {
            runtime_instance_id: None,
            expert: None,
            executor: EXECUTOR.into(),
            model: String::new(),
            role_id: ROLE.into(),
            service_id: String::new(),
        },
        repair_of: String::new(),
    }
}

pub(crate) fn fixed_plan() -> MissionPlanProposal {
    MissionPlanProposal {
        scheduling: None,
        summary: "在本机读取六份 Markdown，生成 CSV 索引及摘要。产物仅保留在 Agent 本机。".into(),
        tasks: vec![task()],
        required_acceptance: vec![CRITERION.into()],
        budget: MissionBudget {
            max_rounds: 1,
            max_minutes: 10,
            max_repair_attempts: 0,
            max_total_tokens: None,
            max_cost: None,
            currency: None,
        },
    }
}

fn fixed_workflow() -> Outcome<WorkflowPackage> {
    let package: WorkflowPackage = serde_json::from_value(json!({
        "schema_version": "workflow_package.v1",
        "id": WORKFLOW_ID,
        "version": VERSION,
        "name": TITLE,
        "description": CRITERION,
        "min_agent_version": "0.1.0",
        "steps": [{
            "id": STEP_ID, "title": TITLE, "kind": "provider_defined",
            "execution_mode": "provider_defined", "risk_level": "read_only",
            "input": {}
        }],
        "artifacts": [
            {"id": "index", "artifact_type": "csv", "name": "index.csv", "required": true},
            {"id": "summary", "artifact_type": "markdown", "name": "summary.md", "required": true}
        ],
        "supported_runtimes": [EXECUTOR],
        "execution_policy": "segmented",
        "ui": {"mode": "standard", "entry": "", "surfaces": ["agent"]},
        "entrypoints": [{"id": "start", "at_step": STEP_ID, "label": "开始"}],
        "default_entrypoint": "start",
        "exits": [{"id": "completed", "at_step": STEP_ID, "label": "生成索引"}],
        "default_exitpoint": "completed"
    }))?;
    package.validate()?;
    Ok(package)
}

fn valid_fixed_package(package: &WorkflowPackage) -> Outcome<()> {
    if serde_json::to_value(package)? != serde_json::to_value(fixed_workflow()?)?
        || !package.connectors.is_empty()
    {
        return Err(DENIED.into());
    }
    Ok(())
}

pub(crate) fn validate_fixed_handoff(
    input: &MissionHandoffInput,
    workflows: &WorkflowStore,
) -> Outcome<()> {
    if input.source_client != SOURCE_CLIENT
        || input.workflow.workflow_id != WORKFLOW_ID
        || input.workflow.workflow_version != VERSION
        || input.workflow.entrypoint != "start"
        || input.plan_mode != MissionPlanMode::Imported
        || input.imported_plan.as_ref() != Some(&fixed_plan())
        || !valid_scope(&input.workspace)
    {
        return Err(DENIED.into());
    }
    exact_package(workflows, &input.workflow)?;
    Ok(())
}

pub(super) fn valid_scope(workspace: &MissionWorkspace) -> bool {
    workspace.permission_mode == "workspace_write"
        && workspace.adjustment_mode == MissionAdjustmentMode::ConfirmChanges
        && workspace.read_scope == filenames()
        && workspace.write_scope.is_empty()
}

pub(super) fn exact_package(
    workflows: &WorkflowStore,
    pin: &MissionWorkflowPin,
) -> Outcome<WorkflowPackage> {
    if pin.workflow_id != WORKFLOW_ID
        || pin.workflow_version != VERSION
        || pin.entrypoint != "start"
    {
        return Err(DENIED.into());
    }
    let (package, _) = workflows.load_pinned_version(
        &pin.workflow_id,
        &pin.workflow_version,
        &pin.workflow_sha256,
    )?;
    valid_fixed_package(&package)?;
    Ok(package)
}

fn pin_package(
    workflows: &WorkflowStore,
    staging: &std::path::Path,
) -> Outcome<MissionWorkflowPin> {
    fs::create_dir_all(staging)?;
    let staging = staging.join(format!(
        "personal-index-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir(&staging)?;
    let result = (|| {
        crate::mission::export::write_package(&staging, &fixed_workflow()?)?;
        let installed = workflows.install_mission_method(&staging)?;
        Ok(MissionWorkflowPin {
            workflow_id: installed.package.id,
            workflow_version: installed.package.version,
            workflow_sha256: installed.package_digest,
            entrypoint: "start".into(),
        })
    })();
    // The only local file created in this private staging directory is workflow.json.
    let _ = fs::remove_file(staging.join("workflow.json"));
    let _ = fs::remove_dir(&staging);
    result
}

impl LocalRunLedger {
    /// Consume a durable personal IM index request and persist its desktop plan.
    /// The receiver can acknowledge only the opaque returned reference.
    pub(crate) fn create_from_index_request(
        &self,
        missions: &MissionStore,
        workflows: &WorkflowStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        request_id: &str,
        now: i64,
    ) -> Outcome<String> {
        let intent = {
            let mut connection = self.connection()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (request, source) = revalidate_personal_mission_request_on(
                self, &tx, owner, registry, request_id, now,
            )?;
            let raw: String = tx.query_row(
                "SELECT event_json FROM channel_inbox WHERE request_id=?1",
                [request_id],
                |row| row.get(0),
            )?;
            let event: InboundEvent = serde_json::from_str(&raw)?;
            let mut words = event.text.split_whitespace();
            if request.operation != WorkspaceOperationClass::ReadOnly
                || words.next() != Some("/index")
                || words.next() != Some(request.grant.grant_id.as_str())
                || words.next().is_some()
            {
                return Err(DENIED.into());
            }
            let root = resolve_channel_workspace_grant_on(
                self,
                &tx,
                owner,
                &request.grant,
                &personal_endpoint_for_admission(&source),
                source.instance_generation,
                registry,
                request.operation,
                now,
            )?;
            tx.commit()?;
            MissionIntentInput {
                idempotency_key: request.managed_ref,
                source_client: SOURCE_CLIENT.into(),
                source_reference: request_id.into(),
                source_message_refs: Vec::new(),
                context_summary: String::new(),
                title: TITLE.into(),
                objective: CRITERION.into(),
                workspace: MissionWorkspace {
                    execution_mode: String::new(),
                    root,
                    permission_mode: "workspace_write".into(),
                    adjustment_mode: MissionAdjustmentMode::ConfirmChanges,
                    read_scope: filenames(),
                    write_scope: Vec::new(),
                },
                acceptance_criteria: vec![CRITERION.into()],
            }
        };

        let record =
            self.freeze_personal_mission_intent(request_id, owner, registry, &intent, now)?;
        let fingerprint = entry::fingerprint(&intent)?;
        let mission = match missions.handoff_replay(&intent.idempotency_key, &fingerprint)? {
            Some(mission) => mission,
            None => missions.create_host_personal_index_handoff(
                &intent,
                pin_package(
                    workflows,
                    &crate::store::paths::agent_home().join("mission-team-drafts"),
                )?,
                workflows,
            )?,
        };
        if !is_personal_source(&mission)
            || mission.workspace != intent.workspace
            || missions.proposed_plan(&mission.mission_id)?.as_ref() != Some(&fixed_plan())
        {
            return Err(DENIED.into());
        }
        exact_package(workflows, mission.workflow.as_ref().ok_or(DENIED)?)?;
        self.link_personal_mission_receipt(request_id, &mission)?;
        Ok(record.managed_ref)
    }
}

pub(crate) fn validate_confirmation(
    workflows: &WorkflowStore,
    mission: &MissionView,
    proposal: &MissionPlanProposal,
    selected: &[String],
    approved_paths: &[String],
    approved_absolute_read_paths: &[String],
    approved_absolute_write_paths: &[String],
) -> Outcome<()> {
    if !valid_scope(&mission.workspace)
        || mission.assignment.is_some()
        || proposal != &fixed_plan()
        || !selected.iter().map(String::as_str).eq([TASK_ID])
        || !approved_paths.is_empty()
        || !approved_absolute_read_paths.is_empty()
        || !approved_absolute_write_paths.is_empty()
    {
        return Err(DENIED.into());
    }
    exact_package(workflows, mission.workflow.as_ref().ok_or(DENIED)?)?;
    Ok(())
}

pub(crate) fn dispatch(missions: &MissionStore, mission_id: &str) -> Outcome<Value> {
    crate::mission::require_id("mission_id", mission_id)?;
    let home = crate::store::paths::agent_home();
    let lock_root = home.join("mission-dispatch-locks");
    fs::create_dir_all(&lock_root)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_root.join(format!("{mission_id}.lock")))?;
    if !lock.try_lock_exclusive()? {
        return Ok(json!({"dispatched": false, "reason": "已有派发在运行"}));
    }
    // Keep this cleanup within the same file lock shared by Mission controls.
    let result = dispatch_locked(missions, mission_id, &home);
    let cleanup = missions.release_canceled_claims(mission_id);
    result.and_then(|value| {
        cleanup?;
        Ok(value)
    })
}

fn dispatch_locked(
    missions: &MissionStore,
    mission_id: &str,
    home: &std::path::Path,
) -> Outcome<Value> {
    let mission = missions.get(mission_id)?;
    if mission.status != MissionStatus::Active {
        return Ok(json!({"dispatched": false, "reason": "任务尚未确认或已停止"}));
    }
    let confirmation = mission.confirmation.as_ref().ok_or(DENIED)?;
    let [current_task] = mission.tasks.as_slice() else {
        return Err(DENIED.into());
    };
    if !is_personal_source(&mission)
        || !valid_scope(&mission.workspace)
        || mission.assignment.is_some()
        || mission.scheduling.is_some()
        || mission.plan_sha256 != confirmation.plan_sha256
        || !confirmation
            .selected_task_ids
            .iter()
            .map(String::as_str)
            .eq([TASK_ID])
        || confirmation.approved_read_paths != filenames()
        || !confirmation.approved_paths.is_empty()
        || !confirmation.approved_absolute_read_paths.is_empty()
        || !confirmation.approved_absolute_write_paths.is_empty()
        || current_task.spec != task()
    {
        return Err(DENIED.into());
    }
    if !matches!(
        current_task.status,
        TaskStatus::Ready | TaskStatus::Running | TaskStatus::AwaitingVerification
    ) {
        return Ok(json!({"dispatched": false, "reason": "当前步骤不可派发"}));
    }

    let pin = mission.workflow.as_ref().ok_or(DENIED)?;
    let package = exact_package(&WorkflowStore::open_default_read_only()?, pin)?;
    let ledger = LocalRunLedger::open_default()?;
    let owner = crate::channels::local_identity::load(home)?.ok_or(DENIED)?;
    let registry = Registry::load()?;
    if current_task.status == TaskStatus::AwaitingVerification {
        return verification::run(
            &ledger,
            missions,
            &owner,
            &registry,
            &mission,
            current_task,
            pin,
        );
    }
    let now = || chrono::Utc::now().timestamp();
    // Validate a linked receipt before creating a LocalRun. The file executor
    // checks the current grant again under its publication fence.
    {
        let mut connection = ledger.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (record, _) = revalidate_personal_mission_request_on(
            &ledger,
            &tx,
            &owner,
            &registry,
            &mission.handoff.as_ref().ok_or(DENIED)?.source_reference,
            now(),
        )?;
        if record.mission_id.as_deref() != Some(mission_id)
            || record.operation != WorkspaceOperationClass::ReadOnly
            || record
                .frozen_intent()?
                .as_ref()
                .map(|intent| &intent.workspace)
                != Some(&mission.workspace)
        {
            return Err(DENIED.into());
        }
        tx.commit()?;
    }

    let runner = WorkflowRunner::open_default()?;
    let request_id = format!("personal_index_{mission_id}");
    let run_id = format!("workflow_run_{request_id}");
    let input = json!({"mission_id": mission_id, "plan_sha256": confirmation.plan_sha256});
    let run = match ledger.get_run(&run_id)? {
        Some(run) => run,
        None if current_task.status == TaskStatus::Ready => {
            runner.start(&owner.installation_id, &package, &request_id, &input)?
        }
        None => {
            return Err("PERSONAL_INDEX_BOUND_RUN_MISSING".into());
        }
    };
    validate_run(&ledger, &run, &run_id, pin, &input)?;
    let outcome = match run.status {
        LocalRunStatus::Queued => {
            missions.begin_task_attempt(mission_id, TASK_ID, &run_id)?;
            let executor = IndexExecutor {
                ledger: &ledger,
                missions,
                owner: &owner,
                registry: &registry,
                mission_id,
                plan_sha256: &confirmation.plan_sha256,
                run_id: &run_id,
            };
            match runner.run_ready(&package, run, &input, &executor) {
                Ok(outcome) => outcome.run,
                Err(error) if error.to_string().contains("leased by another process") => {
                    return Ok(json!({"dispatched": false, "reason": "运行仍由另一进程持有"}));
                }
                Err(error) => {
                    ledger.mark_run_failed(&run_id, &error.to_string())?;
                    ledger
                        .get_run(&run_id)?
                        .ok_or("PERSONAL_INDEX_BOUND_RUN_MISSING")?
                }
            }
        }
        _ if current_task.status == TaskStatus::Running
            && current_task.attempt_run_id == run_id =>
        {
            run
        }
        _ => return Err(DENIED.into()),
    };
    let (mission, verification_pending) = match outcome.status {
        LocalRunStatus::Succeeded => (
            missions.await_task_verification(mission_id, TASK_ID, &run_id, VERIFY_PENDING)?,
            true,
        ),
        LocalRunStatus::Failed | LocalRunStatus::Canceled => (
            missions.complete_task_attempt(
                mission_id,
                TASK_ID,
                &run_id,
                false,
                &[format!("local-run:{run_id}")],
                "本机索引运行已停止",
            )?,
            false,
        ),
        _ => return Ok(json!({"dispatched": false, "run_status": outcome.status})),
    };
    Ok(json!({
        "dispatched": true, "task_id": TASK_ID, "run_id": run_id,
        "run_status": outcome.status, "verification_pending": verification_pending,
        "mission": mission
    }))
}

fn validate_run(
    ledger: &LocalRunLedger,
    run: &LocalRun,
    run_id: &str,
    pin: &MissionWorkflowPin,
    input: &Value,
) -> Outcome<()> {
    let interaction = ledger.get_interaction(&run.interaction_id)?.ok_or(DENIED)?;
    if run.run_id != run_id
        || run.runtime_provider != EXECUTOR
        || run.execution_plan.as_ref().is_none_or(|plan| {
            plan.workflow_id != WORKFLOW_ID
                || !plan
                    .active_step_ids
                    .iter()
                    .map(String::as_str)
                    .eq([STEP_ID])
        })
        || interaction
            .business_context
            .pointer("/workflow/package_digest")
            .and_then(Value::as_str)
            != Some(pin.workflow_sha256.as_str())
        || interaction.business_context.get("input") != Some(input)
    {
        return Err(DENIED.into());
    }
    Ok(())
}

struct IndexExecutor<'a> {
    ledger: &'a LocalRunLedger,
    missions: &'a MissionStore,
    owner: &'a LocalChannelIdentity,
    registry: &'a Registry,
    mission_id: &'a str,
    plan_sha256: &'a str,
    run_id: &'a str,
}

impl WorkflowStepExecutor for IndexExecutor<'_> {
    fn execute(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Outcome<WorkflowStepExecution> {
        valid_fixed_package(package)?;
        if step.id != STEP_ID
            || input
                .pointer("/workflow_context/run/run_id")
                .and_then(Value::as_str)
                != Some(self.run_id)
            || input
                .pointer("/workflow_context/input/mission_id")
                .and_then(Value::as_str)
                != Some(self.mission_id)
            || input
                .pointer("/workflow_context/input/plan_sha256")
                .and_then(Value::as_str)
                != Some(self.plan_sha256)
        {
            return Err(DENIED.into());
        }
        let (root, receipt) = self.ledger.execute_personal_markdown_index(
            self.missions,
            self.owner,
            self.registry,
            self.mission_id,
            self.plan_sha256,
            self.run_id,
            || chrono::Utc::now().timestamp(),
        )?;
        let artifacts = receipt
            .artifacts
            .into_iter()
            .map(|fact| WorkflowArtifactOutput {
                artifact_id: if fact.relative_path == "index.csv" {
                    "index"
                } else {
                    "summary"
                }
                .into(),
                artifact_type: if fact.relative_path == "index.csv" {
                    "csv"
                } else {
                    "markdown"
                }
                .into(),
                name: fact.relative_path.clone(),
                uri: root
                    .join(&fact.relative_path)
                    .to_string_lossy()
                    .into_owned(),
                sha256: fact.sha256,
                size_bytes: fact.size_bytes as u64,
            })
            .collect();
        Ok(WorkflowStepExecution {
            output: json!({"indexed_file_count": receipt.inputs.len()}),
            artifacts,
            usage: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixtureDirectory(std::path::PathBuf);

    impl Drop for FixtureDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fixed_review_rejects_generic_confirmation_and_runs_the_pinned_workflow() -> Outcome<()> {
        let fixture = FixtureDirectory(std::env::temp_dir().join(format!(
            "himind-personal-index-wiring-{:016x}",
            rand::random::<u64>()
        )));
        fs::create_dir(&fixture.0)?;
        let fixture_workspace = fixture.0.join("source");
        fs::create_dir(&fixture_workspace)?;
        let workflows = WorkflowStore::new(fixture.0.join("workflows"));
        let ledger = LocalRunLedger::new(fixture.0.join("local.sqlite3"));
        let missions = MissionStore::new(fixture.0.join("mission.sqlite3"));
        let pin = pin_package(&workflows, &fixture.0.join("staging"))?;
        let intent = MissionIntentInput {
            idempotency_key: "personal-index-test".into(),
            source_client: SOURCE_CLIENT.into(),
            source_reference: "personal-index-request-test".into(),
            source_message_refs: vec![],
            context_summary: String::new(),
            title: TITLE.into(),
            objective: CRITERION.into(),
            workspace: MissionWorkspace {
                execution_mode: String::new(),
                root: fixture_workspace.to_string_lossy().into_owned(),
                permission_mode: "workspace_write".into(),
                adjustment_mode: MissionAdjustmentMode::ConfirmChanges,
                read_scope: filenames(),
                write_scope: Vec::new(),
            },
            acceptance_criteria: vec![CRITERION.into()],
        };
        let pending =
            missions.create_host_personal_index_handoff(&intent, pin.clone(), &workflows)?;
        assert_eq!(pending.status, MissionStatus::AwaitingConfirmation);
        assert!(pending.confirmation.is_none());
        assert!(pending.tasks.is_empty());
        assert_eq!(
            missions
                .create_host_personal_index_handoff(&intent, pin.clone(), &workflows)?
                .mission_id,
            pending.mission_id,
        );
        assert!(crate::mission::validate_execution_binding(&task()).is_err());
        let chosen = vec![TASK_ID.to_string()];
        let error = missions
            .confirm_plan(
                &pending.mission_id,
                &pending.plan_sha256,
                &chosen,
                &[],
                &[],
                &[],
                "本机用户",
            )
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "PERSONAL_INDEX_DESKTOP_CONFIRMATION_REQUIRED"
        );
        assert!(missions
            .confirm_plan_from_desktop_with_store(
                &workflows,
                &pending.mission_id,
                &pending.plan_sha256,
                &chosen,
                &["output.md".into()],
                &[],
                &[],
                "本机用户",
            )
            .is_err());
        assert!(missions
            .confirm_plan_from_desktop_with_store(
                &workflows,
                &pending.mission_id,
                &"0".repeat(64),
                &chosen,
                &[],
                &[],
                &[],
                "本机用户",
            )
            .is_err());
        let confirmed = missions.confirm_plan_from_desktop_with_store(
            &workflows,
            &pending.mission_id,
            &pending.plan_sha256,
            &chosen,
            &[],
            &[],
            &[],
            "本机用户",
        )?;
        assert_eq!(confirmed.status, MissionStatus::Active);
        assert_eq!(
            confirmed.confirmation.unwrap().approved_read_paths,
            filenames()
        );
        assert_eq!(confirmed.tasks[0].status, TaskStatus::Ready);
        let package = exact_package(&workflows, &pin)?;
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let input =
            json!({"mission_id": confirmed.mission_id, "plan_sha256": confirmed.plan_sha256});
        let run = runner.start("fixture-agent", &package, "personal_index_fixture", &input)?;
        validate_run(&ledger, &run, &run.run_id, &pin, &input)?;
        assert_eq!(run.status, LocalRunStatus::Queued);
        let run_id = run.run_id.clone();
        missions.begin_task_attempt(&confirmed.mission_id, TASK_ID, &run_id)?;
        struct ContextCheckingExecutor(String, std::path::PathBuf);
        impl WorkflowStepExecutor for ContextCheckingExecutor {
            fn execute(
                &self,
                package: &WorkflowPackage,
                step: &WorkflowStep,
                input: &Value,
            ) -> Outcome<WorkflowStepExecution> {
                assert_eq!(package.id, WORKFLOW_ID);
                assert_eq!(step.id, STEP_ID);
                assert_eq!(
                    input
                        .pointer("/workflow_context/run/run_id")
                        .and_then(Value::as_str),
                    Some(self.0.as_str())
                );
                let artifacts = [
                    ("index", "csv", "index.csv", "path,title\n"),
                    ("summary", "markdown", "summary.md", "# Fixture\n"),
                ]
                .into_iter()
                .map(|(id, kind, name, content)| {
                    use sha2::{Digest, Sha256};
                    let path = self.1.join(name);
                    fs::write(&path, content)?;
                    Ok::<_, Box<dyn Error>>(WorkflowArtifactOutput {
                        artifact_id: id.into(),
                        artifact_type: kind.into(),
                        name: name.into(),
                        uri: path.to_string_lossy().into_owned(),
                        sha256: format!("{:x}", Sha256::digest(content.as_bytes())),
                        size_bytes: content.len() as u64,
                    })
                })
                .collect::<Outcome<_>>()?;
                Ok(WorkflowStepExecution {
                    output: json!({"fixture": true}),
                    artifacts,
                    usage: None,
                })
            }
        }
        let outcome = runner.run_ready(
            &package,
            run,
            &input,
            &ContextCheckingExecutor(run_id.clone(), fixture.0.clone()),
        )?;
        assert_eq!(outcome.run.status, LocalRunStatus::Succeeded);
        assert_eq!(outcome.run.artifacts.len(), 2);
        let waiting =
            missions.await_task_verification(&confirmed.mission_id, TASK_ID, &run_id, "fixture")?;
        assert_eq!(waiting.tasks[0].status, TaskStatus::AwaitingVerification);
        Ok(())
    }
}
