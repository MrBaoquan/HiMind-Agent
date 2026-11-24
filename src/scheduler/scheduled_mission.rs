//! A schedule occurrence retains its original Mission handoff across processes.
use super::{now_epoch, Schedule};
use crate::mission::{entry, MissionAdjustmentMode, MissionStore, MissionWorkspace};
use crate::store::atomic_file::lock;
use crate::workspace_registry::Registry;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod notice;

const HISTORY_LIMIT: u32 = 20;
const GRACE_SECONDS: i64 = 300;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    title: String,
    objective: String,
    #[serde(default)]
    acceptance_criteria: Vec<String>,
    approval_policy: ApprovalPolicy,
    #[serde(default)]
    result_notification: Option<notice::ResultNotification>,
    #[serde(default)]
    authorization: Option<crate::mission::schedule_authorization::AuthorizationRef>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalPolicy {
    HumanConfirm,
    Preauthorized,
}

#[derive(Clone, Serialize, Deserialize)]
struct FrozenTarget {
    workspace_id: String,
    workspace_root: String,
    input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notification_snapshot: Option<String>,
}

impl FrozenTarget {
    fn new(schedule: &Schedule) -> Self {
        Self {
            workspace_id: schedule.target_id.clone(),
            workspace_root: schedule.mission_workspace_root.clone(),
            input: schedule.input.clone(),
            notification_snapshot: notice::snapshot(schedule),
        }
    }

    fn intent(&self, id: &str) -> Result<entry::MissionIntentInput, Box<dyn Error>> {
        let request: Request = serde_json::from_value(self.input.clone())
            .map_err(|_| "协作任务计划需要项目、标题、需求和人工确认策略")?;
        if request.result_notification.is_some()
            && !matches!(request.approval_policy, ApprovalPolicy::HumanConfirm)
        {
            return Err("SCHEDULE_PERSONAL_NOTIFICATION_POLICY_UNSUPPORTED".into());
        }
        let adjustment_mode = match request.approval_policy {
            ApprovalPolicy::HumanConfirm => MissionAdjustmentMode::ConfirmChanges,
            ApprovalPolicy::Preauthorized => {
                if request.authorization.is_none() {
                    return Err("预授权计划缺少已批准的合同引用".into());
                }
                MissionAdjustmentMode::ConfirmChanges
            }
        };
        let intent = entry::MissionIntentInput {
            idempotency_key: id.into(),
            source_client: "scheduler".into(),
            source_reference: id.into(),
            source_message_refs: Vec::new(),
            context_summary: String::new(),
            title: request.title,
            objective: request.objective,
            workspace: MissionWorkspace {
                root: self.workspace_root.clone(),
                permission_mode: "workspace_write".into(),
                adjustment_mode,
                // The reviewed plan grants individual paths at confirmation.
                read_scope: Vec::new(),
                write_scope: Vec::new(),
            },
            acceptance_criteria: request.acceptance_criteria,
        };
        entry::validate(&intent)?;
        Ok(intent)
    }

    fn verify_binding(&self, registry: &Registry) -> Result<(), Box<dyn Error>> {
        let project_id = self
            .input
            .get("project_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let current = resolve_binding(registry, project_id, &self.workspace_id)?;
        if !crate::workspace_registry::paths_equal(&current, &self.workspace_root) {
            return Err("登记的工作区路径已变化，请核对登记并新建计划".into());
        }
        Ok(())
    }
}

fn resolve_binding(
    registry: &Registry,
    project_id: &str,
    workspace_id: &str,
) -> Result<String, Box<dyn Error>> {
    if registry.project(project_id).is_none() {
        return Err("请选择已登记的项目".into());
    }
    let binding = registry
        .workspaces
        .iter()
        .find(|binding| binding.id == workspace_id && binding.project_id == project_id)
        .ok_or("工作区未登记在所选项目下，请重新选择")?;
    let canonical = Path::new(&binding.path)
        .canonicalize()
        .map_err(|_| "已登记的工作区当前无法访问，请检查目录")?;
    if !canonical.is_dir() || canonical.parent().is_none() {
        return Err("请选择已登记的工作区子目录".into());
    }
    #[cfg(windows)]
    return Ok(crate::workspace_registry::normalize_path(
        &canonical.to_string_lossy(),
    )?);
    #[cfg(not(windows))]
    Ok(canonical.to_string_lossy().into_owned())
}

pub(super) fn validate_target(workspace_id: &str, input: &Value) -> Result<String, Box<dyn Error>> {
    let request: Request = serde_json::from_value(input.clone())
        .map_err(|_| "协作任务计划需要项目、标题、需求和人工确认策略")?;
    let target = FrozenTarget {
        workspace_id: workspace_id.into(),
        workspace_root: resolve_binding(&Registry::load()?, &request.project_id, workspace_id)?,
        input: input.clone(),
        notification_snapshot: None,
    };
    target.intent("scheduler-validation")?;
    Ok(target.workspace_root)
}

pub(super) fn validate_binding_only(
    workspace_id: &str,
    input: &Value,
) -> Result<String, Box<dyn Error>> {
    let request: Request = serde_json::from_value(input.clone())?;
    resolve_binding(&Registry::load()?, &request.project_id, workspace_id)
}

#[derive(Clone, Serialize)]
pub(super) struct Occurrence {
    cursor: i64,
    id: String,
    schedule_id: String,
    trigger: String,
    scheduled_at: Option<i64>,
    pub(super) recorded_at: i64,
    covered_until: Option<i64>,
    pub(super) status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) mission_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) error: String,
}

const SELECT: &str = "SELECT cursor, id, schedule_id, trigger, scheduled_at, recorded_at,
    covered_until, status, mission_id, error FROM scheduled_mission";

fn occurrence(row: &Row<'_>) -> rusqlite::Result<Occurrence> {
    Ok(Occurrence {
        cursor: row.get(0)?,
        id: row.get(1)?,
        schedule_id: row.get(2)?,
        trigger: row.get(3)?,
        scheduled_at: row.get(4)?,
        recorded_at: row.get(5)?,
        covered_until: row.get(6)?,
        status: row.get(7)?,
        mission_id: row.get(8)?,
        error: row.get(9)?,
    })
}

struct OccurrenceStore {
    path: PathBuf,
}

impl OccurrenceStore {
    fn default() -> Self {
        Self {
            path: super::store_path().with_file_name("schedule-occurrences.sqlite3"),
        }
    }

    fn open(&self) -> Result<Connection, Box<dyn Error>> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS scheduled_mission (
                 cursor INTEGER PRIMARY KEY AUTOINCREMENT,
                 id TEXT NOT NULL UNIQUE,
                 schedule_id TEXT NOT NULL,
                 trigger TEXT NOT NULL,
                 scheduled_at INTEGER,
                 recorded_at INTEGER NOT NULL,
                 covered_until INTEGER,
                 status TEXT NOT NULL,
                 frozen_target TEXT NOT NULL,
                 mission_id TEXT NOT NULL DEFAULT '',
                 error TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS schedule_occurrence_history
                 ON scheduled_mission(schedule_id, cursor DESC);
             CREATE INDEX IF NOT EXISTS schedule_occurrence_pending
                 ON scheduled_mission(cursor) WHERE status IN ('pending', 'dispatching');",
        )?;
        notice::migrate(&connection)?;
        Ok(connection)
    }

    fn get(connection: &Connection, id: &str) -> Result<Option<Occurrence>, Box<dyn Error>> {
        Ok(connection
            .query_row(&format!("{SELECT} WHERE id = ?1"), [id], occurrence)
            .optional()?)
    }

    fn insert(
        connection: &Connection,
        id: &str,
        schedule: &Schedule,
        scheduled_at: Option<i64>,
        recorded_at: i64,
        missed: bool,
    ) -> Result<Occurrence, Box<dyn Error>> {
        let trigger = if scheduled_at.is_some() {
            "automatic"
        } else {
            "manual"
        };
        let (status, error) = if missed {
            ("missed", "恢复时已超过补跑时限，已跳过这段时间内的触发")
        } else {
            ("pending", "")
        };
        connection.execute(
            "INSERT INTO scheduled_mission
                (id, schedule_id, trigger, scheduled_at, recorded_at, covered_until, status, frozen_target, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO NOTHING",
            params![
                id, schedule.id, trigger, scheduled_at, recorded_at, missed.then_some(recorded_at), status,
                serde_json::to_string(&FrozenTarget::new(schedule))?, error,
            ],
        )?;
        Self::get(connection, id)?.ok_or_else(|| "无法读取已记录的触发".into())
    }

    fn recoverable(connection: &Connection) -> Result<Vec<Occurrence>, Box<dyn Error>> {
        let mut statement = connection.prepare(&format!(
            "{SELECT} WHERE status IN ('pending', 'dispatching') ORDER BY cursor"
        ))?;
        let rows = statement.query_map([], occurrence)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn dispatch_lock_path(&self) -> PathBuf {
        self.path.with_file_name("schedule-mission-dispatch")
    }
}

pub(super) fn enqueue_automatic(
    schedule: &Schedule,
    scheduled_at: i64,
    now: i64,
) -> Result<Occurrence, Box<dyn Error>> {
    let connection = OccurrenceStore::default().open()?;
    OccurrenceStore::insert(
        &connection,
        &format!("schedule:{}:utc:{scheduled_at}", schedule.id),
        schedule,
        Some(scheduled_at),
        now,
        now.saturating_sub(scheduled_at) > GRACE_SECONDS,
    )
}

pub(super) fn enqueue_manual(
    schedules: &[Schedule],
    schedule_id: &str,
    request_id: &str,
    now: i64,
) -> Result<Occurrence, Box<dyn Error>> {
    if request_id.is_empty()
        || request_id.len() > 80
        || !request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("手动触发需要有效的请求 ID".into());
    }
    let connection = OccurrenceStore::default().open()?;
    let id = format!("schedule:manual:{request_id}");
    if let Some(existing) = OccurrenceStore::get(&connection, &id)? {
        if existing.schedule_id != schedule_id {
            return Err("该触发请求已经用于其他计划".into());
        }
        return Ok(existing);
    }
    let schedule = schedules
        .iter()
        .find(|schedule| schedule.id == schedule_id && schedule.kind == "mission")
        .ok_or("找不到该协作任务计划")?;
    OccurrenceStore::insert(&connection, &id, schedule, None, now, false)
}

pub(super) fn pending() -> Result<Vec<Occurrence>, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(Vec::new());
    }
    OccurrenceStore::recoverable(&store.open()?)
}

pub(super) fn cancel_queued(id: &str) -> Result<(), Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if store.path.is_file() {
        store.open()?.execute(
            "UPDATE scheduled_mission SET status = 'canceled', error = '计划已删除'
             WHERE schedule_id = ?1 AND status = 'pending'",
            [id],
        )?;
    }
    Ok(())
}

pub(super) fn latest(id: &str) -> Result<Option<Occurrence>, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(None);
    }
    Ok(store
        .open()?
        .query_row(
            &format!("{SELECT} WHERE schedule_id = ?1 ORDER BY cursor DESC LIMIT 1"),
            [id],
            occurrence,
        )
        .optional()?)
}

/// The dispatch lock is separate from the schedule store lock. An interrupted
/// dispatch is recovered from the frozen handoff and Mission's idempotency key.
pub(super) fn dispatch(queued: Occurrence) -> Result<Value, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    let _lock = lock(&store.dispatch_lock_path())?;
    let connection = store.open()?;
    let id = queued.id;
    let claimed = {
        let _plans = lock(&super::store_path())?;
        let current = OccurrenceStore::get(&connection, &id)?.ok_or("找不到触发记录")?;
        let schedules = if matches!(current.status.as_str(), "pending" | "dispatching") {
            // A damaged store is not evidence that its schedules were deleted.
            // Read before claiming or canceling; retry after the user repairs it.
            super::load()?
        } else {
            Vec::new()
        };
        if current.status == "pending"
            && !schedules.iter().any(|item| item.id == current.schedule_id)
        {
            connection.execute(
                "UPDATE scheduled_mission SET status = 'canceled', error = '计划已删除' WHERE id = ?1",
                [&id],
            )?;
            false
        } else {
            connection.execute(
                "UPDATE scheduled_mission SET status = 'dispatching'
                 WHERE id = ?1 AND status IN ('pending', 'dispatching')",
                [&id],
            )? == 1
        }
    };
    if claimed {
        let raw: String = connection.query_row(
            "SELECT frozen_target FROM scheduled_mission WHERE id = ?1",
            [&id],
            |row| row.get(0),
        )?;
        let create = || -> Result<crate::mission::MissionView, Box<dyn Error>> {
            let target: FrozenTarget = serde_json::from_str(&raw)?;
            if target.input["approval_policy"] == "preauthorized" {
                return create_candidate_mission(&target, &id);
            }
            let request = target.intent(&id)?;
            // If the Mission committed before the process was interrupted,
            // finish linking it even if the registry subsequently changed.
            if let Some(mission) = entry::replay(&request)? {
                return Ok(mission);
            }
            target.verify_binding(&Registry::load()?)?;
            entry::create(&request)
        };
        match create() {
            Ok(mission) => {
                connection.execute(
                    "UPDATE scheduled_mission SET status = 'created', mission_id = ?2, error = ''
                     WHERE id = ?1",
                    params![id, mission.mission_id],
                )?;
            }
            Err(error) if super::is_transient_database_lock(error.as_ref()) => {
                connection.execute(
                    "UPDATE scheduled_mission SET error = '正在等待存储，稍后重试' WHERE id = ?1",
                    [&id],
                )?;
            }
            Err(error) if super::authorization::is_skipped(error.as_ref()) => {
                if let Some(mut binding) = super::authorization::binding(&id)? {
                    binding.phase = "skipped".into();
                    binding.error = error.to_string();
                    super::authorization::save_binding(&binding)?;
                }
                connection.execute(
                    "UPDATE scheduled_mission SET status = 'skipped', error = ?2 WHERE id = ?1",
                    params![id, error.to_string()],
                )?;
            }
            Err(error) => {
                if let Some(mut binding) = super::authorization::binding(&id)? {
                    super::mission_runner::fail(&mut binding, &error.to_string())?;
                }
                connection.execute(
                    "UPDATE scheduled_mission SET status = 'failed', error = ?2 WHERE id = ?1",
                    params![id, error.to_string()],
                )?;
            }
        }
    }
    let receipt = OccurrenceStore::get(&connection, &id)?.ok_or("找不到触发记录")?;
    Ok(json!({"occurrence": project_status(&receipt, &connection), "replayed": !claimed}))
}

fn create_candidate_mission(
    target: &FrozenTarget,
    id: &str,
) -> Result<crate::mission::MissionView, Box<dyn Error>> {
    use crate::mission::{MissionHandoffInput, MissionPlanMode};
    let reference = serde_json::from_value(target.input["authorization"].clone())?;
    let authorization = super::authorization::active(&reference, super::now_epoch().max(0) as u64)?;
    let mut binding =
        super::authorization::reserve(id, &reference, super::now_epoch().max(0) as u64)?;
    super::authorization::remaining_seconds(&binding, super::now_epoch().max(0) as u64)?;
    if !binding.mission_id.is_empty() {
        return MissionStore::open_default()?.get(&binding.mission_id);
    }
    target.verify_binding(&Registry::load()?)?;
    let policy = &authorization.policy;
    if binding.candidate_root.is_empty() {
        super::authorization::ensure_source_idle(&target.workspace_root)?;
        let receipt = super::candidate::prepare(
            Path::new(&target.workspace_root),
            &crate::store::paths::agent_home().join("scheduled-code-candidates"),
            id,
        )?;
        binding.candidate_root = receipt.candidate_root;
        binding.source_manifest_sha256 = receipt.source_manifest_sha256;
        binding.phase = "prepared".into();
        super::authorization::save_binding(&binding)?;
        super::authorization::ensure_source_idle(&target.workspace_root)?;
    }
    super::authorization::active(&reference, super::now_epoch().max(0) as u64)?;
    super::authorization::remaining_seconds(&binding, super::now_epoch().max(0) as u64)?;
    let input=MissionHandoffInput {
        idempotency_key:id.into(),source_client:"scheduler-candidate".into(),source_reference:id.into(),source_message_refs:vec![],
        context_summary:format!("宿主冻结的代码候选合同：{}；源源码清单哈希：{}。只向候选目录交付，不自动应用原目录；项目脚本未执行。",reference.policy_sha256,binding.source_manifest_sha256),
        title:policy.title.clone(),objective:policy.objective.clone(),
        workspace:MissionWorkspace {root:binding.candidate_root.clone(),permission_mode:"workspace_write".into(),adjustment_mode:MissionAdjustmentMode::ConfirmChanges,read_scope:policy.read_paths.clone(),write_scope:policy.write_paths.clone()},
        acceptance_criteria:policy.acceptance_criteria.clone(),workflow:policy.workflow.clone(),plan_mode:MissionPlanMode::Generated,imported_plan:None,
    };
    let mission = MissionStore::open_default()?.create_handoff(&input)?;
    binding.mission_id = mission.mission_id.clone();
    binding.phase = "created".into();
    super::authorization::save_binding(&binding)?;
    Ok(mission)
}

pub(super) fn reconcile_notices(now: i64) -> Result<(), Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(());
    }
    let connection = store.open()?;
    let mut missions = None;
    notice::reconcile(&connection, now, |occurrence, mission_id| {
        if missions.is_none() {
            missions = Some(MissionStore::open_default()?);
        }
        missions
            .as_ref()
            .expect("Mission store opened above")
            .scheduled_completion_event_id(mission_id, occurrence)
    })
}

fn project_status(item: &Occurrence, connection: &Connection) -> Value {
    let mut result = json!(item);
    match super::authorization::binding(&item.id) {
        Ok(Some(binding)) => {
            result["candidate"] = json!({"phase":binding.phase,"candidate_root":binding.candidate_root,
                "source_manifest_sha256":binding.source_manifest_sha256,"error":binding.error});
        }
        Ok(None) => {}
        Err(_) => result["candidate_unavailable"] = json!(true),
    }
    if !item.mission_id.is_empty() {
        match MissionStore::open_default().and_then(|store| store.get(&item.mission_id)) {
            Ok(mission) => result["mission_status"] = json!(mission.status),
            Err(_) => result["mission_unavailable"] = json!(true),
        }
    }
    match notice::read(connection, &item.id, &item.mission_id) {
        Ok(Some(notice)) => result["result_notification"] = json!(notice),
        Ok(None) => {}
        Err(_) => result["result_notification_unavailable"] = json!(true),
    }
    result
}

pub(super) fn history(id: &str, before: Option<i64>) -> Result<Value, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(json!({"occurrences": []}));
    }
    let connection = store.open()?;
    let mut statement = connection.prepare(&format!(
        "{SELECT} WHERE schedule_id = ?1 AND cursor < ?2 ORDER BY cursor DESC LIMIT ?3"
    ))?;
    let rows = statement.query_map(
        params![id, before.unwrap_or(i64::MAX), HISTORY_LIMIT + 1],
        occurrence,
    )?;
    let mut page = rows.collect::<Result<Vec<_>, _>>()?;
    let next_before = if page.len() > HISTORY_LIMIT as usize {
        page.pop();
        page.last().map(|item| item.cursor)
    } else {
        None
    };
    Ok(json!({
        "occurrences": page.iter().map(|record| project_status(record, &connection)).collect::<Vec<_>>(),
        "next_before": next_before,
        "observed_at": now_epoch(),
    }))
}

pub(super) fn contains_mission(
    schedule_id: &str,
    mission_id: &str,
) -> Result<bool, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(false);
    }
    Ok(store.open()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduled_mission WHERE schedule_id=?1 AND mission_id=?2)",
        params![schedule_id, mission_id],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission::MissionStatus;
    use crate::workspace_registry::{RegistryProject, RegistryWorkspace};

    struct Environment {
        root: PathBuf,
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl Environment {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "scheduled-mission-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir_all(root.join("workspace")).unwrap();
            let registry_path = root.join("registry.json");
            let previous = [
                ("HIMIND_AGENT_HOME", Some(root.clone().into_os_string())),
                (
                    "HIMIND_WORKSPACE_REGISTRY_FILE",
                    Some(registry_path.clone().into_os_string()),
                ),
                ("HIMIND_EXPERT_DEVELOPMENT_DIR", None),
            ]
            .into_iter()
            .map(|(key, value)| {
                let previous = std::env::var_os(key);
                if let Some(value) = value {
                    std::env::set_var(key, value);
                } else {
                    std::env::remove_var(key);
                }
                (key, previous)
            })
            .collect();
            let registry = Registry {
                projects: vec![RegistryProject {
                    id: "project".into(),
                    name: "测试项目".into(),
                    ..Default::default()
                }],
                workspaces: vec![RegistryWorkspace {
                    id: "workspace".into(),
                    project_id: "project".into(),
                    path: root.join("workspace").to_string_lossy().into_owned(),
                    ..Default::default()
                }],
                ..Registry::default()
            };
            std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
            for (id, name) in [
                ("software-engineer", "软件工程师"),
                ("quality-engineer", "测试工程师"),
            ] {
                let directory = root.join(format!("experts/com.himind.expert.{id}/versions/1.0.0"));
                std::fs::create_dir_all(&directory).unwrap();
                std::fs::write(directory.join("expert.json"), serde_json::to_vec(&json!({
                    "schema_version":"expert.v1", "id":format!("com.himind.expert.{id}"), "version":"1.0.0",
                    "name":name, "instructions":"根据真实产物完成职责并报告证据"
                })).unwrap()).unwrap();
            }
            Self { root, previous }
        }

        fn schedule(&self) -> Schedule {
            let input = json!({
                "id":"test-plan", "kind":"mission", "target_id":"workspace", "cron":"* * * * *",
                "input":{"project_id":"project","title":"定时修复","objective":"实现软件修复",
                    "acceptance_criteria":["通过检查"],"approval_policy":"human_confirm"}
            });
            super::super::set(&input, 1000).unwrap();
            super::super::load().unwrap().remove(0)
        }
    }

    impl Drop for Environment {
        fn drop(&mut self) {
            for (key, previous) in &self.previous {
                if let Some(value) = previous {
                    std::env::set_var(key, value);
                } else {
                    std::env::remove_var(key);
                }
            }
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn committed_occurrence_survives_restart_and_never_executes_without_confirmation() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let mut schedule = env.schedule();
        let queued = enqueue_automatic(&schedule, 1020, 1021).unwrap();
        schedule.input["objective"] = json!("编辑后的另一项需求");
        super::super::save(&[schedule.clone()]).unwrap();
        let duplicate = enqueue_automatic(&schedule, 1020, 1022).unwrap();
        assert_eq!(queued.id, duplicate.id);
        assert_eq!(pending().unwrap().len(), 1);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scheduler::scheduled_mission::tests::restart_dispatch_child",
                "--nocapture",
            ])
            .env("HIMIND_SCHEDULE_RESTART_TEST", "dispatch")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let receipt = dispatch(queued).unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        let mission = MissionStore::open_default()
            .unwrap()
            .get(mission_id)
            .unwrap();
        assert_eq!(mission.objective, "实现软件修复");
        assert_eq!(mission.status, MissionStatus::AwaitingAssignment);
        assert!(mission.confirmation.is_none());
        assert!(mission.tasks.is_empty());
        assert_eq!(mission.workspace.permission_mode, "workspace_write");
        assert_eq!(
            mission.workspace.adjustment_mode,
            MissionAdjustmentMode::ConfirmChanges
        );
        assert!(mission.workspace.write_scope.is_empty());
        let replay = dispatch(duplicate).unwrap();
        assert_eq!(replay["occurrence"]["mission_id"], mission_id);
        assert!(pending().unwrap().is_empty());
        let pin = mission.workflow.as_ref().unwrap();
        let (method, _) = crate::workflow::WorkflowStore::open_default()
            .unwrap()
            .load_pinned_version(
                &pin.workflow_id,
                &pin.workflow_version,
                &pin.workflow_sha256,
            )
            .unwrap();
        assert_eq!(method.supported_runtimes, ["personal.codex"]);
        assert!(method.roles.contains_key("reviewer"));
    }

    #[test]
    fn restart_dispatch_child() {
        if std::env::var("HIMIND_SCHEDULE_RESTART_TEST").as_deref() != Ok("dispatch") {
            return;
        }
        let queue = pending().unwrap();
        assert_eq!(queue.len(), 1);
        let result = dispatch(queue.into_iter().next().unwrap()).unwrap();
        assert_eq!(result["occurrence"]["status"], "created");
    }

    #[test]
    fn mission_commit_before_receipt_recovers_even_after_registry_changes() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "retry-request", 1021).unwrap();
        let target = FrozenTarget::new(&schedule);
        let mission = entry::create(&target.intent(&queued.id).unwrap()).unwrap();
        std::fs::write(
            crate::workspace_registry::registry_path(),
            serde_json::to_vec(&Registry::default()).unwrap(),
        )
        .unwrap();
        let result = dispatch(pending().unwrap().remove(0)).unwrap();
        assert_eq!(result["occurrence"]["mission_id"], mission.mission_id);
        let replay = enqueue_manual(&[], &schedule.id, "retry-request", 2000).unwrap();
        assert_eq!(replay.id, queued.id);
        assert!(enqueue_manual(&[], "another-plan", "retry-request", 2000).is_err());
    }

    #[test]
    fn changed_ownership_and_missing_review_expert_fail_closed() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued = enqueue_automatic(&schedule, 1020, 1021).unwrap();
        let mut registry = Registry::load().unwrap();
        registry.workspaces[0].project_id = "unrelated-project".into();
        std::fs::write(
            crate::workspace_registry::registry_path(),
            serde_json::to_vec(&registry).unwrap(),
        )
        .unwrap();
        let receipt = dispatch(queued).unwrap();
        assert_eq!(receipt["occurrence"]["status"], "failed");
        assert!(MissionStore::open_default()
            .unwrap()
            .list(20)
            .unwrap()
            .is_empty());
        registry.workspaces[0].project_id = "project".into();
        std::fs::write(
            crate::workspace_registry::registry_path(),
            serde_json::to_vec(&registry).unwrap(),
        )
        .unwrap();
        std::fs::remove_dir_all(env.root.join("experts/com.himind.expert.quality-engineer"))
            .unwrap();
        let queued = enqueue_automatic(&schedule, 1080, 1081).unwrap();
        let receipt = dispatch(queued).unwrap();
        assert_eq!(receipt["occurrence"]["status"], "failed");
        assert!(MissionStore::open_default()
            .unwrap()
            .list(20)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn manual_retry_keeps_frozen_input_and_deletion_cancels_only_pending() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let mut schedule = env.schedule();
        let queued = enqueue_manual(&[schedule.clone()], &schedule.id, "manual", 1020).unwrap();
        schedule.input["objective"] = json!("编辑后的需求");
        super::super::save(&[schedule.clone()]).unwrap();
        let retry = enqueue_manual(&[schedule.clone()], &schedule.id, "manual", 1080).unwrap();
        assert_eq!(queued.cursor, retry.cursor);
        let result = dispatch(retry).unwrap();
        let mission_id = result["occurrence"]["mission_id"].as_str().unwrap();
        assert_eq!(
            MissionStore::open_default()
                .unwrap()
                .get(mission_id)
                .unwrap()
                .objective,
            "实现软件修复"
        );
        enqueue_manual(&[schedule.clone()], &schedule.id, "cancel-me", 1081).unwrap();
        super::super::delete(&schedule.id).unwrap();
        assert!(pending().unwrap().is_empty());
        assert_eq!(
            MissionStore::open_default()
                .unwrap()
                .get(mission_id)
                .unwrap()
                .status,
            MissionStatus::AwaitingAssignment
        );
        assert_eq!(
            history(&schedule.id, None).unwrap()["occurrences"][0]["status"],
            "canceled"
        );
    }

    #[test]
    fn missed_window_is_recorded_once_and_unsupported_authorization_is_rejected() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let mut schedule = env.schedule();
        assert_eq!(
            enqueue_automatic(&schedule, 1020, 2000).unwrap().status,
            "missed"
        );
        assert_eq!(
            enqueue_automatic(&schedule, 1020, 2100).unwrap().status,
            "missed"
        );
        assert!(pending().unwrap().is_empty());
        assert_eq!(
            history(&schedule.id, None).unwrap()["occurrences"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        schedule.input["approval_policy"] = json!("unattended");
        assert!(validate_target(&schedule.target_id, &schedule.input).is_err());
        schedule.input["approval_policy"] = json!("human_confirm");
        schedule.input["workspace_root"] = json!("C:/outside");
        assert!(validate_target(&schedule.target_id, &schedule.input).is_err());
    }

    #[test]
    fn damaged_schedule_store_pauses_reads_and_dispatch_without_canceling_pending() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "damaged-store", 1020).unwrap();
        let original = std::fs::read(super::super::store_path()).unwrap();
        let backup = crate::store::atomic_file::backup_path(&super::super::store_path());
        std::fs::write(&backup, &original).unwrap();
        let damaged = b"[broken schedule file";
        std::fs::write(super::super::store_path(), damaged).unwrap();
        assert!(super::super::load()
            .unwrap_err()
            .to_string()
            .contains("调度已暂停"));
        assert!(super::super::list(1030).is_err());
        assert!(super::super::delete(&schedule.id).is_err());
        assert!(dispatch(queued.clone())
            .unwrap_err()
            .to_string()
            .contains("文件损坏"));
        assert_eq!(pending().unwrap().len(), 1);
        assert_eq!(pending().unwrap()[0].status, "pending");
        assert_eq!(std::fs::read(super::super::store_path()).unwrap(), damaged);
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        // Also preserve a dispatch that was already claimed before the crash.
        OccurrenceStore::default()
            .open()
            .unwrap()
            .execute(
                "UPDATE scheduled_mission SET status = 'dispatching' WHERE id = ?1",
                [&queued.id],
            )
            .unwrap();
        assert!(dispatch(queued.clone()).is_err());
        assert_eq!(pending().unwrap()[0].status, "dispatching");
        std::fs::write(super::super::store_path(), &original).unwrap();
        let result = dispatch(pending().unwrap().remove(0)).unwrap();
        assert_eq!(result["occurrence"]["status"], "created");
        let replay = dispatch(queued).unwrap();
        assert_eq!(
            result["occurrence"]["mission_id"],
            replay["occurrence"]["mission_id"]
        );
    }

    #[test]
    fn invalid_legacy_store_does_not_migrate_to_an_empty_current_store() {
        let _lock = crate::store::paths::test_env_lock();
        let _env = Environment::new();
        let path = super::super::legacy_store_path();
        for damaged in [b"{invalid".as_slice(), b"{}".as_slice(), b"\xff".as_slice()] {
            std::fs::write(&path, damaged).unwrap();
            assert!(super::super::load()
                .unwrap_err()
                .to_string()
                .contains("调度已暂停"));
            assert!(!super::super::store_path().exists());
            assert_eq!(std::fs::read(&path).unwrap(), damaged);
        }
        std::fs::remove_file(path).unwrap();
        assert!(super::super::load().unwrap().is_empty());
    }
}
