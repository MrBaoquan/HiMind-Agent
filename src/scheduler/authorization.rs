//! Purpose-bound, person-approved scheduled candidate contracts.
//! None of these APIs resolves or approves an approval request.

use super::Schedule;
use crate::approval::manager::ApprovalManager;
use crate::approval::types::{ApprovalFactStatus, ApprovalSubject};
use crate::mission::schedule_authorization::{sha256, AuthorizationRef, CandidatePolicy};
use crate::mission::{MissionBudget, MissionStore, MissionView};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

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

fn terminal_phase(phase: &str) -> bool {
    matches!(
        phase,
        "candidate_ready" | "needs_attention" | "canceled" | "skipped"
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
            binding_json TEXT NOT NULL);",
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
    let current = schedule(&request.schedule_id)?;
    if !super::scheduled_mission::contains_mission(&current.id, &request.template_mission_id)? {
        return Err("预授权模板必须来自该计划的真实触发历史".into());
    }
    let template = MissionStore::open_default()?.get(&request.template_mission_id)?;
    if template.confirmation.is_none()
        || !crate::workspace_registry::paths_equal(
            &template.workspace.root,
            &current.mission_workspace_root,
        )
    {
        return Err("请先在该计划的人工任务中确认团队和计划；模板必须绑定相同源工作区".into());
    }
    let policy = CandidatePolicy {
        schema_version: "scheduled_candidate_policy.v1".into(),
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
        delivery: "candidate_review".into(),
        checks: vec!["host.diff-check.v1".into(), "read-only-review.v1".into()],
        overlap: "skip".into(),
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
    let fact=ApprovalManager::global().begin_subject_approval(policy.subject(&id,revision)?,
        format!("允许定时生成代码候选：{}",policy.title),
        format!("仅向独立候选目录生成代码，原工作区不写入，结果需人工应用。只做固定差异检查和独立只读复核；模板中的 npm/cargo 等项目脚本不会自动执行。读取范围是业务策略，不是操作系统读取沙箱。执行 token 限额为累计停止阈值，单次推理可能超过阈值。总时限包含冻结、规划、执行及复核；规划最多两次，每次四分钟。\n完整不可变合同：\n{}",serde_json::to_string_pretty(&policy)?))?;
    connection.execute(
        "UPDATE schedule_authorizations SET approval_id=?2 WHERE id=?1",
        params![id, fact.id],
    )?;
    get(&id, now)
}

/// Polling may materialize a grant only after the global manager verifies a
/// real, exact user decision. Pending/rejected facts never authorize work.
pub(crate) fn get(id: &str, now: u64) -> Result<Value> {
    let connection = open()?;
    let mut item = record(&connection, id)?.ok_or("找不到预授权合同")?;
    if item.status == "awaiting_approval" && !item.approval_id.is_empty() {
        if let Some(fact) = ApprovalManager::global()
            .list_recent_facts()
            .into_iter()
            .find(|fact| fact.id == item.approval_id)
        {
            if fact.status == ApprovalFactStatus::Approved {
                ApprovalManager::global()
                    .verify_subject_approval(&item.approval_id, &subject(&item)?)?;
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
    ApprovalManager::global().verify_subject_approval(&item.approval_id, &subject(&item)?)?;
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
    ApprovalManager::global().verify_subject_approval(&item.approval_id, &subject(&item)?)?;
    item.policy.validate(now)
}

pub(crate) fn enable(id: &str, now: u64) -> Result<Value> {
    let raw = get(id, now)?;
    let item: AuthorizationRecord = serde_json::from_value(raw)?;
    if item.status != "active" {
        return Err("请先由用户本人在全局审批中心批准这份合同".into());
    }
    let mut current = verify_schedule(&item)?;
    current.input["approval_policy"] = json!("preauthorized");
    current.input["authorization"] = serde_json::to_value(&item.reference)?;
    let mut value = super::schedule_json(&current);
    value
        .as_object_mut()
        .unwrap()
        .remove("mission_workspace_root");
    super::set(&value, now as i64)?;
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
    let authorization = active(&binding.authorization, now)?;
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
    if mission.workspace.permission_mode != "workspace_write"
        || mission.workspace.adjustment_mode
            != crate::mission::MissionAdjustmentMode::ConfirmChanges
        || mission.workspace.read_scope != authorization.policy.read_paths
        || mission.workspace.write_scope != authorization.policy.write_paths
        || mission.workflow.as_ref() != Some(&authorization.policy.workflow)
        || mission
            .assignment
            .as_ref()
            .is_some_and(|assignment| assignment.roles != authorization.policy.roles)
    {
        return Err("代码候选团队、方法或权限范围已变化".into());
    }
    if let Some(proposal) = MissionStore::open_default()?.proposed_plan(&mission.mission_id)? {
        authorization.policy.validate_plan(mission, &proposal)?;
        if mission.budget.as_ref() != Some(&proposal.budget) {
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
        if !terminal_phase(&item.phase) {
            result.push(item);
        }
    }
    Ok(result)
}

#[cfg(test)]
#[path = "preauthorization_tests.rs"]
mod tests;
