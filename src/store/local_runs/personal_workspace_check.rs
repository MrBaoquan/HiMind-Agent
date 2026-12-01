//! Fixed host-owned personal IM confirmation and directory accessibility check.
#![cfg(windows)]

use std::{error::Error, fs, path::Path};

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};

use super::{
    channel_workspace_grants::{
        pin_read_only_channel_workspace_grant_on, resolve_channel_workspace_grant_on,
        PinnedDirectory, WorkspaceOperationClass,
    },
    personal_mission_request_store::{
        personal_endpoint_for_admission, revalidate_personal_mission_request_on,
        PersonalMissionRequest, SOURCE_CLIENT,
    },
    personal_mission_response::PendingMissionQuestion,
    weixin_respond_grants::current_grant_revision,
    LocalRunLedger,
};
use crate::{
    agent_core_contracts::{
        InteractionEnvelope, LocalRun, LocalRunStatus, LocalStepStatus, RuntimeEvent,
        RuntimeEventType,
    },
    channels::{
        contracts::{AdmittedRequest, InboundEvent},
        local_identity::LocalChannelIdentity,
    },
    mission::{
        entry::{self, MissionIntentInput},
        ExecutionBinding, MissionAdjustmentMode, MissionBudget, MissionHandoffInput,
        MissionPlanMode, MissionPlanProposal, MissionStatus, MissionStore, MissionTaskSpec,
        MissionTaskView, MissionView, MissionWorkflowPin, MissionWorkspace, TaskStatus,
    },
    workflow::{
        WorkflowPackage, WorkflowRunner, WorkflowStep, WorkflowStepExecution, WorkflowStepExecutor,
        WorkflowStore,
    },
    workspace_registry::Registry,
};

type Outcome<T> = Result<T, Box<dyn Error>>;
pub(crate) const WORKFLOW_ID: &str = "com.himind.host.personal-workspace-check";
pub(crate) const TASK_ID: &str = "CHECK-WORKSPACE";
pub(crate) const LOOP_ID: &str = TASK_ID;
pub(crate) const EXECUTOR: &str = "himind.host.personal-workspace-check";
const CHILD_ID: &str = "CHECK-DIRECTORY";
const VERIFIER_WORKFLOW_ID: &str = "com.himind.host.personal-workspace-check-verification";
const VERIFIER_STEP_ID: &str = "VERIFY-DIRECTORY";
const VERIFIER_PROVIDER: &str = "himind.host.personal-workspace-check-verification";
pub(crate) const LEGACY_VERSION: &str = "1.0.0";
pub(crate) const SAMPLING_VERSION: &str = "1.1.0";
const TITLE: &str = "检查授权目录";
const CRITERION: &str = "收到微信确认后，仅检查授权目录能否打开，并独立复核。";
const DENIED: &str = "PERSONAL_WORKSPACE_CHECK_INVALID";
const UNAVAILABLE: &str = "PERSONAL_WORKSPACE_CHECK_AUTHORIZATION_UNAVAILABLE";
const CONFIRM: &str = "确认";
const CANCELED: &str = "取消";
const WAITING: &str = "waiting";
const READABLE: &str = "readable";
const NOT_READABLE: &str = "not_readable";
const CANCELLED: &str = "canceled";
const UNRECOGNIZED: &str = "unrecognized_reply";
const AUTHORIZATION_UNAVAILABLE: &str = "authorization_unavailable";

fn samples_from_reply(version: &str, answer: &str) -> Option<u8> {
    match (version, answer) {
        (LEGACY_VERSION | SAMPLING_VERSION, CONFIRM) | (SAMPLING_VERSION, "1") => Some(1),
        (SAMPLING_VERSION, "2") => Some(2),
        (SAMPLING_VERSION, "3") => Some(3),
        _ => None,
    }
}

pub(crate) fn accepts_workspace_check_reply(version: &str, answer: &str) -> bool {
    (matches!(version, LEGACY_VERSION | SAMPLING_VERSION) && answer == CANCELED)
        || samples_from_reply(version, answer).is_some()
}

fn task() -> MissionTaskSpec {
    MissionTaskSpec {
        id: TASK_ID.into(),
        title: TITLE.into(),
        objective: CRITERION.into(),
        depends_on: vec![],
        read_paths: vec![],
        write_paths: vec![],
        acceptance_criteria: vec![CRITERION.into()],
        required_checks: vec![],
        execution: ExecutionBinding {
            runtime_instance_id: None,
            expert: None,
            executor: EXECUTOR.into(),
            model: String::new(),
            role_id: "local-check".into(),
            service_id: String::new(),
        },
        repair_of: String::new(),
    }
}

pub(crate) fn fixed_plan() -> MissionPlanProposal {
    MissionPlanProposal {
        scheduling: None,
        summary: CRITERION.into(),
        tasks: vec![task()],
        required_acceptance: vec![CRITERION.into()],
        // The reply is accepted for up to 15 minutes by the shared response store.
        budget: MissionBudget {
            max_rounds: 1,
            max_minutes: 20,
            max_repair_attempts: 0,
            max_total_tokens: None,
            max_cost: None,
            currency: None,
        },
    }
}

fn package_with_step(
    id: &str,
    version: &str,
    provider: &str,
    step_id: &str,
    step: Value,
) -> Outcome<WorkflowPackage> {
    let package: WorkflowPackage = serde_json::from_value(json!({
        "schema_version": "workflow_package.v1", "id": id, "version": version,
        "name": TITLE, "description": CRITERION, "min_agent_version": "0.1.0",
        "steps": [step], "supported_runtimes": [provider],
        "execution_policy": "segmented", "ui": {"mode": "standard", "entry": "", "surfaces": ["agent"]},
        "entrypoints": [{"id": "start", "at_step": step_id, "label": "开始"}],
        "default_entrypoint": "start",
        "exits": [{"id": "completed", "at_step": step_id, "label": "结束"}],
        "default_exitpoint": "completed"
    }))?;
    package.validate()?;
    Ok(package)
}

fn probe_step(step_id: &str) -> Value {
    json!({
        "id": step_id, "title": TITLE, "kind": "provider_defined",
        "execution_mode": "provider_defined", "risk_level": "read_only", "input": {}
    })
}

fn fixed_workflow(version: &str) -> Outcome<WorkflowPackage> {
    if !matches!(version, LEGACY_VERSION | SAMPLING_VERSION) {
        return Err(DENIED.into());
    }
    package_with_step(
        WORKFLOW_ID,
        version,
        EXECUTOR,
        LOOP_ID,
        json!({
            "id": LOOP_ID, "title": "等待微信确认并检查目录", "kind": "loop",
            "execution_mode": "long_running", "risk_level": "read_only",
            "loop": {
                "max_iterations": 2, "pause_for_feedback": true,
                "exit_when": {
                    "operator": "equals",
                    "path": "loops.CHECK-WORKSPACE.latest.steps.CHECK-DIRECTORY.finished",
                    "value": true
                },
                "steps": [probe_step(CHILD_ID)]
            }
        }),
    )
}

fn child_package(version: &str) -> Outcome<WorkflowPackage> {
    let parent = fixed_workflow(version)?;
    Ok(WorkflowPackage {
        steps: parent.steps[0]
            .loop_config
            .as_ref()
            .ok_or(DENIED)?
            .steps
            .clone(),
        candidate: None,
        execution_policy: "strict".into(),
        entrypoints: vec![],
        default_entrypoint: String::new(),
        default_exitpoint: String::new(),
        exits: vec![],
        ..parent
    })
}

fn verifier_package() -> Outcome<WorkflowPackage> {
    package_with_step(
        VERIFIER_WORKFLOW_ID,
        LEGACY_VERSION,
        VERIFIER_PROVIDER,
        VERIFIER_STEP_ID,
        probe_step(VERIFIER_STEP_ID),
    )
}

fn package_eq(actual: &WorkflowPackage, expected: &WorkflowPackage) -> Outcome<()> {
    if serde_json::to_value(actual)? != serde_json::to_value(expected)? {
        return Err(DENIED.into());
    }
    Ok(())
}

fn valid_scope(workspace: &MissionWorkspace) -> bool {
    workspace.permission_mode == "workspace_write"
        && workspace.adjustment_mode == MissionAdjustmentMode::ConfirmChanges
        && workspace.read_scope.is_empty()
        && workspace.write_scope.is_empty()
}

pub(crate) fn validate_fixed_handoff(
    input: &MissionHandoffInput,
    workflows: &WorkflowStore,
) -> Outcome<()> {
    if input.source_client != SOURCE_CLIENT
        || input.plan_mode != MissionPlanMode::Imported
        || input.imported_plan.as_ref() != Some(&fixed_plan())
        || !valid_scope(&input.workspace)
    {
        return Err(DENIED.into());
    }
    exact_package(workflows, &input.workflow)?;
    Ok(())
}

pub(crate) fn exact_package(
    workflows: &WorkflowStore,
    pin: &MissionWorkflowPin,
) -> Outcome<WorkflowPackage> {
    if pin.workflow_id != WORKFLOW_ID
        || !matches!(
            pin.workflow_version.as_str(),
            LEGACY_VERSION | SAMPLING_VERSION
        )
        || pin.entrypoint != "start"
    {
        return Err(DENIED.into());
    }
    let (package, _) = workflows.load_pinned_version(
        &pin.workflow_id,
        &pin.workflow_version,
        &pin.workflow_sha256,
    )?;
    package_eq(&package, &fixed_workflow(&pin.workflow_version)?)?;
    Ok(package)
}

fn pin_package(
    workflows: &WorkflowStore,
    staging: &Path,
    version: &str,
) -> Outcome<MissionWorkflowPin> {
    fs::create_dir_all(staging)?;
    let staging = staging.join(format!(
        "personal-workspace-check-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir(&staging)?;
    let result = (|| {
        crate::mission::export::write_package(&staging, &fixed_workflow(version)?)?;
        let installed = workflows.install_mission_method(&staging)?;
        Ok(MissionWorkflowPin {
            workflow_id: installed.package.id,
            workflow_version: installed.package.version,
            workflow_sha256: installed.package_digest,
            entrypoint: "start".into(),
        })
    })();
    let _ = fs::remove_file(staging.join("workflow.json"));
    let _ = fs::remove_dir(&staging);
    result
}

fn require_respond(tx: &Transaction<'_>, source: &AdmittedRequest) -> Outcome<()> {
    if source.provider_id != "weixin" || current_grant_revision(tx, source)?.is_none() {
        return Err(DENIED.into());
    }
    Ok(())
}

fn require_command(tx: &Transaction<'_>, record: &PersonalMissionRequest) -> Outcome<()> {
    let raw: String = tx.query_row(
        "SELECT event_json FROM channel_inbox WHERE request_id=?1",
        [&record.request_id],
        |row| row.get(0),
    )?;
    let event: InboundEvent = serde_json::from_str(&raw)?;
    if record.operation != WorkspaceOperationClass::ReadOnly
        || crate::channels::personal_text_dispatch::parse_check_command(&event.text)
            != Some(record.grant.grant_id.as_str())
    {
        return Err(DENIED.into());
    }
    Ok(())
}

impl LocalRunLedger {
    pub(crate) fn create_from_check_request(
        &self,
        missions: &MissionStore,
        workflows: &WorkflowStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        request_id: &str,
        now: i64,
    ) -> Outcome<String> {
        self.create_from_check_request_for_version(
            missions,
            workflows,
            owner,
            registry,
            request_id,
            now,
            SAMPLING_VERSION,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_from_check_request_for_version(
        &self,
        missions: &MissionStore,
        workflows: &WorkflowStore,
        owner: &LocalChannelIdentity,
        registry: &Registry,
        request_id: &str,
        now: i64,
        version: &str,
    ) -> Outcome<String> {
        let intent = {
            let mut connection = self.connection()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (record, source) = revalidate_personal_mission_request_on(
                self, &tx, owner, registry, request_id, now,
            )?;
            require_command(&tx, &record)?;
            require_respond(&tx, &source)?;
            let root = resolve_channel_workspace_grant_on(
                self,
                &tx,
                owner,
                &record.grant,
                &personal_endpoint_for_admission(&source),
                source.instance_generation,
                registry,
                record.operation,
                now,
            )?;
            tx.commit()?;
            MissionIntentInput {
                idempotency_key: record.managed_ref,
                source_client: SOURCE_CLIENT.into(),
                source_reference: request_id.into(),
                source_message_refs: vec![],
                context_summary: String::new(),
                title: TITLE.into(),
                objective: CRITERION.into(),
                workspace: MissionWorkspace {
                    execution_mode: String::new(),
                    root,
                    permission_mode: "workspace_write".into(),
                    adjustment_mode: MissionAdjustmentMode::ConfirmChanges,
                    read_scope: vec![],
                    write_scope: vec![],
                },
                acceptance_criteria: vec![CRITERION.into()],
            }
        };
        let record =
            self.freeze_personal_mission_intent(request_id, owner, registry, &intent, now)?;
        let fingerprint = entry::fingerprint(&intent)?;
        let mission = match missions.handoff_replay(&intent.idempotency_key, &fingerprint)? {
            Some(mission) => mission,
            None => missions.create_host_personal_check_handoff(
                &intent,
                pin_package(
                    workflows,
                    &crate::store::paths::agent_home().join("mission-team-drafts"),
                    version,
                )?,
                workflows,
            )?,
        };
        if mission.workspace != intent.workspace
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
        || mission
            .handoff
            .as_ref()
            .is_none_or(|handoff| handoff.source_client != SOURCE_CLIENT)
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

fn confirmed_task(mission: &MissionView) -> Outcome<&MissionTaskView> {
    let confirmation = mission.confirmation.as_ref().ok_or(DENIED)?;
    let [current] = mission.tasks.as_slice() else {
        return Err(DENIED.into());
    };
    if mission.status != MissionStatus::Active
        || !valid_scope(&mission.workspace)
        || mission.assignment.is_some()
        || mission.scheduling.is_some()
        || mission.plan_sha256 != confirmation.plan_sha256
        || !confirmation
            .selected_task_ids
            .iter()
            .map(String::as_str)
            .eq([TASK_ID])
        || !confirmation.approved_read_paths.is_empty()
        || !confirmation.approved_paths.is_empty()
        || !confirmation.approved_absolute_read_paths.is_empty()
        || !confirmation.approved_absolute_write_paths.is_empty()
        || current.spec != task()
        || mission
            .workflow
            .as_ref()
            .is_none_or(|workflow| workflow.workflow_id != WORKFLOW_ID)
    {
        return Err(DENIED.into());
    }
    Ok(current)
}

fn read_run(tx: &Transaction<'_>, run_id: &str) -> Outcome<LocalRun> {
    let raw: String = tx.query_row(
        "SELECT payload_json FROM local_runs WHERE run_id=?1",
        [run_id],
        |row| row.get(0),
    )?;
    LocalRun::decode_persisted(&raw)
}

fn check_run_shape(
    run: &LocalRun,
    run_id: &str,
    parent_run_id: &str,
    provider: &str,
    workflow_id: &str,
    step_id: &str,
) -> Outcome<()> {
    if run.run_id != run_id
        || run.parent_run_id != parent_run_id
        || run.runtime_provider != provider
        || run.execution_plan.as_ref().is_none_or(|plan| {
            plan.workflow_id != workflow_id
                || !plan
                    .active_step_ids
                    .iter()
                    .map(String::as_str)
                    .eq([step_id])
        })
        || !run.artifacts.is_empty()
        || run.steps.len() != 1
        || run.steps[0].step_id != step_id
    {
        return Err(DENIED.into());
    }
    Ok(())
}

fn check_input(tx: &Transaction<'_>, run: &LocalRun, input: &Value, digest: &str) -> Outcome<()> {
    let raw: String = tx.query_row(
        "SELECT payload_json FROM local_interactions WHERE interaction_id=?1",
        [&run.interaction_id],
        |row| row.get(0),
    )?;
    let interaction = InteractionEnvelope::decode_persisted(&raw)?;
    if interaction
        .business_context
        .pointer("/workflow/package_digest")
        .and_then(Value::as_str)
        != Some(digest)
        || interaction.business_context.get("input") != Some(input)
    {
        return Err(DENIED.into());
    }
    Ok(())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

struct CheckContext<'a> {
    ledger: &'a LocalRunLedger,
    missions: &'a MissionStore,
    owner: &'a LocalChannelIdentity,
    registry: &'a Registry,
    mission_id: &'a str,
    plan_sha256: &'a str,
    run_id: &'a str,
}

impl CheckContext<'_> {
    fn input(&self) -> Value {
        json!({"mission_id": self.mission_id, "plan_sha256": self.plan_sha256})
    }

    fn current(&self, state: TaskStatus) -> Outcome<MissionView> {
        let mission = self.missions.get(self.mission_id)?;
        let current = confirmed_task(&mission)?;
        if mission.plan_sha256 != self.plan_sha256
            || current.status != state
            || current.attempt_run_id != self.run_id
        {
            return Err(DENIED.into());
        }
        Ok(mission)
    }

    fn source(
        &self,
        tx: &Transaction<'_>,
        mission: &MissionView,
        at: i64,
    ) -> Outcome<(PersonalMissionRequest, AdmittedRequest)> {
        let handoff = mission.handoff.as_ref().ok_or(DENIED)?;
        let (record, source) = revalidate_personal_mission_request_on(
            self.ledger,
            tx,
            self.owner,
            self.registry,
            &handoff.source_reference,
            at,
        )
        .map_err(|_| UNAVAILABLE)?;
        require_command(tx, &record)?;
        let intent = record.frozen_intent()?.ok_or(DENIED)?;
        if record.mission_id.as_deref() != Some(self.mission_id)
            || handoff.source_client != SOURCE_CLIENT
            || handoff.idempotency_key != record.managed_ref
            || handoff.request_sha256 != entry::fingerprint(&intent)?
            || mission.workspace != intent.workspace
        {
            return Err(DENIED.into());
        }
        Ok((record, source))
    }

    fn pinned_root(
        &self,
        tx: &Transaction<'_>,
        mission: &MissionView,
    ) -> Outcome<(PinnedDirectory, u8)> {
        let (record, source) = self.source(tx, mission, now())?;
        // Verify the atomically claimed Weixin response and its still current
        // Respond revision. Generic Workflow feedback cannot admit this probe.
        let samples = self.claimed_confirmation(tx, mission, &record, &source)?;
        let root = pin_read_only_channel_workspace_grant_on(
            self.ledger,
            tx,
            self.owner,
            &record.grant,
            &personal_endpoint_for_admission(&source),
            source.instance_generation,
            self.registry,
            now(),
        )
        .map_err(|_| UNAVAILABLE)?;
        if root.path() != Path::new(&mission.workspace.root) {
            return Err(UNAVAILABLE.into());
        }
        Ok((root, samples))
    }

    fn claimed_confirmation(
        &self,
        tx: &Transaction<'_>,
        mission: &MissionView,
        record: &PersonalMissionRequest,
        source: &AdmittedRequest,
    ) -> Outcome<u8> {
        let Some(raw) = tx
            .query_row(
                "SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id=?2
             AND event_type='question_resolved' ORDER BY sequence DESC LIMIT 1",
                [self.run_id, LOOP_ID],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        else {
            return Err(UNAVAILABLE.into());
        };
        let event: RuntimeEvent = serde_json::from_str(&raw)?;
        let pending_id = event.payload["mission_response_id"]
            .as_str()
            .ok_or(UNAVAILABLE)?;
        let Some((snapshot, question_event_id)) = tx
            .query_row(
                "SELECT snapshot,question_event_id FROM channel_personal_mission_prompts
             WHERE pending_id=?1 AND source_request_id=?2 AND mission_id=?3 AND task_id=?4
             AND run_id=?5 AND claimed_at IS NOT NULL",
                rusqlite::params![
                    pending_id,
                    record.request_id,
                    self.mission_id,
                    TASK_ID,
                    self.run_id
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Err(UNAVAILABLE.into());
        };
        let snapshot: Value = serde_json::from_str(&snapshot)?;
        let revision = snapshot["weixin_respond_revision"].as_u64();
        let version = &mission.workflow.as_ref().ok_or(DENIED)?.workflow_version;
        let samples = event.payload["feedback"]
            .as_str()
            .and_then(|reply| samples_from_reply(version, reply))
            .ok_or(UNAVAILABLE)?;
        let question: PendingMissionQuestion = serde_json::from_value(snapshot)?;
        if source.provider_id != "weixin"
            || event.event_type != RuntimeEventType::QuestionResolved
            || event.event_id != format!("mission-response:{pending_id}")
            || event.run_id != self.run_id
            || event.step_id != LOOP_ID
            || event.payload["question_event_id"] != question_event_id
            || event.payload["iteration"] != 1
            || question.question_event_id != question_event_id
            || question.mission_id != self.mission_id
            || question.task_id != TASK_ID
            || question.run_id != self.run_id
            || question.step_id != LOOP_ID
            || question.iteration != 1
            || question.plan_revision != mission.plan_revision
            || question.plan_sha256 != self.plan_sha256
            || revision.is_none()
            || current_grant_revision(tx, source)?.map(u64::from) != revision
        {
            return Err(UNAVAILABLE.into());
        }
        Ok(samples)
    }
}

pub(crate) struct WorkspaceCheckExecutor<'a>(CheckContext<'a>);

impl<'a> WorkspaceCheckExecutor<'a> {
    pub(crate) fn new(
        ledger: &'a LocalRunLedger,
        missions: &'a MissionStore,
        owner: &'a LocalChannelIdentity,
        registry: &'a Registry,
        mission_id: &'a str,
        plan_sha256: &'a str,
        run_id: &'a str,
    ) -> Self {
        Self(CheckContext {
            ledger,
            missions,
            owner,
            registry,
            mission_id,
            plan_sha256,
            run_id,
        })
    }
}

fn check_output(result: &str) -> WorkflowStepExecution {
    WorkflowStepExecution::output(json!({"finished": result != WAITING, "result": result}))
}

// Counts successful opens without returning entries or errors from the directory.
fn open_directory_samples(samples: u8, mut open: impl FnMut() -> bool) -> u8 {
    (0..samples).take_while(|_| open()).count() as u8
}

impl WorkflowStepExecutor for WorkspaceCheckExecutor<'_> {
    fn execute(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Outcome<WorkflowStepExecution> {
        let context = &self.0;
        let runtime = &input["workflow_context"];
        let loop_state = &runtime["loops"][LOOP_ID];
        let iteration = loop_state["iteration"].as_u64().ok_or(DENIED)?;
        let child_id = child_run_id(context.run_id, iteration);
        if step.id != CHILD_ID
            || runtime["run"]["run_id"] != child_id
            || runtime["input"]["mission_id"] != context.mission_id
            || runtime["input"]["plan_sha256"] != context.plan_sha256
            || !matches!(iteration, 1 | 2)
        {
            return Err(DENIED.into());
        }

        let mut db = context.ledger.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mission = context.current(TaskStatus::Running)?;
        let parent = read_run(&tx, context.run_id)?;
        check_run_shape(&parent, context.run_id, "", EXECUTOR, WORKFLOW_ID, LOOP_ID)?;
        let pin = mission.workflow.as_ref().ok_or(DENIED)?;
        let version = &pin.workflow_version;
        package_eq(package, &child_package(version)?)?;
        check_input(&tx, &parent, &context.input(), &pin.workflow_sha256)?;
        let child = read_run(&tx, &child_id)?;
        check_run_shape(
            &child,
            &child_id,
            context.run_id,
            EXECUTOR,
            WORKFLOW_ID,
            CHILD_ID,
        )?;
        let mut child_input = context.input();
        child_input["_workflow_parent_steps"] = json!({});
        // The runner copies the parent's source_root to the strict child.
        check_input(&tx, &child, &child_input, &pin.workflow_sha256)?;
        if parent.status != LocalRunStatus::Running
            || parent.steps[0].status != LocalStepStatus::Running
            || child.status != LocalRunStatus::Running
            || child.steps[0].status != LocalStepStatus::Running
        {
            return Err(DENIED.into());
        }
        if iteration == 1 {
            let (_, source) = context.source(&tx, &mission, now())?;
            require_respond(&tx, &source)?;
            return Ok(check_output(WAITING));
        }
        let feedback = loop_state["last_user_feedback"]["text"].as_str();
        if feedback == Some(CANCELED) {
            return Ok(check_output(CANCELLED));
        }
        let Some(requested) = feedback.and_then(|reply| samples_from_reply(version, reply)) else {
            return Ok(check_output(UNRECOGNIZED));
        };
        let (root, claimed) = match context.pinned_root(&tx, &mission) {
            Ok(bound) => bound,
            Err(error) if error.to_string() == UNAVAILABLE => {
                return Ok(check_output(AUTHORIZATION_UNAVAILABLE));
            }
            Err(error) => return Err(error),
        };
        if requested != claimed {
            return Err(DENIED.into());
        }
        let completed = open_directory_samples(claimed, || fs::read_dir(root.path()).is_ok());
        let mut output = check_output(if completed == claimed {
            READABLE
        } else {
            NOT_READABLE
        });
        if version == SAMPLING_VERSION {
            output.output["samples_completed"] = json!(completed);
        }
        Ok(output)
    }
}

fn latest_step_output(tx: &Transaction<'_>, run_id: &str, step: &str) -> Outcome<Value> {
    let raw: String = tx.query_row(
        "SELECT payload_json FROM runtime_events WHERE run_id=?1 AND step_id=?2
         AND event_type='tool_completed' ORDER BY sequence DESC LIMIT 1",
        [run_id, step],
        |row| row.get(0),
    )?;
    let event: RuntimeEvent = serde_json::from_str(&raw)?;
    if event.event_type != RuntimeEventType::ToolCompleted
        || event.run_id != run_id
        || event.step_id != step
    {
        return Err(DENIED.into());
    }
    Ok(event.payload["output"].clone())
}

fn child_run_id(parent_run_id: &str, iteration: u64) -> String {
    format!("workflow_run_{parent_run_id}_loop_{LOOP_ID}_{iteration}")
}

fn implementation_result(tx: &Transaction<'_>, context: &CheckContext<'_>) -> Outcome<Value> {
    let run = read_run(tx, context.run_id)?;
    check_run_shape(&run, context.run_id, "", EXECUTOR, WORKFLOW_ID, LOOP_ID)?;
    let child_id = child_run_id(context.run_id, 2);
    let child = read_run(tx, &child_id)?;
    check_run_shape(
        &child,
        &child_id,
        context.run_id,
        EXECUTOR,
        WORKFLOW_ID,
        CHILD_ID,
    )?;
    if run.status != LocalRunStatus::Succeeded
        || run.steps[0].status != LocalStepStatus::Succeeded
        || child.status != LocalRunStatus::Succeeded
        || child.steps[0].status != LocalStepStatus::Succeeded
    {
        return Err(DENIED.into());
    }
    let parent_output = latest_step_output(tx, context.run_id, LOOP_ID)?;
    let result = latest_step_output(tx, &child_id, CHILD_ID)?;
    let iteration = &parent_output["iterations"][1];
    if parent_output["exit"] != "exit_when"
        || iteration["run_id"] != child_id
        || iteration["steps"][CHILD_ID] != result
        || result["finished"] != true
        || !matches!(
            result["result"].as_str(),
            Some(READABLE | NOT_READABLE | CANCELLED | UNRECOGNIZED | AUTHORIZATION_UNAVAILABLE)
        )
    {
        return Err(DENIED.into());
    }
    Ok(result)
}

fn verifier_shape(run: &LocalRun, run_id: &str) -> Outcome<()> {
    check_run_shape(
        run,
        run_id,
        "",
        VERIFIER_PROVIDER,
        VERIFIER_WORKFLOW_ID,
        VERIFIER_STEP_ID,
    )
}

struct Verifier<'a> {
    context: &'a CheckContext<'a>,
    run_id: &'a str,
    input: &'a Value,
}

impl Verifier<'_> {
    fn checked<T>(
        &self,
        phase: LocalRunStatus,
        consume: impl FnOnce(Value) -> Outcome<T>,
    ) -> Outcome<T> {
        let c = self.context;
        let mut db = c.ledger.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mission = c.current(TaskStatus::AwaitingVerification)?;
        c.missions
            .assert_verification_ownership(c.mission_id, TASK_ID, c.run_id)?;
        let verifier = read_run(&tx, self.run_id)?;
        verifier_shape(&verifier, self.run_id)?;
        check_input(&tx, &verifier, self.input, "")?;
        let implementation = read_run(&tx, c.run_id)?;
        let pin = mission.workflow.as_ref().ok_or(DENIED)?;
        check_input(&tx, &implementation, &c.input(), &pin.workflow_sha256)?;
        let implementation_output = implementation_result(&tx, c)?;
        if mission.tasks[0].verification_run_id != self.run_id
            || verifier.status != phase
            || implementation_output["result"] != READABLE
        {
            return Err(DENIED.into());
        }
        let (pinned, samples) = c.pinned_root(&tx, &mission)?;
        let mut verification_output = json!({"readable": true});
        if pin.workflow_version == SAMPLING_VERSION {
            if implementation_output["samples_completed"].as_u64() != Some(u64::from(samples)) {
                return Err(DENIED.into());
            }
            verification_output["samples_completed"] = json!(samples);
        }
        if phase == LocalRunStatus::Succeeded
            && (verifier.steps[0].status != LocalStepStatus::Succeeded
                || latest_step_output(&tx, self.run_id, VERIFIER_STEP_ID)? != verification_output)
        {
            return Err(DENIED.into());
        }
        if open_directory_samples(samples, || fs::read_dir(pinned.path()).is_ok()) != samples {
            return Err(UNAVAILABLE.into());
        }
        // Keep the grant fence and directory handles until the Mission result is committed.
        let result = consume(verification_output)?;
        tx.commit()?;
        Ok(result)
    }
}

impl WorkflowStepExecutor for Verifier<'_> {
    fn execute(
        &self,
        package: &WorkflowPackage,
        step: &WorkflowStep,
        input: &Value,
    ) -> Outcome<WorkflowStepExecution> {
        package_eq(package, &verifier_package()?)?;
        let runtime = &input["workflow_context"];
        if step.id != VERIFIER_STEP_ID
            || runtime["run"]["run_id"] != self.run_id
            || runtime["input"] != *self.input
        {
            return Err(DENIED.into());
        }
        self.checked(LocalRunStatus::Running, |output| {
            Ok(WorkflowStepExecution::output(output))
        })
    }
}

fn run_verification(
    runner: &WorkflowRunner,
    executor: &WorkspaceCheckExecutor<'_>,
    task: &MissionTaskView,
) -> Outcome<Value> {
    let c = &executor.0;
    c.missions
        .assert_verification_ownership(c.mission_id, TASK_ID, c.run_id)?;
    let request_id = format!("verify_personal_workspace_check_{}", c.mission_id);
    let run_id = format!("workflow_run_{request_id}");
    if !task.verification_run_id.is_empty() && task.verification_run_id != run_id {
        return Err(DENIED.into());
    }
    let mut input = c.input();
    input["implementation_run_id"] = json!(c.run_id);
    let package = verifier_package()?;
    let run = match c.ledger.get_run(&run_id)? {
        Some(run) => run,
        None if task.verification_run_id.is_empty() => {
            runner.start(&c.owner.installation_id, &package, &request_id, &input)?
        }
        None => return Err(DENIED.into()),
    };
    verifier_shape(&run, &run_id)?;
    {
        let mut db = c.ledger.connection()?;
        let tx = db.transaction()?;
        check_input(&tx, &run, &input, "")?;
    }
    c.missions
        .begin_verification_attempt(c.mission_id, TASK_ID, &run_id)?;
    let verifier = Verifier {
        context: c,
        run_id: &run_id,
        input: &input,
    };
    let terminal = run_ready(runner, c.ledger, &package, run, &input, &verifier)?;
    if !terminal.status.is_terminal() {
        return Ok(json!({"dispatched": false, "run_status": terminal.status}));
    }
    let record = |passed: bool| -> Outcome<Value> {
        let reason = if passed {
            ""
        } else {
            "授权或目录可访问性复核未通过"
        };
        let event = c.missions.append_event(
            c.mission_id,
            "host_verification_checked",
            TASK_ID,
            if passed {
                "授权目录可访问性复核通过"
            } else {
                reason
            },
            json!({
                "plan_sha256": c.plan_sha256, "implementation_run_id": c.run_id,
                "verification_run_id": run_id, "passed": passed
            }),
        )?;
        let evidence = [
            format!("local-run:{run_id}"),
            format!("mission-event:{}", event.event_id),
        ];
        let mission = c.missions.record_verification_result(
            c.mission_id,
            TASK_ID,
            c.run_id,
            &run_id,
            passed,
            &evidence,
            reason,
        )?;
        Ok(json!({"dispatched": true, "run_id": run_id, "passed": passed, "mission": mission}))
    };

    if terminal.status == LocalRunStatus::Succeeded {
        let mut recording = false;
        match verifier.checked(LocalRunStatus::Succeeded, |_| {
            recording = true;
            record(true)
        }) {
            Ok(value) => return Ok(value),
            Err(error) if recording => return Err(error),
            Err(_) => {}
        }
    }
    record(false)
}

fn run_ready(
    runner: &WorkflowRunner,
    ledger: &LocalRunLedger,
    package: &WorkflowPackage,
    run: LocalRun,
    input: &Value,
    executor: &dyn WorkflowStepExecutor,
) -> Outcome<LocalRun> {
    if !matches!(run.status, LocalRunStatus::Queued | LocalRunStatus::Running) {
        return Ok(run);
    }
    let run_id = run.run_id.clone();
    match runner.run_ready(package, run, input, executor) {
        Ok(outcome) => Ok(outcome.run),
        Err(error) if error.to_string().contains("leased by another process") => {
            ledger.get_run(&run_id)?.ok_or_else(|| DENIED.into())
        }
        Err(error) => Err(error),
    }
}

/// Caller owns the same Mission dispatch lock used by desktop controls.
pub(crate) fn dispatch_locked(
    missions: &MissionStore,
    mission_id: &str,
    home: &Path,
    allow_start: bool,
) -> Outcome<Value> {
    let ledger = LocalRunLedger::open_default()?;
    let owner = crate::channels::local_identity::load(home)?.ok_or(DENIED)?;
    let registry = Registry::load()?;
    let workflows = WorkflowStore::open_default_read_only()?;
    dispatch_with(
        &WorkflowRunner::open_default()?,
        &ledger,
        missions,
        &workflows,
        &owner,
        &registry,
        mission_id,
        allow_start,
    )
}

#[allow(clippy::too_many_arguments)]
fn dispatch_with(
    runner: &WorkflowRunner,
    ledger: &LocalRunLedger,
    missions: &MissionStore,
    workflows: &WorkflowStore,
    owner: &LocalChannelIdentity,
    registry: &Registry,
    mission_id: &str,
    allow_start: bool,
) -> Outcome<Value> {
    let mission = missions.get(mission_id)?;
    if mission.status != MissionStatus::Active {
        return Ok(json!({"dispatched": false, "reason": "任务尚未确认或已停止"}));
    }
    let task = confirmed_task(&mission)?;
    let pin = mission.workflow.as_ref().ok_or(DENIED)?;
    let package = exact_package(workflows, pin)?;
    let request_id = format!("personal_workspace_check_{mission_id}");
    let run_id = format!("workflow_run_{request_id}");
    let executor = WorkspaceCheckExecutor::new(
        ledger,
        missions,
        owner,
        registry,
        mission_id,
        &mission.plan_sha256,
        &run_id,
    );
    let context = &executor.0;
    let input = context.input();
    let run = match task.status {
        TaskStatus::Ready if allow_start && task.attempt_run_id.is_empty() => {
            {
                let mut db = ledger.connection()?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let (_, source) = context.source(&tx, &mission, now())?;
                require_respond(&tx, &source)?;
            }
            match ledger.get_run(&run_id)? {
                Some(run) if run.status == LocalRunStatus::Queued => run,
                None => runner.start(&owner.installation_id, &package, &request_id, &input)?,
                Some(_) => return Err(DENIED.into()),
            }
        }
        TaskStatus::Running | TaskStatus::AwaitingVerification if task.attempt_run_id == run_id => {
            ledger.get_run(&run_id)?.ok_or(DENIED)?
        }
        TaskStatus::Running | TaskStatus::AwaitingVerification => return Err(DENIED.into()),
        _ => return Ok(json!({"dispatched": false, "reason": "当前步骤不可派发"})),
    };
    check_run_shape(&run, &run_id, "", EXECUTOR, WORKFLOW_ID, LOOP_ID)?;
    {
        let mut db = ledger.connection()?;
        let tx = db.transaction()?;
        check_input(&tx, &run, &input, &pin.workflow_sha256)?;
    }
    if task.status == TaskStatus::AwaitingVerification {
        return run_verification(runner, &executor, task);
    }
    if matches!(run.status, LocalRunStatus::Queued | LocalRunStatus::Running) {
        missions.begin_task_attempt(mission_id, TASK_ID, &run_id)?;
    }
    let outcome = run_ready(runner, ledger, &package, run, &input, &executor)?;
    let (updated_mission, verification_pending) = match outcome.status {
        LocalRunStatus::Succeeded => {
            let mut db = ledger.connection()?;
            let tx = db.transaction()?;
            let result = implementation_result(&tx, context)?;
            let reason = match result["result"].as_str() {
                Some(READABLE) => {
                    let updated = missions.await_task_verification(
                        mission_id,
                        TASK_ID,
                        &run_id,
                        "授权目录可以打开，等待独立复核",
                    )?;
                    return Ok(json!({
                        "dispatched": true, "task_id": TASK_ID, "run_id": run_id,
                        "run_status": outcome.status, "verification_pending": true, "mission": updated,
                    }));
                }
                Some(CANCELLED) => "已根据微信回复取消目录检查",
                Some(UNRECOGNIZED) => "未收到规定的确认回复，目录检查结束",
                Some(AUTHORIZATION_UNAVAILABLE) => "当前授权无法继续目录检查",
                Some(NOT_READABLE) => "无法打开授权目录",
                _ => return Err(DENIED.into()),
            };
            (
                missions.complete_task_attempt(
                    mission_id,
                    TASK_ID,
                    &run_id,
                    false,
                    &[format!("local-run:{run_id}")],
                    reason,
                )?,
                false,
            )
        }
        LocalRunStatus::Failed | LocalRunStatus::Canceled => (
            missions.complete_task_attempt(
                mission_id,
                TASK_ID,
                &run_id,
                false,
                &[format!("local-run:{run_id}")],
                "本机目录检查运行已停止",
            )?,
            false,
        ),
        _ => {
            return Ok(json!({"dispatched": false, "run_id": run_id, "run_status": outcome.status}))
        }
    };
    Ok(json!({
        "dispatched": true, "task_id": TASK_ID, "run_id": run_id, "run_status": outcome.status,
        "verification_pending": verification_pending, "mission": updated_mission,
    }))
}

#[cfg(test)]
mod workspace_selection_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        channels::{
            contracts::{
                ChannelInstance, ChannelRealm, ConversationKind, EndpointBinding,
                CHANNEL_PROTOCOL_VERSION,
            },
            credentials::{ChannelSecretStore, SecretPurpose},
            weixin_work,
        },
        store::local_runs::{
            channel_records::ChannelIngressItem,
            channel_session_profiles::PersonalChatCreateIntent,
            channel_work_queue::ChannelInboxOutcome,
            personal_mission_response::PersonalMissionResponses,
        },
        workspace_registry::{RegistryProject, RegistryWorkspace},
    };
    use std::path::PathBuf;

    const SESSION: &str = "managed:11bdf9aa-bd86-4e01-a962-18ef0e49f1d1";

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn check_preset_resumes_exact_attempt_and_independently_verifies() -> Outcome<()> {
        scenario(SAMPLING_VERSION, CONFIRM, false, false)
    }

    #[test]
    fn check_preset_accepts_bounded_sample_count_and_resumes_original_run() -> Outcome<()> {
        scenario(SAMPLING_VERSION, "2", false, false)
    }

    #[test]
    fn check_preset_legacy_pending_only_accepts_its_original_answers() -> Outcome<()> {
        scenario(LEGACY_VERSION, CONFIRM, false, false)
    }

    #[test]
    fn check_preset_cancellation_finishes_without_verification() -> Outcome<()> {
        scenario(SAMPLING_VERSION, CANCELED, false, false)
    }

    #[test]
    fn check_preset_revoked_workspace_grant_after_answer_prevents_check() -> Outcome<()> {
        scenario(SAMPLING_VERSION, "3", true, false)
    }

    #[test]
    fn check_preset_revoked_response_before_verification_prevents_completion() -> Outcome<()> {
        scenario(SAMPLING_VERSION, "2", false, true)
    }

    #[test]
    fn check_preset_samples_use_the_requested_bound_and_stop_on_failure() {
        let mut opens = 0;
        assert_eq!(
            open_directory_samples(3, || {
                opens += 1;
                true
            }),
            3
        );
        assert_eq!(opens, 3);
        opens = 0;
        assert_eq!(
            open_directory_samples(3, || {
                opens += 1;
                opens == 1
            }),
            1
        );
        assert_eq!(opens, 2);
    }

    fn scenario(
        version: &str,
        answer: &str,
        revoke_workspace: bool,
        revoke_when_awaiting: bool,
    ) -> Outcome<()> {
        let scratch = Scratch(
            std::env::temp_dir().join(format!("himind-a07-check-{:016x}", rand::random::<u64>())),
        );
        let workspace = scratch.0.join("workspace");
        fs::create_dir_all(&workspace)?;
        fs::write(
            workspace.join("private-fixture-name.txt"),
            "private fixture",
        )?;
        let ledger = LocalRunLedger::new(scratch.0.join("local.sqlite3"));
        let missions = MissionStore::new(scratch.0.join("missions.sqlite3"));
        let workflows = WorkflowStore::new(scratch.0.join("workflows"));
        let owner = LocalChannelIdentity {
            installation_id: "query-install".into(),
            local_principal_id: "query-owner".into(),
        };
        let secrets = ChannelSecretStore::at(scratch.0.join("secrets.json"));
        let registry = Registry {
            projects: vec![RegistryProject {
                id: "fixture-project".into(),
                ..Default::default()
            }],
            workspaces: vec![RegistryWorkspace {
                id: "fixture-workspace".into(),
                project_id: "fixture-project".into(),
                path: workspace.to_string_lossy().into_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let create = PersonalChatCreateIntent {
            managed_session_id: SESSION.into(),
            installation_id: owner.installation_id.clone(),
            local_principal_id: owner.local_principal_id.clone(),
            policy_version: 1,
            policy_sha256: "a".repeat(64),
            create_binding:
                crate::store::local_runs::channel_session_profiles::test_personal_chat_binding(),
        };
        ledger.reserve_personal_chat_session_create("fixture-create", &create)?;
        ledger.mark_personal_chat_native_created(
            "fixture-create",
            &owner.installation_id,
            &owner.local_principal_id,
            "fixture-native-session",
        )?;
        ledger.finish_personal_chat_session_create(
            "fixture-create",
            &owner.installation_id,
            &owner.local_principal_id,
        )?;
        let (instance, endpoint) = activate_weixin(&ledger, &owner, &secrets)?;
        let set_respond = |revision, enabled| {
            ledger.set_weixin_respond_grant(
                &owner.installation_id,
                &owner.local_principal_id,
                &instance.instance_id,
                instance.generation,
                revision,
                enabled,
                &secrets,
            )
        };
        let at = now();
        let lease = ledger.acquire_channel_receiver(
            &instance.instance_id,
            instance.generation,
            "fixture-worker",
            at,
            60,
        )?;
        let providers = weixin_work::personal_provider_registry()?;
        let draft = ledger.prepare_channel_workspace_grant(
            &owner,
            &endpoint,
            instance.generation,
            &registry,
            "fixture-project",
            "fixture-workspace",
            WorkspaceOperationClass::ReadOnly,
            at,
            at + 600,
        )?;
        let grant =
            ledger.issue_confirmed_channel_workspace_grant(&owner, &registry, &draft, at)?;
        let event = |id: &str, text: String| InboundEvent {
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            instance_id: instance.instance_id.clone(),
            generation: instance.generation,
            external_event_id: id.into(),
            external_conversation_id: endpoint.external_conversation_id.clone(),
            external_thread_id: None,
            external_sender_id: endpoint.external_sender_id.clone(),
            conversation_kind: ConversationKind::Direct,
            text,
            attachment_handles: vec![],
        };
        let cursor = secrets.put(
            &instance,
            &SecretPurpose::ReceiveCursor,
            None,
            "fixture-cursor",
        )?;
        let reply_context_handle = secrets
            .put(
                &instance,
                &SecretPurpose::SendContext {
                    external_sender_id: endpoint.external_sender_id.clone(),
                },
                None,
                "fixture-original-context",
            )?
            .handle;
        let cursor = ledger
            .commit_active_channel_ingress(
                &lease,
                None,
                &cursor.handle,
                &[ChannelIngressItem::EventWithReplyContext(
                    event("check-request", format!("/check {}", grant.grant_id)),
                    reply_context_handle.clone(),
                )],
                &endpoint,
                at,
            )?
            .cursor;
        let request = ledger.queue_personal_mission_event(
            &providers,
            &lease,
            "check-request",
            &owner,
            &registry,
            &grant,
            WorkspaceOperationClass::ReadOnly,
            at,
        )?;
        let create_mission = || {
            if version == LEGACY_VERSION {
                ledger.create_from_check_request_for_version(
                    &missions,
                    &workflows,
                    &owner,
                    &registry,
                    &request.request_id,
                    at,
                    version,
                )
            } else {
                ledger.create_from_check_request(
                    &missions,
                    &workflows,
                    &owner,
                    &registry,
                    &request.request_id,
                    at,
                )
            }
        };
        assert_eq!(create_mission().unwrap_err().to_string(), DENIED);
        assert!(set_respond(0, true)?.enabled);
        assert_eq!(create_mission()?, request.managed_ref);
        assert_eq!(create_mission()?, request.managed_ref);
        let id = {
            let mut db = ledger.connection()?;
            let tx = db.transaction()?;
            super::super::personal_mission_request_store::read_personal_mission_request_on(
                &tx,
                &request.request_id,
            )?
            .ok_or("fixture request disappeared")?
            .mission_id
            .ok_or("fixture Mission not linked")?
        };
        let mission = missions.get(&id)?;
        assert_eq!(mission.status, MissionStatus::AwaitingConfirmation);
        let runner = WorkflowRunner::with_ledger(ledger.clone());
        let dispatch = |allow_start| {
            dispatch_with(
                &runner,
                &ledger,
                &missions,
                &workflows,
                &owner,
                &registry,
                &id,
                allow_start,
            )
        };
        assert_eq!(dispatch(false)?["dispatched"], false);
        let tasks = [TASK_ID.into()];
        assert!(missions
            .confirm_plan(&id, &mission.plan_sha256, &tasks, &[], &[], &[], "desktop")
            .is_err());
        missions.confirm_plan_from_desktop_with_store(
            &workflows,
            &id,
            &mission.plan_sha256,
            &tasks,
            &[],
            &[],
            &[],
            "desktop",
        )?;
        assert_eq!(dispatch(false)?["dispatched"], false);
        assert!(ledger.list_runs(10)?.is_empty());
        assert_eq!(dispatch(true)?["run_status"], "waiting");
        let original = missions.get(&id)?.tasks[0].attempt_run_id.clone();
        assert!(!original.is_empty());
        assert_eq!(ledger.list_runs(10)?.len(), 2);
        assert!(ledger.list_events(&original)?.into_iter().any(|event| {
            event.event_type == RuntimeEventType::QuestionRequested
                && event.payload["iteration"] == 1
        }));
        assert_eq!(dispatch(false)?["run_status"], "waiting");
        let responses = PersonalMissionResponses {
            ledger: &ledger,
            missions: &missions,
            owner: &owner,
            workspaces: &registry,
        };
        let pending = responses.register(&request.request_id, TASK_ID, at)?;
        if version == LEGACY_VERSION {
            // Publish the current version with the old question still waiting.
            // The older pin, pending ID, and delivery wording remain usable.
            let new_pin = pin_package(&workflows, &scratch.0.join("staging"), SAMPLING_VERSION)?;
            assert_eq!(new_pin.workflow_version, SAMPLING_VERSION);
            assert_eq!(
                responses.register(&request.request_id, TASK_ID, at)?,
                pending
            );
        }
        let mut notice_cursor = 0;
        assert!(crate::store::local_runs::channel_records::weixin_question_notice::enqueue_waiting_questions_for(
            &responses, &lease, &mut notice_cursor, at,
        )?);
        let notice = ledger
            .pending_weixin_question_delivery(&lease, at)?
            .ok_or("question outbox record missing")?;
        assert!(notice
            .intent
            .text
            .contains(&format!("/answer {pending} 确认")));
        assert!(notice
            .intent
            .text
            .contains(&format!("/answer {pending} 取消")));
        assert!(!notice.intent.text.contains(&grant.grant_id));
        assert_eq!(
            notice.intent.text.contains(&format!("/answer {pending} 2")),
            version == SAMPLING_VERSION,
        );
        ledger.finish_channel_inbox(&lease, at, "check-request", ChannelInboxOutcome::Completed)?;
        let mut events = Vec::new();
        let mut denied = vec!["更改目录", "0", "4", "02"];
        if version == LEGACY_VERSION {
            denied.push("2");
        }
        for (index, value) in denied.iter().enumerate() {
            events.push(event(
                &format!("invalid-check-answer-{index}"),
                format!("/answer {pending} {value}"),
            ));
        }
        events.push(event("check-answer", format!("/answer {pending} {answer}")));
        let mut answer_items: Vec<_> = events[..denied.len()]
            .iter()
            .cloned()
            .map(ChannelIngressItem::Event)
            .collect();
        answer_items.push(ChannelIngressItem::EventWithReplyContext(
            events.last().ok_or("fixture answer event missing")?.clone(),
            reply_context_handle.clone(),
        ));
        let answer_batch = ledger.commit_channel_ingress(
            &lease,
            Some(&cursor),
            "fixture-answer-cursor",
            &answer_items,
            at,
        )?;
        for event in &events[..denied.len()] {
            let invalid = ledger
                .channel_inbox_record(&instance.instance_id, &event.external_event_id)?
                .ok_or("invalid fixture answer inbox missing")?;
            assert_eq!(
                weixin_work::process_mission_answer(&responses, &providers, &lease, &invalid, at)?,
                Some(ChannelInboxOutcome::Ignored)
            );
            assert!(ledger.channel_admission(&invalid.request_id)?.is_none());
        }
        let reservation: Option<String> = ledger.connection()?.query_row(
            "SELECT response_request_id FROM channel_personal_mission_prompts WHERE pending_id=?1",
            [&pending],
            |row| row.get(0),
        )?;
        assert_eq!(reservation, None);
        assert_eq!(
            ledger.get_run(&original)?.ok_or("run missing")?.status,
            LocalRunStatus::Waiting
        );
        let reply = ledger
            .channel_inbox_record(&instance.instance_id, "check-answer")?
            .ok_or("fixture answer inbox missing")?;
        assert_eq!(
            weixin_work::process_mission_answer(&responses, &providers, &lease, &reply, at)?,
            Some(ChannelInboxOutcome::Completed)
        );
        use crate::store::local_runs::channel_records::weixin_question_notice;
        let feedback_for =
            |inbox: &crate::store::local_runs::channel_records::ChannelInboxRecord| {
                let delivery_id = format!(
                    "{}{:x}",
                    weixin_question_notice::ANSWER_FEEDBACK_PREFIX,
                    <sha2::Sha256 as sha2::Digest>::digest(inbox.request_id.as_bytes())
                );
                let record = ledger
                    .channel_delivery(&delivery_id)?
                    .ok_or("answer feedback missing")?;
                assert_eq!(record.attempts, 0);
                assert_eq!(record.intent.source_event_id, inbox.event.external_event_id);
                assert_eq!(
                    record.intent.sealed_context_handle,
                    inbox.reply_context_handle
                );
                Ok::<_, Box<dyn std::error::Error>>(record)
            };
        let accepted_feedback = feedback_for(&reply)?;
        assert!(accepted_feedback.intent.text.starts_with("答复已受理。"));
        assert_eq!(
            weixin_question_notice::authorize(
                &ledger,
                &lease,
                &owner,
                &accepted_feedback.intent.delivery_id,
                at,
            )?,
            Some(accepted_feedback.intent.clone())
        );
        assert_eq!(
            ledger.get_run(&original)?.ok_or("run missing")?.status,
            LocalRunStatus::Queued
        );
        assert_eq!(
            weixin_work::process_mission_answer(&responses, &providers, &lease, &reply, at)?,
            Some(ChannelInboxOutcome::Completed)
        );
        if revoke_workspace {
            ledger.revoke_channel_workspace_grant(&owner, &grant, now())?;
        }
        let outcome = dispatch(false)?;
        assert_eq!(outcome["run_id"], original);
        let mission = missions.get(&id)?;
        assert_eq!(mission.tasks[0].attempt_run_id, original);
        assert_eq!(ledger.list_runs(10)?.len(), 3);
        assert_eq!(
            ledger
                .get_run(&child_run_id(&original, 2))?
                .ok_or("second child missing")?
                .parent_run_id,
            original
        );
        if let Some(samples) = samples_from_reply(version, answer).filter(|_| !revoke_workspace) {
            let expected = if version == LEGACY_VERSION {
                Value::Null
            } else {
                json!(samples)
            };
            let mut db = ledger.connection()?;
            let tx = db.transaction()?;
            let step_output = latest_step_output(&tx, &child_run_id(&original, 2), CHILD_ID)?;
            assert_eq!(step_output["samples_completed"], expected);
            tx.commit()?;
            assert_eq!(mission.tasks[0].status, TaskStatus::AwaitingVerification);
            assert!(mission.tasks[0].verification_run_id.is_empty());
            if revoke_when_awaiting {
                assert!(!set_respond(1, false)?.enabled);
            }
            assert_eq!(dispatch(false)?["passed"], !revoke_when_awaiting);
            let mission = missions.get(&id)?;
            assert_eq!(
                mission.tasks[0].verification_passed,
                Some(!revoke_when_awaiting)
            );
            assert_ne!(mission.tasks[0].verification_run_id, original);
            if !revoke_when_awaiting {
                let tx = db.transaction()?;
                let verification = latest_step_output(
                    &tx,
                    &mission.tasks[0].verification_run_id,
                    VERIFIER_STEP_ID,
                )?;
                assert_eq!(verification["samples_completed"], expected);
            }
            assert_eq!(ledger.list_runs(10)?.len(), 4);
            assert_eq!(
                mission.tasks[0].status,
                if revoke_when_awaiting {
                    TaskStatus::Failed
                } else {
                    TaskStatus::Completed
                }
            );
        } else {
            assert_eq!(mission.tasks[0].status, TaskStatus::Failed);
            assert!(mission.tasks[0].verification_run_id.is_empty());
            assert_eq!(dispatch(false)?["dispatched"], false);
        }
        let late_id = "late-check-answer";
        let run_count = ledger.list_runs(10)?.len();
        ledger.commit_channel_ingress(
            &lease,
            Some(&answer_batch.cursor),
            "fixture-late-answer-cursor",
            &[ChannelIngressItem::EventWithReplyContext(
                event(late_id, format!("/answer {pending} {answer}")),
                reply_context_handle,
            )],
            at,
        )?;
        let late = ledger
            .channel_inbox_record(&instance.instance_id, late_id)?
            .ok_or("late fixture answer inbox missing")?;
        assert_eq!(
            weixin_work::process_mission_answer(&responses, &providers, &lease, &late, at)?,
            Some(ChannelInboxOutcome::Ignored)
        );
        let late_feedback = feedback_for(&late)?;
        assert!(late_feedback.intent.text.starts_with("这条答复未受理。"));
        assert!(!late_feedback.intent.text.contains(&pending));
        assert_eq!(
            ledger
                .channel_admission(&late.request_id)?
                .ok_or("no feedback route for late answer")?
                .action,
            crate::channels::contracts::ChannelAction::Query,
        );
        assert_eq!(ledger.list_runs(10)?.len(), run_count);
        let events = ledger.list_events(&original)?;
        assert!(!serde_json::to_string(&events)?.contains("private-fixture-name"));
        assert_eq!(
            events
                .into_iter()
                .filter(|e| e.event_type == RuntimeEventType::QuestionResolved)
                .count(),
            1
        );
        Ok(())
    }

    fn activate_weixin(
        ledger: &LocalRunLedger,
        owner: &LocalChannelIdentity,
        secrets: &ChannelSecretStore,
    ) -> Outcome<(ChannelInstance, EndpointBinding)> {
        use crate::channels::providers::weixin::{UpdateBatch, WeixinItem, WeixinMessage};
        use crate::channels::weixin_self_proof::WeixinSelfProof;

        const SENDER: &str = "answer-owner@fixture";
        let mut candidate = ChannelInstance {
            instance_id: "answer-weixin".into(),
            installation_id: owner.installation_id.clone(),
            provider_id: "weixin".into(),
            external_account_id: "answer-bot@fixture".into(),
            realm: ChannelRealm::Personal,
            generation: 1,
            enabled: false,
            credential_handle: None,
        };
        candidate.credential_handle = Some(
            secrets
                .put(
                    &candidate,
                    &SecretPurpose::AccountToken,
                    None,
                    "fixture-answer-token",
                )?
                .handle,
        );
        let staged = ledger.stage_weixin_provisioning(
            &candidate,
            &owner.local_principal_id,
            SENDER,
            secrets,
        )?;
        let mut proof = WeixinSelfProof::begin(&candidate, SENDER)?;
        let challenge = proof
            .display_text()
            .ok_or("no fixture challenge")?
            .to_owned();
        let verified = proof
            .verify_authenticated_batch(&UpdateBatch {
                next_cursor: None,
                long_poll_timeout_ms: 35_000,
                messages: vec![WeixinMessage {
                    message_id: "answer-self-proof".into(),
                    sequence: None,
                    from_user_id: SENDER.into(),
                    to_user_id: Some(candidate.external_account_id.clone()),
                    session_id: None,
                    create_time_ms: None,
                    message_type: 1,
                    items: vec![WeixinItem {
                        item_type: 1,
                        text: Some(challenge),
                    }],
                    context_token: None,
                }],
            })
            .ok_or("fixture sender proof failed")?;
        let verified = ledger.verify_weixin_provisioning(
            &candidate.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            staged.revision,
            &verified,
        )?;
        let activation = ledger.activate_weixin_provisioning(
            &candidate.instance_id,
            &owner.installation_id,
            &owner.local_principal_id,
            verified.revision,
            SESSION,
            now(),
            secrets,
        )?;
        let route = ledger
            .weixin_active_route(
                &candidate.instance_id,
                &owner.installation_id,
                &owner.local_principal_id,
                activation.generation,
                secrets,
            )?
            .ok_or("verified account did not become active")?;
        let instance = ledger
            .channel_instance(&candidate.instance_id)?
            .ok_or("verified account missing")?;
        assert_eq!(instance.generation, route.activation.generation);
        assert_eq!(route.endpoint.external_sender_id, SENDER);
        assert_eq!(route.endpoint.external_conversation_id, SENDER);
        Ok((instance, route.endpoint))
    }
}
