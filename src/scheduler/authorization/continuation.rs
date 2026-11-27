//! Explicit approval of one existing native candidate after budget/plan changes.
//! Original grants, occurrences, completed attempts and recurring plans stay intact.

use super::*;
use crate::mission::{MissionStatus, TaskStatus};
use fs4::fs_std::FileExt;

const SUBJECT: &str = "scheduled_candidate_continuation.v1";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub mission_id: String,
    pub request_id: String,
    pub expected_plan_sha256: String,
    pub expires_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Contract {
    schema_version: String,
    request_id: String,
    previous_binding: Binding,
    mission_snapshot: Value,
    policy: CandidatePolicy,
    expires_at: u64,
}

fn snapshot(mission: &MissionView) -> Value {
    json!({"mission_id":mission.mission_id,"workspace":mission.workspace,
        "workflow":mission.workflow,"roles":mission.assignment.as_ref().map(|a| &a.roles),
        "plan_revision":mission.plan_revision,"plan_sha256":mission.plan_sha256,
        "confirmation":mission.confirmation,"budget":mission.budget,
        "tasks":mission.tasks.iter().map(|t| &t.spec).collect::<Vec<_>>(),
        "acceptance_criteria":mission.acceptance_criteria,"required_acceptance":mission.required_acceptance})
}

fn load(connection: &Connection, id: &str) -> Result<(Contract, String, String)> {
    let (raw, approval, status): (String, String, String) = connection.query_row(
        "SELECT contract_json,approval_id,status FROM schedule_candidate_continuations WHERE id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok((serde_json::from_str(&raw)?, approval, status))
}

fn subject(id: &str, contract: &Contract) -> Result<ApprovalSubject> {
    Ok(ApprovalSubject {
        kind: "schedule.mission.continuation".into(),
        id: id.into(),
        revision: 1,
        sha256: sha256(contract)?,
    })
}

fn require_drained(store: &MissionStore, mission: &MissionView) -> Result<()> {
    if mission.status != MissionStatus::Waiting
        || mission.tasks.iter().any(|t| {
            t.attempt_resolution.is_some()
                || matches!(
                    t.status,
                    TaskStatus::Running | TaskStatus::AwaitingVerification
                )
        })
        || store.workspace_claim(&mission.workspace.root)?.is_some()
    {
        return Err("请先暂停候选并等待执行、核验和工作区占用收尾".into());
    }
    let ids = mission
        .tasks
        .iter()
        .flat_map(|t| [&t.attempt_run_id, &t.verification_run_id])
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    // A paused candidate may not have dispatched any work yet. A read must
    // neither require an absent ledger nor initialize one as execution evidence.
    if ids.is_empty() {
        return Ok(());
    }
    let ledger = crate::store::local_runs::LocalRunLedger::open_default()?;
    let ledger_snapshot =
        Connection::open_with_flags(ledger.path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for id in ids {
        let run = ledger
            .get_run(id)?
            .ok_or("候选原运行记录缺失，先对账再续跑")?;
        let leased: bool = ledger_snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_run_leases WHERE run_id=?1)",
            [id],
            |row| row.get(0),
        )?;
        if !run.status.is_terminal()
            || leased
            || run
                .error
                .starts_with(crate::agent_core_contracts::LocalRun::DELIVERY_UNCERTAIN)
        {
            return Err("候选仍有在途或未知运行，先对账再续跑".into());
        }
        if run.status == crate::agent_core_contracts::LocalRunStatus::Canceled {
            for step in run.steps.iter().filter(|step| step.attempt != 0) {
                if ledger
                    .observe_mission_proposal_by_attempt(id, &step.step_id, step.attempt)?
                    .is_some()
                {
                    return Err("候选取消后的原生投递仍需对账，未启用续跑".into());
                }
            }
        }
    }
    Ok(())
}

fn occurrence_lock(occurrence_id: &str) -> Result<std::fs::File> {
    let root = crate::store::paths::agent_home().join("schedule-candidate-locks");
    std::fs::create_dir_all(&root)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(format!("{}.lock", sha256(&occurrence_id)?)))?;
    if !lock.try_lock_exclusive()? {
        return Err("当前定时候选尚未收尾，请先等待".into());
    }
    Ok(lock)
}

fn dispatch_lock(mission_id: &str) -> Result<std::fs::File> {
    crate::mission::require_id("mission_id", mission_id)?;
    let root = crate::store::paths::agent_home().join("mission-dispatch-locks");
    std::fs::create_dir_all(&root)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(format!("{mission_id}.lock")))?;
    if !lock.try_lock_exclusive()? {
        return Err("当前派发尚未收尾，请先等待".into());
    }
    Ok(lock)
}

fn validate_snapshot(contract: &Contract, mission: &MissionView, now: u64) -> Result<()> {
    contract.policy.validate_continuation(now)?;
    if contract.schema_version != SUBJECT
        || contract.expires_at <= now
        || contract.policy.expires_at != contract.expires_at
        || snapshot(mission) != contract.mission_snapshot
    {
        return Err("候选续跑授权已过期或计划、预算、执行绑定已变化，请重新审阅".into());
    }
    if mission.workspace.root != contract.previous_binding.candidate_root {
        return Err("候选续跑工作区身份已变化".into());
    }
    if mission
        .confirmation
        .as_ref()
        .is_none_or(|c| c.plan_sha256 != mission.plan_sha256)
    {
        return Err("候选当前计划尚未确认".into());
    }
    let mut proposal = MissionStore::open_default()?
        .proposed_plan(&mission.mission_id)?
        .ok_or("候选计划缺失")?;
    proposal.budget = mission.budget.clone().ok_or("候选预算缺失")?;
    proposal.tasks = mission.tasks.iter().map(|t| t.spec.clone()).collect();
    contract.policy.validate_plan(mission, &proposal)
}

pub(crate) fn request(input: &Value, now: u64) -> Result<Value> {
    let request: Request = serde_json::from_value(input.clone())?;
    crate::mission::require_id("mission_id", &request.mission_id)?;
    crate::mission::require_text("request_id", &request.request_id, 200)?;
    crate::mission::require_sha256(&request.expected_plan_sha256)?;
    let id = format!(
        "candidate-continuation-{}",
        &sha256(&json!([request.mission_id, request.request_id]))?[..32]
    );
    let connection = open()?;
    let prior = connection
        .query_row(
            "SELECT contract_json FROM schedule_candidate_continuations WHERE id=?1",
            [&id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(raw) = prior {
        let contract: Contract = serde_json::from_str(&raw)?;
        if contract.mission_snapshot["plan_sha256"] != request.expected_plan_sha256
            || contract.expires_at != request.expires_at
        {
            return Err("候选续跑request_id已用于不同参数".into());
        }
        return get(&id, now);
    }
    // Reconciliation returns the original receipt even after its admission
    // window closes. Only a new request needs a future approval window.
    if request.expires_at <= now.saturating_add(30)
        || request.expires_at > now.saturating_add(240 * 60)
    {
        return Err("候选续跑授权有效期须在未来30秒至240分钟之间".into());
    }
    let binding = for_mission(&request.mission_id)?.ok_or("仅支持已有定时代码候选")?;
    let _occurrence = occurrence_lock(&binding.occurrence_id)?;
    let _dispatch = dispatch_lock(&request.mission_id)?;
    if serde_json::to_value(for_mission(&request.mission_id)?)?
        != serde_json::to_value(Some(&binding))?
    {
        return Err("候选绑定已变化，请刷新后重新审阅".into());
    }
    let original = record(&connection, &binding.authorization.id)?.ok_or("原授权缺失")?;
    if original.reference != binding.authorization
        || !original.policy.is_native()
        || original.status == "revoked"
    {
        return Err("原生候选授权不匹配或已撤销".into());
    }
    ApprovalManager::global()
        .verify_subject_approval(&original.approval_id, &super::subject(&original)?)?;
    let store = MissionStore::open_default()?;
    let mission = store.get(&request.mission_id)?;
    require_drained(&store, &mission)?;
    if mission.plan_sha256 != request.expected_plan_sha256 {
        return Err("候选计划已变化，请刷新".into());
    }
    verify_source_unchanged(&binding)?;
    let mut policy = original.policy;
    policy.budget = mission.budget.clone().ok_or("候选预算缺失")?;
    policy.expires_at = request.expires_at;
    let contract = Contract {
        schema_version: SUBJECT.into(),
        request_id: request.request_id,
        previous_binding: binding.clone(),
        mission_snapshot: snapshot(&mission),
        policy,
        expires_at: request.expires_at,
    };
    validate_snapshot(&contract, &mission, now)?;
    // Persist the intent before asking ApprovalManager. Replays use this same
    // immutable subject even if the response was lost between the two stores.
    connection.execute("INSERT INTO schedule_candidate_continuations(id,occurrence_id,contract_json) VALUES(?1,?2,?3)",
        params![id,binding.occurrence_id,serde_json::to_string(&contract)?])?;
    get(&id, now)
}

pub(crate) fn get(id: &str, now: u64) -> Result<Value> {
    let connection = open()?;
    let (contract, mut approval_id, status) = load(&connection, id)?;
    if approval_id.is_empty() {
        let fact = ApprovalManager::global().begin_subject_approval(subject(id, &contract)?,
            "允许当前隔离候选按新计划继续".into(),
            format!("只允许同一occurrence/Mission在既有候选中继续，不启用未来定时计划，不重做已完成工作，不应用源目录。权限、执行器和范围保持原合同；预算和当前计划以本次合同为准。未知回执先对账。\n完整不可变合同：\n{}",serde_json::to_string_pretty(&contract)?))?;
        approval_id = fact.id;
        connection.execute("UPDATE schedule_candidate_continuations SET approval_id=?2 WHERE id=?1 AND approval_id=''", params![id,approval_id])?;
    }
    let approved = ApprovalManager::global()
        .verify_subject_approval(&approval_id, &subject(id, &contract)?)
        .is_ok();
    let rejected = ApprovalManager::global()
        .list_recent_facts()
        .iter()
        .any(|fact| {
            fact.id == approval_id
                && matches!(
                    fact.status,
                    ApprovalFactStatus::Rejected
                        | ApprovalFactStatus::Interrupted
                        | ApprovalFactStatus::Expired
                )
        });
    let revoked =
        record(&connection, &contract.previous_binding.authorization.id)?.is_none_or(|original| {
            original.status == "revoked"
                || original.reference != contract.previous_binding.authorization
        });
    Ok(
        json!({"id":id,"status":if contract.expires_at<=now {"expired"} else if revoked {"revoked"} else if rejected {"approval_rejected"} else if approved && status=="active" {"active"} else if approved {"approved"} else {"awaiting_approval"},
        "approval_id":approval_id,"contract":contract}),
    )
}

pub(crate) fn enable(id: &str, now: u64) -> Result<Value> {
    let connection = open()?;
    let (contract, approval_id, status) = load(&connection, id)?;
    ApprovalManager::global().verify_subject_approval(&approval_id, &subject(id, &contract)?)?;
    let original =
        record(&connection, &contract.previous_binding.authorization.id)?.ok_or("原授权缺失")?;
    if original.status == "revoked" || original.reference != contract.previous_binding.authorization
    {
        return Err("原候选授权已撤销或不匹配，未启用续跑".into());
    }
    let mission_id = contract.previous_binding.mission_id.as_str();
    let _occurrence = occurrence_lock(&contract.previous_binding.occurrence_id)?;
    let _dispatch = dispatch_lock(mission_id)?;
    let store = MissionStore::open_default()?;
    let mission = store.get(mission_id)?;
    validate_snapshot(&contract, &mission, now)?;
    let mut current = for_mission(mission_id)?.ok_or("候选绑定缺失")?;
    if status == "active" && current.continuation_id == id {
        authority(&current, now)?;
        return get(id, now);
    }
    require_drained(&store, &mission)?;
    verify_source_unchanged(&current)?;
    if serde_json::to_value(&current)? != serde_json::to_value(&contract.previous_binding)? {
        return Err("候选绑定已变化，请重新审阅续跑授权".into());
    }
    let previous_json = serde_json::to_string(&current)?;
    current.plan_sha256 = mission.plan_sha256;
    current.deadline_at = Some(contract.expires_at);
    current.continuation_id = id.into();
    current.phase = "admitted".into();
    current.error.clear();
    let tx = connection.unchecked_transaction()?;
    let changed = tx.execute("UPDATE schedule_candidate_bindings SET binding_json=?3 WHERE occurrence_id=?1 AND binding_json=?2",
        params![current.occurrence_id,previous_json,serde_json::to_string(&current)?])?;
    if changed != 1 {
        return Err("候选绑定并发变化，未启用续跑".into());
    }
    tx.execute(
        "UPDATE schedule_candidate_continuations SET status='active' WHERE id=?1",
        [id],
    )?;
    tx.commit()?;
    // The durable binding plus verified subject is the enable receipt. Do not
    // resume here: explicit Mission resume preserves the user's pause intent.
    get(id, now)
}

pub(super) fn authority(binding: &Binding, now: u64) -> Result<AuthorizationRecord> {
    let connection = open()?;
    let (contract, approval_id, status) = load(&connection, &binding.continuation_id)?;
    ApprovalManager::global()
        .verify_subject_approval(&approval_id, &subject(&binding.continuation_id, &contract)?)?;
    let mut original = record(&connection, &binding.authorization.id)?.ok_or("原授权缺失")?;
    if status != "active"
        || original.status == "revoked"
        || original.reference != binding.authorization
        || contract.previous_binding.authorization != binding.authorization
        || contract.previous_binding.occurrence_id != binding.occurrence_id
        || contract.previous_binding.source_manifest_sha256 != binding.source_manifest_sha256
        || contract.previous_binding.candidate_root != binding.candidate_root
        || contract.previous_binding.mission_id != binding.mission_id
        || contract.mission_snapshot["plan_sha256"] != binding.plan_sha256
        || binding.deadline_at != Some(contract.expires_at)
    {
        return Err("候选续跑回执与运行身份不一致，停止执行".into());
    }
    let mission = MissionStore::open_default()?.get(&binding.mission_id)?;
    validate_snapshot(&contract, &mission, now)?;
    original.policy = contract.policy;
    Ok(original)
}

pub(super) fn validate_view(binding: &Binding, mission: &MissionView, now: u64) -> Result<()> {
    let (contract, _, _) = load(&open()?, &binding.continuation_id)?;
    validate_snapshot(&contract, mission, now)
}
