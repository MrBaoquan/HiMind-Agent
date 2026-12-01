//! Purpose-bound scheduled Mission contracts and their approval lifecycle.

use super::Schedule;
use crate::approval::manager::ApprovalManager;
use crate::approval::types::{ApprovalFactStatus, ApprovalSubject};
use crate::mission::schedule_authorization::{
    sha256, AuthorizationRef, CandidatePolicy, NativeExecutionPolicy, NATIVE_POLICY,
};
use crate::mission::{MissionBudget, MissionStore, MissionView};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

pub(crate) mod continuation;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug)]
struct CandidateSkipped(String);

impl std::fmt::Display for CandidateSkipped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for CandidateSkipped {}

pub(crate) fn is_skipped(error: &(dyn Error + 'static)) -> bool {
    error.is::<CandidateSkipped>()
}

fn skipped(reason: String) -> Box<dyn Error> {
    Box::new(CandidateSkipped(reason))
}

pub(super) fn terminal_phase(phase: &str) -> bool {
    matches!(
        phase,
        "candidate_ready" | "read_only_ready" | "needs_attention" | "canceled" | "skipped"
    )
}

/// A candidate never claims the original workspace for writing. It must still
/// avoid freezing a source that an ordinary Mission is actively using.
pub(crate) fn ensure_source_idle(source_root: &str) -> Result<()> {
    if let Some((mission_id, task_id, run_id)) =
        MissionStore::open_default()?.workspace_claim(source_root)?
    {
        return Err(skipped(format!(
            "源工作区正在执行协作任务 {mission_id}（任务 {task_id}，运行 {run_id}），本次触发已跳过；下次按计划重试"
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    /// New grants require an explicit native contract version.
    #[serde(default)]
    pub contract_version: String,
    pub schedule_id: String,
    pub template_mission_id: String,
    pub read_paths: Vec<String>,
    pub write_paths: Vec<String>,
    pub max_tasks: u32,
    pub budget: MissionBudget,
    pub expires_at: u64,
    pub max_occurrences: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AuthorizationRecord {
    pub reference: AuthorizationRef,
    pub status: String,
    pub approval_id: String,
    pub policy: CandidatePolicy,
    pub used_occurrences: u32,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub occurrence_id: String,
    pub schedule_id: String,
    pub authorization: AuthorizationRef,
    pub candidate_root: String,
    pub source_manifest_sha256: String,
    pub mission_id: String,
    pub plan_sha256: String,
    pub phase: String,
    pub error: String,
    #[serde(default)]
    pub planning_started_at: Option<u64>,
    #[serde(default)]
    pub deadline_at: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub continuation_id: String,
}

/// One persisted wall-clock deadline includes freezing, planning, format retry,
/// execution and review. Recovery never resets or silently extends it.
pub(crate) fn remaining_seconds(binding: &Binding, now: u64) -> Result<u64> {
    let deadline = binding
        .deadline_at
        .ok_or("代码候选缺少持久总时限，已停止自动执行")?;
    let remaining = deadline.saturating_sub(now);
    if remaining == 0 {
        return Err("代码候选已达到合同总时限，规划与执行均已停止".into());
    }
    Ok(remaining)
}

pub(crate) fn store_path() -> PathBuf {
    crate::store::paths::agent_home().join("schedule-authorizations.sqlite3")
}

fn open() -> Result<Connection> {
    let path = store_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(3))?;
    connection.execute_batch(
        "PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS schedule_authorizations(
            id TEXT PRIMARY KEY, schedule_id TEXT NOT NULL, revision INTEGER NOT NULL,
            policy_sha256 TEXT NOT NULL, policy_json TEXT NOT NULL, status TEXT NOT NULL,
            approval_id TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL,
            UNIQUE(schedule_id,revision));
        CREATE TABLE IF NOT EXISTS schedule_candidate_bindings(
            occurrence_id TEXT PRIMARY KEY, schedule_id TEXT NOT NULL,
            authorization_id TEXT NOT NULL REFERENCES schedule_authorizations(id),
            binding_json TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS schedule_candidate_continuations(
            id TEXT PRIMARY KEY, occurrence_id TEXT NOT NULL, contract_json TEXT NOT NULL,
            approval_id TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'pending');",
    )?;
    Ok(connection)
}

pub(crate) fn schedule_sha256(schedule: &Schedule) -> Result<String> {
    let mut input = schedule.input.clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("approval_policy");
        object.remove("authorization");
    }
    sha256(
        &json!({"schema":"scheduled_mission_request.v1","id":schedule.id,"kind":schedule.kind,
        "target_id":schedule.target_id,"source_root":schedule.mission_workspace_root,
        "cron":schedule.cron,"input":input,"execution":schedule.execution}),
    )
}

fn record(connection: &Connection, id: &str) -> Result<Option<AuthorizationRecord>> {
    let raw: Option<(String,u64,String,String,String,u64)> = connection.query_row(
        "SELECT id,revision,policy_sha256,policy_json,status,created_at FROM schedule_authorizations WHERE id=?1",
        [id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).optional()?;
    let Some((id, revision, policy_sha256, policy_json, status, created_at)) = raw else {
        return Ok(None);
    };
    let policy: CandidatePolicy = serde_json::from_str(&policy_json)?;
    if sha256(&policy)? != policy_sha256 {
        return Err("预授权合同内容与哈希不一致，自动执行已停止".into());
    }
    let approval_id = connection.query_row(
        "SELECT approval_id FROM schedule_authorizations WHERE id=?1",
        [&id],
        |row| row.get(0),
    )?;
    let used_occurrences = connection.query_row(
        "SELECT COUNT(*) FROM schedule_candidate_bindings WHERE authorization_id=?1 AND COALESCE(json_extract(binding_json,'$.phase'),'') != 'skipped'",
        [&id],
        |row| row.get(0),
    )?;
    Ok(Some(AuthorizationRecord {
        reference: AuthorizationRef {
            id,
            revision,
            policy_sha256,
        },
        status,
        approval_id,
        policy,
        used_occurrences,
        created_at,
    }))
}

fn subject(record: &AuthorizationRecord) -> Result<ApprovalSubject> {
    record
        .policy
        .subject(&record.reference.id, record.reference.revision)
}

fn verify_approval(record: &AuthorizationRecord) -> Result<()> {
    let manager = ApprovalManager::global();
    let subject = subject(record)?;
    if record.policy.is_native() && record.policy.is_read_only() {
        manager.verify_read_only_schedule_approval(&record.approval_id, &subject)?;
    } else {
        manager.verify_subject_approval(&record.approval_id, &subject)?;
    }
    Ok(())
}

fn schedule(id: &str) -> Result<Schedule> {
    super::load()?
        .into_iter()
        .find(|item| item.id == id && item.kind == "mission")
        .ok_or_else(|| "找不到该协作任务计划".into())
}

fn verify_schedule(record: &AuthorizationRecord) -> Result<Schedule> {
    let current = schedule(&record.policy.schedule_id)?;
    if schedule_sha256(&current)? != record.policy.schedule_sha256 {
        return Err("计划需求、时间或工作区已改变，请重新批准预授权合同".into());
    }
    let resolved =
        super::scheduled_mission::validate_binding_only(&current.target_id, &current.input)?;
    if !crate::workspace_registry::paths_equal(&resolved, &record.policy.source_root) {
        return Err("已登记工作区的真实路径已变化，请重新批准预授权合同".into());
    }
    Ok(current)
}

/// The host builds the policy from a confirmed occurrence; callers cannot
/// supply or replace expert, model, workflow, source-root or approval facts.
pub(crate) fn request(input: &Value, now: u64) -> Result<Value> {
    let request: Request = serde_json::from_value(input.clone())?;
    if request.contract_version != NATIVE_POLICY {
        return Err("新预授权必须明确使用 scheduled_candidate_policy.v2 原生合同".into());
    }
    request_contract(request, NATIVE_POLICY, now)
}

fn request_contract(request: Request, version: &str, now: u64) -> Result<Value> {
    let current = schedule(&request.schedule_id)?;
    if !super::scheduled_mission::contains_mission(&current.id, &request.template_mission_id)? {
        return Err("预授权模板必须来自该计划的真实触发历史".into());
    }
    let store = MissionStore::open_default()?;
    let template = store.get(&request.template_mission_id)?;
    let handoff = template
        .handoff
        .as_ref()
        .filter(|handoff| handoff.source_client == "scheduler")
        .ok_or("预授权模板必须是人工确认的定时任务")?;
    let target = super::scheduled_mission::human_confirm_draft_target(
        &handoff.source_reference,
        &template.mission_id,
    )?;
    let workspace_matches = if store.prepared_workspace(&template.mission_id)?.is_some() {
        store
            .require_confirmed_draft_workspace(&template)?
            .is_some_and(|proof| proof.target == target)
    } else {
        // Existing confirmed templates may predate independent preparation.
        // They supply the team and method only, never an executable worktree.
        template.workspace == target.workspace
    };
    if template.confirmation.is_none()
        || !workspace_matches
        || target.schedule_id != current.id
        || target.workspace_id != current.target_id
        || current.input["project_id"].as_str() != Some(target.project_id.as_str())
        || !crate::workspace_registry::paths_equal(
            &target.workspace.root,
            &current.mission_workspace_root,
        )
    {
        return Err("请先在该计划的人工任务中确认团队和计划；模板必须绑定相同源工作区".into());
    }
    let native = if version == NATIVE_POLICY {
        if template.workspace.execution_mode != "native_tools"
            || target.workspace.execution_mode != "native_tools"
            || template.workspace.permission_mode != target.workspace.permission_mode
            || current.input["permission_mode"] != template.workspace.permission_mode
        {
            return Err("v2 原生合同必须来自已确认、权限一致的 native_tools 定时模板".into());
        }
        let proposal = store
            .proposed_plan(&template.mission_id)?
            .ok_or("原生预授权模板缺少已确认的完整计划")?;
        let selected = template
            .confirmation
            .as_ref()
            .unwrap()
            .selected_task_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        if selected != proposal.tasks.iter().map(|task| &task.id).collect() {
            return Err("原生预授权模板必须确认完整任务集合，不能隐藏未确认任务".into());
        }
        let mut checks = proposal
            .tasks
            .iter()
            .flat_map(|task| task.required_checks.iter())
            .map(|command| command.trim().to_string())
            .collect::<Vec<_>>();
        checks.sort();
        checks.dedup();
        Some(NativeExecutionPolicy::for_new_schedule(
            &template
                .assignment
                .as_ref()
                .ok_or("模板缺少固定团队")?
                .roles,
            &template.workspace.permission_mode,
            checks,
        )?)
    } else {
        if !template.workspace.execution_mode.is_empty()
            || !target.workspace.execution_mode.is_empty()
        {
            return Err(
                "原生模板需要显式请求 scheduled_candidate_policy.v2；旧 v1 不授予原生执行权限"
                    .into(),
            );
        }
        None
    };
    let read_only = template.workspace.permission_mode == "read_only";
    let policy = CandidatePolicy {
        schema_version: version.into(),
        schedule_id: current.id.clone(),
        schedule_sha256: schedule_sha256(&current)?,
        project_id: current.input["project_id"]
            .as_str()
            .unwrap_or_default()
            .into(),
        workspace_id: current.target_id.clone(),
        source_root: current.mission_workspace_root.clone(),
        title: current.input["title"].as_str().unwrap_or_default().into(),
        objective: current.input["objective"]
            .as_str()
            .unwrap_or_default()
            .into(),
        acceptance_criteria: serde_json::from_value(current.input["acceptance_criteria"].clone())
            .unwrap_or_default(),
        workflow: template.workflow.ok_or("模板缺少固定协作方法")?,
        roles: template.assignment.ok_or("模板缺少固定团队")?.roles,
        read_paths: request.read_paths,
        write_paths: request.write_paths,
        max_tasks: request.max_tasks,
        budget: request.budget,
        expires_at: request.expires_at,
        max_occurrences: request.max_occurrences,
        delivery: if read_only {
            "read_only_result"
        } else {
            "candidate_review"
        }
        .into(),
        checks: vec![
            if native.is_some() {
                "host.required-checks.v1".into()
            } else {
                "host.diff-check.v1".into()
            },
            "read-only-review.v1".into(),
        ],
        overlap: "skip".into(),
        native,
    };
    policy.validate(now)?;
    let hash = sha256(&policy)?;
    let mut connection = open()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let latest: Option<String> = tx.query_row("SELECT id FROM schedule_authorizations WHERE schedule_id=?1 ORDER BY revision DESC LIMIT 1",[&current.id],|row|row.get(0)).optional()?;
    let latest = latest.map(|id| record(&tx, &id)).transpose()?.flatten();
    let reuse = latest.as_ref().filter(|item| {
        item.reference.policy_sha256 == hash
            && matches!(item.status.as_str(), "awaiting_approval" | "active")
    });
    let (id, revision) = if let Some(existing) = reuse {
        (existing.reference.id.clone(), existing.reference.revision)
    } else {
        let revision = latest
            .as_ref()
            .map_or(1, |item| item.reference.revision + 1);
        let id = format!("schedule-auth-{}-{}", now, rand::random::<u64>());
        tx.execute("INSERT INTO schedule_authorizations(id,schedule_id,revision,policy_sha256,policy_json,status,created_at) VALUES(?1,?2,?3,?4,?5,'awaiting_approval',?6)",params![id,current.id,revision,hash,serde_json::to_string(&policy)?,now])?;
        (id, revision)
    };
    tx.commit()?;
    let approval_detail = if read_only {
        let route = current.input["result_notification_route"]["instance_id"]
            .as_str()
            .unwrap_or("无");
        format!("按 {} 在已指定的工作区执行原生只读任务，独立只读复核后发布结果。宿主检查独立副本的完整性。个人微信连接为 {}，连接代次为 {}。读取范围是执行约定，系统读取能力由执行器决定。\n",
            current.cron, route, current.input["result_notification_route"]["generation"])
    } else if let Some(native) = policy.native.as_ref().filter(|_| policy.is_native()) {
        format!("执行器 {} 使用原生开发工具在独立候选目录完成目标、实际运行已冻结的功能检查，并由宿主组织只读规划和独立只读复核。完全访问下候选目录只是开发与归属位置，不是文件系统沙箱；不会自动应用源目录。实现的原生审批映射为 {}，规划和复核使用执行器只读策略；网络沿用执行器配置且不保证隔离，不承诺全部插件或额外能力可用。本版跨执行尝试自动 repair 尚未接入，失败或不确定回执保留证据并停止自动推进；原生轮次内允许测试与修复。", native.provider()?.id(), native.approval_policy)
    } else {
        "仅向独立候选目录生成代码，原工作区不写入，结果需人工应用。只做固定差异检查和独立只读复核；模板中的 npm/cargo 等项目脚本不会自动执行。读取范围是业务策略，不是操作系统读取沙箱。".into()
    };
    let manager = ApprovalManager::global();
    let subject = policy.subject(&id, revision)?;
    let action = if read_only {
        "允许定时只读检查"
    } else {
        "允许定时生成代码候选"
    };
    let title = format!("{action}：{}", policy.title);
    let description = format!(
        "{approval_detail}执行 token 限额为累计停止阈值，单次推理可能超过阈值。总时限包含冻结、规划、执行及复核；规划最多两次，每次四分钟。\n完整不可变合同：\n{}",
        serde_json::to_string_pretty(&policy)?
    );
    let fact = if policy.is_native() && policy.is_read_only() {
        manager.begin_read_only_schedule_approval(subject, title, description)?
    } else {
        manager.begin_subject_approval(subject, title, description)?
    };
    connection.execute(
        "UPDATE schedule_authorizations SET approval_id=?2 WHERE id=?1",
        params![id, fact.id],
    )?;
    get(&id, now)
}

/// Inspect the exact historical contract for handoff reconciliation. This
/// lookup never creates or migrates a store, verifies a grant, or changes state.
pub(super) fn record_snapshot(reference: &AuthorizationRef) -> Result<Option<AuthorizationRecord>> {
    let path = store_path();
    if !path.is_file() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(Duration::from_secs(3))?;
    let item = record(&connection, &reference.id)?;
    if item
        .as_ref()
        .is_some_and(|item| item.reference != *reference)
    {
        return Err("历史预授权合同引用与存储内容不一致".into());
    }
    Ok(item)
}

/// Polling materializes a grant only after verifying the exact approved contract.
pub(crate) fn get(id: &str, now: u64) -> Result<Value> {
    let connection = open()?;
    let mut item = record(&connection, id)?.ok_or("找不到预授权合同")?;
    if item.status == "awaiting_approval" && !item.approval_id.is_empty() {
        if let Some(fact) = ApprovalManager::global().subject_approval_fact(&item.approval_id)? {
            if fact.status == ApprovalFactStatus::Approved {
                verify_approval(&item)?;
                verify_schedule(&item)?;
                item.policy.validate(now)?;
                connection.execute("UPDATE schedule_authorizations SET status='active' WHERE id=?1 AND status='awaiting_approval'",[id])?;
                item.status = "active".into();
            } else if matches!(
                fact.status,
                ApprovalFactStatus::Rejected
                    | ApprovalFactStatus::Interrupted
                    | ApprovalFactStatus::Expired
            ) {
                connection.execute("UPDATE schedule_authorizations SET status='approval_rejected' WHERE id=?1 AND status='awaiting_approval'",[id])?;
                item.status = "approval_rejected".into();
            }
        }
    }
    if item.status == "active" && item.policy.expires_at <= now {
        item.status = "expired".into();
    }
    Ok(serde_json::to_value(item)?)
}

pub(crate) fn latest(schedule_id: &str, now: u64) -> Result<Value> {
    let connection = open()?;
    let id:Option<String>=connection.query_row("SELECT id FROM schedule_authorizations WHERE schedule_id=?1 ORDER BY revision DESC LIMIT 1",[schedule_id],|row|row.get(0)).optional()?;
    match id {
        Some(id) => get(&id, now),
        None => Ok(Value::Null),
    }
}

pub(crate) fn active(reference: &AuthorizationRef, now: u64) -> Result<AuthorizationRecord> {
    let connection = open()?;
    let item = record(&connection, &reference.id)?.ok_or("找不到预授权合同")?;
    if item.reference != *reference || item.status != "active" || item.policy.expires_at <= now {
        return Err("预授权未生效、已撤销或已到期，自动执行已停止".into());
    }
    verify_approval(&item)?;
    let current = verify_schedule(&item)?;
    if !current.enabled {
        return Err("计划已暂停，自动执行已停止".into());
    }
    if current.input["approval_policy"] != "preauthorized"
        || serde_json::from_value::<AuthorizationRef>(current.input["authorization"].clone())
            .ok()
            .as_ref()
            != Some(reference)
    {
        return Err("计划已改为人工确认或更换预授权合同，自动执行已停止".into());
    }
    item.policy.validate(now)?;
    Ok(item)
}

/// Prospective schedule validation runs before enable persists preauthorized
/// mode. Verify the exact approved v2 contract without calling active(), whose
/// current-schedule check intentionally requires that final persisted mode.
pub(crate) fn validate_native_reference(
    reference: &AuthorizationRef,
    execution_mode: &str,
    permission_mode: &str,
    now: u64,
) -> Result<()> {
    let connection =
        Connection::open_with_flags(store_path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(Duration::from_secs(3))?;
    let item = record(&connection, &reference.id)?.ok_or("找不到已批准的原生预授权合同")?;
    if item.reference != *reference
        || item.status != "active"
        || item.policy.expires_at <= now
        || !item.policy.is_native()
        || item.policy.execution_mode() != execution_mode
        || item.policy.permission_mode() != permission_mode
    {
        return Err("原生执行模式、权限或合同引用与已批准的 v2 合同不一致".into());
    }
    item.policy.validate(now)?;
    verify_approval(&item)?;
    Ok(())
}

pub(crate) fn validate_prospective_schedule(schedule: &Schedule, now: u64) -> Result<()> {
    if schedule.input["approval_policy"] != "preauthorized" {
        return Ok(());
    }
    let reference: AuthorizationRef =
        serde_json::from_value(schedule.input["authorization"].clone())?;
    let item = record(&open()?, &reference.id)?.ok_or("找不到已批准的预授权合同")?;
    if item.reference != reference
        || item.status != "active"
        || item.policy.expires_at <= now
        || item.policy.schedule_id != schedule.id
        || item.policy.schedule_sha256 != schedule_sha256(schedule)?
    {
        return Err("预授权合同与待保存计划不匹配或未生效".into());
    }
    verify_approval(&item)?;
    item.policy.validate(now)
}

pub(crate) fn enable(id: &str, now: u64) -> Result<Value> {
    enable_with_scheduler(id, now, super::set)
}

#[cfg(test)]
fn enable_historical_fixture(id: &str, now: u64) -> Result<Value> {
    enable_with_scheduler(id, now, super::set_historical_fixture)
}

fn enable_with_scheduler(
    id: &str,
    now: u64,
    set_schedule: impl FnOnce(&Value, i64) -> Result<Value>,
) -> Result<Value> {
    let raw = get(id, now)?;
    let item: AuthorizationRecord = serde_json::from_value(raw)?;
    if item.status != "active" {
        return Err("预授权合同尚未获批或已失效".into());
    }
    let mut current = verify_schedule(&item)?;
    current.input["approval_policy"] = json!("preauthorized");
    current.input["authorization"] = serde_json::to_value(&item.reference)?;
    let mut value = super::schedule_json(&current);
    value
        .as_object_mut()
        .unwrap()
        .remove("mission_workspace_root");
    set_schedule(&value, now as i64)?;
    get(id, now)
}

pub(crate) fn revoke(id: &str) -> Result<Value> {
    let connection = open()?;
    if connection.execute(
        "UPDATE schedule_authorizations SET status='revoked' WHERE id=?1",
        [id],
    )? != 1
    {
        return Err("找不到预授权合同".into());
    }
    Ok(json!({"revoked":true,"authorization_id":id}))
}

pub(crate) fn suspend(id: &str) -> Result<()> {
    open()?.execute("UPDATE schedule_authorizations SET status='needs_attention' WHERE id=?1 AND status='active'",[id])?;
    Ok(())
}

/// Read a committed candidate binding without creating or migrating its store.
pub(crate) fn binding_snapshot(occurrence_id: &str) -> Result<Option<Binding>> {
    let path = store_path();
    if !path.is_file() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(Duration::from_secs(3))?;
    let raw: Option<String> = connection
        .query_row(
            "SELECT binding_json FROM schedule_candidate_bindings WHERE occurrence_id=?1",
            [occurrence_id],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) fn binding(occurrence_id: &str) -> Result<Option<Binding>> {
    let raw: Option<String> = open()?
        .query_row(
            "SELECT binding_json FROM schedule_candidate_bindings WHERE occurrence_id=?1",
            [occurrence_id],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) fn save_binding(item: &Binding) -> Result<()> {
    let connection = open()?;
    let changed=connection.execute("UPDATE schedule_candidate_bindings SET binding_json=?2 WHERE occurrence_id=?1 AND authorization_id=?3",params![item.occurrence_id,serde_json::to_string(item)?,item.authorization.id])?;
    if changed != 1 {
        return Err("代码候选触发身份未预留".into());
    }
    Ok(())
}

pub(crate) fn reserve(
    occurrence_id: &str,
    reference: &AuthorizationRef,
    now: u64,
) -> Result<Binding> {
    let item = active(reference, now)?;
    let mut connection = open()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT binding_json FROM schedule_candidate_bindings WHERE occurrence_id=?1",
            [occurrence_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(raw) = existing {
        let binding: Binding = serde_json::from_str(&raw)?;
        if binding.authorization != *reference {
            return Err("触发已绑定另一份预授权合同".into());
        }
        if binding.phase == "skipped" {
            return Err(skipped(binding.error.clone()));
        }
        return Ok(binding);
    }
    let status: String = tx.query_row(
        "SELECT status FROM schedule_authorizations WHERE id=?1",
        [&reference.id],
        |row| row.get(0),
    )?;
    let count: u32 = tx.query_row(
        "SELECT COUNT(*) FROM schedule_candidate_bindings WHERE authorization_id=?1 AND COALESCE(json_extract(binding_json,'$.phase'),'') != 'skipped'",
        [&reference.id],
        |row| row.get(0),
    )?;
    if status != "active" {
        return Err("预授权已撤销，自动执行已停止".into());
    }
    let mut statement = tx.prepare("SELECT binding_json FROM schedule_candidate_bindings")?;
    let raws = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for raw in raws {
        let previous: Binding = serde_json::from_str(&raw)?;
        if terminal_phase(&previous.phase) {
            continue;
        }
        let previous_authorization = record(&tx, &previous.authorization.id)?
            .ok_or("已有代码候选缺少预授权合同，无法确认源工作区是否占用")?;
        if previous.schedule_id == item.policy.schedule_id
            || crate::workspace_registry::paths_equal(
                &previous_authorization.policy.source_root,
                &item.policy.source_root,
            )
        {
            return Err(skipped(format!(
                "同一源工作区的计划 {} 仍在生成代码候选（触发 {}），本次重叠触发已跳过；下次按计划重试",
                previous.schedule_id, previous.occurrence_id
            )));
        }
    }
    drop(statement);
    ensure_source_idle(&item.policy.source_root)?;
    if count >= item.policy.max_occurrences {
        return Err("预授权运行次数已用完".into());
    }
    let binding = Binding {
        occurrence_id: occurrence_id.into(),
        schedule_id: item.policy.schedule_id,
        authorization: reference.clone(),
        candidate_root: String::new(),
        source_manifest_sha256: String::new(),
        mission_id: String::new(),
        plan_sha256: String::new(),
        phase: "reserved".into(),
        error: String::new(),
        planning_started_at: None,
        deadline_at: Some(
            now.checked_add(u64::from(item.policy.budget.max_minutes) * 60)
                .ok_or("代码候选时限溢出")?,
        ),
        continuation_id: String::new(),
    };
    tx.execute("INSERT INTO schedule_candidate_bindings(occurrence_id,schedule_id,authorization_id,binding_json) VALUES(?1,?2,?3,?4)",params![occurrence_id,binding.schedule_id,reference.id,serde_json::to_string(&binding)?])?;
    tx.commit()?;
    Ok(binding)
}

pub(crate) fn for_mission(mission_id: &str) -> Result<Option<Binding>> {
    let connection = open()?;
    let mut statement =
        connection.prepare("SELECT binding_json FROM schedule_candidate_bindings")?;
    for row in statement.query_map([], |row| row.get::<_, String>(0))? {
        let item: Binding = serde_json::from_str(&row?)?;
        if item.mission_id == mission_id {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// Returns None for ordinary Missions; candidate Missions always fail closed
/// when approval, schedule, plan identity or their frozen root no longer match.
pub(crate) fn gate(mission: &MissionView, now: u64) -> Result<Option<Binding>> {
    let marked = mission
        .handoff
        .as_ref()
        .is_some_and(|handoff| handoff.source_client == "scheduler-candidate")
        || mission.confirmation.as_ref().is_some_and(|confirmation| {
            confirmation
                .confirmed_by
                .starts_with("schedule-authorization:")
        });
    let Some(binding) = for_mission(&mission.mission_id)? else {
        return if marked {
            Err("代码候选缺少持久授权绑定，拒绝回退普通执行器".into())
        } else {
            Ok(None)
        };
    };
    let authorization = authority_for_binding(&binding, now)?;
    if !binding.continuation_id.is_empty() {
        continuation::validate_view(&binding, mission, now)?;
    }
    remaining_seconds(&binding, now)?;
    if mission.workspace.root != binding.candidate_root
        || crate::workspace_registry::paths_equal(
            &mission.workspace.root,
            &authorization.policy.source_root,
        )
        || (!binding.plan_sha256.is_empty() && mission.plan_sha256 != binding.plan_sha256)
        || matches!(
            binding.phase.as_str(),
            "needs_attention" | "canceled" | "skipped"
        )
    {
        return Err("代码候选执行身份、计划或授权已改变，自动执行已停止".into());
    }
    if mission.workspace.execution_mode != authorization.policy.execution_mode()
        || mission.workspace.permission_mode != authorization.policy.permission_mode()
        || mission.workspace.adjustment_mode
            != crate::mission::MissionAdjustmentMode::ConfirmChanges
        || mission.workspace.read_scope != authorization.policy.read_paths
        || mission.workspace.write_scope != authorization.policy.write_paths
        || mission.workflow.as_ref() != Some(&authorization.policy.workflow)
        || mission
            .assignment
            .as_ref()
            .is_some_and(|assignment| !authorization.policy.matches_roles(&assignment.roles))
    {
        return Err("代码候选团队、方法或权限范围已变化".into());
    }
    if let Some(proposal) = MissionStore::open_default()?.proposed_plan(&mission.mission_id)? {
        authorization.policy.validate_plan(mission, &proposal)?;
        if binding.continuation_id.is_empty() && mission.budget.as_ref() != Some(&proposal.budget) {
            return Err("代码候选执行预算已变化，需要新的人工授权".into());
        }
        if let Some(confirmation) = &mission.confirmation {
            let expected = proposal
                .tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            let selected = confirmation
                .selected_task_ids
                .iter()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>();
            if selected != expected
                || confirmation.plan_sha256 != binding.plan_sha256
                || confirmation.confirmed_by
                    != format!("schedule-authorization:{}", binding.authorization.id)
                || !confirmation.approved_absolute_read_paths.is_empty()
                || !confirmation.approved_absolute_write_paths.is_empty()
                || confirmation.approved_paths.iter().any(|path| {
                    !crate::mission::schedule_authorization::path_in_scope(
                        path,
                        &authorization.policy.write_paths,
                    )
                })
                || mission.tasks.len() != proposal.tasks.len()
                || mission
                    .tasks
                    .iter()
                    .any(|task| !proposal.tasks.contains(&task.spec))
            {
                return Err("代码候选的完整任务集合或确认授权已变化".into());
            }
        }
    } else if !binding.plan_sha256.is_empty() {
        return Err("代码候选的已确认计划缺失".into());
    }
    Ok(Some(binding))
}

/// A person-approved continuation applies to one existing occurrence only.
/// It never enables the recurring schedule or mutates its original grant.
pub(crate) fn authority_for_binding(binding: &Binding, now: u64) -> Result<AuthorizationRecord> {
    if binding.continuation_id.is_empty() {
        active(&binding.authorization, now)
    } else {
        continuation::authority(binding, now)
    }
}

pub(crate) fn verify_source_unchanged(binding: &Binding) -> Result<()> {
    super::candidate::verify_source_unchanged(binding)
}

pub(crate) fn pending() -> Result<Vec<Binding>> {
    let connection = open()?;
    let mut statement =
        connection.prepare("SELECT binding_json FROM schedule_candidate_bindings")?;
    let mut result = Vec::new();
    for row in statement.query_map([], |row| row.get::<_, String>(0))? {
        let item: Binding = serde_json::from_str(&row?)?;
        if !terminal_phase(&item.phase)
            && record(&connection, &item.authorization.id)?.is_some_and(|authorization| {
                authorization.reference == item.authorization && authorization.policy.is_native()
            })
        {
            result.push(item);
        }
    }
    Ok(result)
}

#[cfg(test)]
#[path = "preauthorization_tests.rs"]
mod tests;
