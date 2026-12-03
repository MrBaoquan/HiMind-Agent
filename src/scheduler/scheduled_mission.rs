//! A schedule occurrence retains its original Mission handoff across processes.
use super::{now_epoch, Schedule};
use crate::mission::{entry, MissionAdjustmentMode, MissionStatus, MissionStore, MissionWorkspace};
use crate::store::atomic_file::lock;
use crate::workspace_registry::Registry;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod notice;

const HISTORY_LIMIT: u32 = 20;
const GRACE_SECONDS: i64 = 300;
const PROJECTION_UPDATE_ATTEMPTS: usize = 4;
pub(super) const NATIVE_DEVELOPMENT_REQUIRED: &str =
    "旧协作计划不能创建新任务，请明确选择原生工具和执行权限";

pub(super) fn has_native_execution_scope(input: &Value) -> bool {
    input["execution_mode"] == "native_tools"
        && match input["permission_mode"].as_str() {
            Some("workspace_write" | "full_access") => true,
            Some("read_only") => matches!(
                input["approval_policy"].as_str(),
                Some("human_confirm" | "preauthorized")
            ),
            _ => false,
        }
}

#[cfg(test)]
mod native_mode_tests {
    use super::*;
    fn target() -> FrozenTarget {
        FrozenTarget {
            workspace_id: "workspace".into(),
            workspace_root: "C:/native-schedule-fixture".into(),
            notification_snapshot: None,
            input: json!({"project_id":"project","title":"Native development","objective":"Implement and test",
                "acceptance_criteria":["Functional behavior passes"],"approval_policy":"human_confirm"}),
        }
    }
    #[test]
    fn old_frozen_occurrence_never_infers_native_tools() {
        let intent = target().intent("schedule-native-fixture").unwrap();
        assert!(intent.workspace.execution_mode.is_empty());
        assert_eq!(intent.workspace.permission_mode, "workspace_write");
        assert!(intent.workspace.write_scope.is_empty());
    }
    #[test]
    fn explicit_native_schedule_freezes_full_access_and_workspace_scope() {
        let mut target = target();
        target.input["execution_mode"] = json!("native_tools");
        target.input["permission_mode"] = json!("full_access");
        let intent = target.intent("schedule-native-fixture").unwrap();
        assert_eq!(intent.workspace.execution_mode, "native_tools");
        assert_eq!(intent.workspace.permission_mode, "full_access");
        assert_eq!(intent.workspace.read_scope, vec!["."]);
        assert_eq!(intent.workspace.write_scope, vec!["."]);
    }
    #[test]
    fn explicit_read_only_schedule_freezes_empty_write_scope() {
        let mut target = target();
        target.input["execution_mode"] = json!("native_tools");
        target.input["permission_mode"] = json!("read_only");
        assert!(has_native_execution_scope(&target.input));
        let intent = target.intent("schedule-native-fixture").unwrap();
        assert_eq!(intent.workspace.permission_mode, "read_only");
        assert_eq!(intent.workspace.read_scope, ["."]);
        assert!(intent.workspace.write_scope.is_empty());
        target.input["approval_policy"] = json!("preauthorized");
        assert!(has_native_execution_scope(&target.input));
        assert!(target.intent("schedule-native-fixture").is_err());
    }
    #[test]
    fn legacy_authorization_does_not_silently_grant_native_or_full_access() {
        let mut target = target();
        target.input["permission_mode"] = json!("full_access");
        assert!(target.intent("schedule-native-fixture").is_err());
        target.input["execution_mode"] = json!("native_tools");
        target.input["approval_policy"] = json!("preauthorized");
        assert!(target.intent("schedule-native-fixture").is_err());
        target.input["execution_mode"] = json!("native_tools_unknown");
        target.input["approval_policy"] = json!("human_confirm");
        assert!(target.intent("schedule-native-fixture").is_err());
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    project_id: String,
    title: String,
    objective: String,
    #[serde(default)]
    acceptance_criteria: Vec<String>,
    approval_policy: ApprovalPolicy,
    /// Missing only for historical schedules. Never infer native execution
    /// while reading a previously frozen occurrence or confirmation.
    #[serde(default)]
    execution_mode: String,
    #[serde(default)]
    permission_mode: String,
    #[serde(default)]
    result_notification: Option<notice::ResultNotification>,
    #[serde(default)]
    result_notification_route: Option<notice::WeixinSubscription>,
    #[serde(default)]
    authorization: Option<crate::mission::schedule_authorization::AuthorizationRef>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalPolicy {
    HumanConfirm,
    Preauthorized,
}

impl Request {
    fn allows_weixin_notification(&self) -> bool {
        matches!(self.approval_policy, ApprovalPolicy::HumanConfirm)
            || (self.execution_mode == "native_tools" && self.permission_mode == "read_only")
    }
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
        if request.result_notification.is_some() && !request.allows_weixin_notification() {
            return Err("SCHEDULE_PERSONAL_NOTIFICATION_POLICY_UNSUPPORTED".into());
        }
        if let Some(route) = &request.result_notification_route {
            if request.result_notification != Some(notice::ResultNotification::PersonalWeixin) {
                return Err("SCHEDULE_PERSONAL_NOTIFICATION_ROUTE_WITHOUT_SUBSCRIPTION".into());
            }
            route.validate()?;
        }
        let native_tools = request.execution_mode == "native_tools";
        let read_only = request.permission_mode == "read_only";
        if !matches!(request.execution_mode.as_str(), "" | "native_tools")
            || !matches!(
                request.permission_mode.as_str(),
                "" | "read_only" | "workspace_write" | "full_access"
            )
            || (!native_tools && request.permission_mode == "full_access")
            || (read_only && !native_tools)
        {
            return Err(
                "该计划执行模式或权限不受当前授权合同支持；旧预授权合同不授予原生工具或完全访问"
                    .into(),
            );
        }
        let adjustment_mode = match request.approval_policy {
            ApprovalPolicy::HumanConfirm => MissionAdjustmentMode::ConfirmChanges,
            ApprovalPolicy::Preauthorized => {
                let reference = request
                    .authorization
                    .as_ref()
                    .ok_or("预授权计划缺少已批准的合同引用")?;
                if native_tools {
                    super::authorization::validate_native_reference(
                        reference,
                        &request.execution_mode,
                        if request.permission_mode.is_empty() {
                            "workspace_write"
                        } else {
                            &request.permission_mode
                        },
                        now_epoch().max(0) as u64,
                    )?;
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
                permission_mode: if request.permission_mode.is_empty() {
                    "workspace_write".into()
                } else {
                    request.permission_mode
                },
                execution_mode: request.execution_mode,
                adjustment_mode,
                // The reviewed plan grants individual paths at confirmation.
                read_scope: if native_tools {
                    vec![".".into()]
                } else {
                    Vec::new()
                },
                write_scope: if native_tools && !read_only {
                    vec![".".into()]
                } else {
                    Vec::new()
                },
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
    pub(super) id: String,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) result: Option<Value>,
    #[serde(skip)]
    result_json: String,
    #[serde(skip)]
    personal_weixin_notification: bool,
}

const SELECT: &str = "SELECT cursor, id, schedule_id, trigger, scheduled_at, recorded_at,
    covered_until, status, mission_id, error, result_json,
    CASE WHEN json_valid(frozen_target) THEN COALESCE(
        json_extract(frozen_target, '$.input.result_notification') = 'personal_weixin', 0
    ) ELSE 1 END
    FROM scheduled_mission";

fn occurrence(row: &Row<'_>) -> rusqlite::Result<Occurrence> {
    let raw_result: String = row.get(10)?;
    let result: Value = serde_json::from_str(&raw_result).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(error))
    })?;
    if !result.is_object() {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            10,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "scheduled occurrence result must be a JSON object",
            )),
        ));
    }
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
        result: (!result.as_object().is_some_and(|object| object.is_empty())).then_some(result),
        result_json: raw_result,
        personal_weixin_notification: row.get(11)?,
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
                 error TEXT NOT NULL DEFAULT '',
                 result_json TEXT NOT NULL DEFAULT '{}'
             );
             CREATE INDEX IF NOT EXISTS schedule_occurrence_history
                 ON scheduled_mission(schedule_id, cursor DESC);
             CREATE INDEX IF NOT EXISTS schedule_occurrence_pending
                 ON scheduled_mission(cursor) WHERE status IN ('pending', 'dispatching');",
        )?;
        let has_result_json: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('scheduled_mission') WHERE name='result_json')",
            [],
            |row| row.get(0),
        )?;
        if !has_result_json {
            connection.execute(
                "ALTER TABLE scheduled_mission ADD COLUMN result_json TEXT NOT NULL DEFAULT '{}'",
                [],
            )?;
        }
        notice::migrate(&connection)?;
        Ok(connection)
    }

    // Never create or migrate the store from a read-only capability. A legacy
    // schema is upgraded by the next host tick, not by a client query.
    fn open_read_only(&self) -> Result<Connection, Box<dyn Error>> {
        let connection = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(Duration::from_secs(5))?;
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
        legacy_automatic: bool,
    ) -> Result<Occurrence, Box<dyn Error>> {
        let trigger = if scheduled_at.is_some() {
            "automatic"
        } else {
            "manual"
        };
        let (status, error) = if legacy_automatic {
            ("skipped", NATIVE_DEVELOPMENT_REQUIRED)
        } else if missed {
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
        !has_native_execution_scope(&schedule.input),
    )
}

fn manual_occurrence_id(request_id: &str) -> Result<String, Box<dyn Error>> {
    if request_id.is_empty()
        || request_id.len() > 80
        || !request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("手动触发需要有效的请求 ID".into());
    }
    Ok(format!("schedule:manual:{request_id}"))
}

fn matching_manual_occurrence(
    connection: &Connection,
    id: &str,
    schedule_id: &str,
) -> Result<Option<Occurrence>, Box<dyn Error>> {
    let result = OccurrenceStore::get(connection, id)?;
    if result
        .as_ref()
        .is_some_and(|record| record.schedule_id != schedule_id)
    {
        return Err("该触发请求已经用于其他计划".into());
    }
    Ok(result)
}

pub(super) fn manual_replay(
    schedule_id: &str,
    request_id: &str,
) -> Result<Option<Occurrence>, Box<dyn Error>> {
    let id = manual_occurrence_id(request_id)?;
    let store = OccurrenceStore::default();
    if !store.path.try_exists()? {
        return Ok(None);
    }
    matching_manual_occurrence(&store.open_read_only()?, &id, schedule_id)
}

pub(super) fn enqueue_manual(
    schedules: &[Schedule],
    schedule_id: &str,
    request_id: &str,
    now: i64,
) -> Result<Occurrence, Box<dyn Error>> {
    enqueue_manual_inner(schedules, schedule_id, request_id, now, false)
}

#[cfg(test)]
pub(super) fn enqueue_historical_fixture(
    schedules: &[Schedule],
    schedule_id: &str,
    request_id: &str,
    now: i64,
) -> Result<Occurrence, Box<dyn Error>> {
    enqueue_manual_inner(schedules, schedule_id, request_id, now, true)
}

fn enqueue_manual_inner(
    schedules: &[Schedule],
    schedule_id: &str,
    request_id: &str,
    now: i64,
    historical_fixture: bool,
) -> Result<Occurrence, Box<dyn Error>> {
    let id = manual_occurrence_id(request_id)?;
    if let Some(record) = manual_replay(schedule_id, request_id)? {
        return Ok(record);
    }
    let schedule = schedules
        .iter()
        .find(|schedule| schedule.id == schedule_id && schedule.kind == "mission")
        .ok_or("找不到该协作任务计划")?;
    if !historical_fixture && !has_native_execution_scope(&schedule.input) {
        return Err(NATIVE_DEVELOPMENT_REQUIRED.into());
    }
    let connection = OccurrenceStore::default().open()?;
    let record = OccurrenceStore::insert(&connection, &id, schedule, None, now, false, false)?;
    if record.schedule_id != schedule_id {
        return Err("该触发请求已经用于其他计划".into());
    }
    Ok(record)
}

pub(super) fn pending() -> Result<Vec<Occurrence>, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(Vec::new());
    }
    let connection = store.open()?;
    let mut recoverable = Vec::new();
    for item in OccurrenceStore::recoverable(&connection)? {
        let item = reconcile_mission(&connection, item)?;
        if matches!(item.status.as_str(), "pending" | "dispatching") {
            recoverable.push(item);
        }
    }
    Ok(recoverable)
}

/// Refresh occurrence projections from linked Missions on the scheduler tick,
/// so terminal notifications do not depend on a UI read.
pub(super) fn reconcile_tracked() -> Result<usize, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(0);
    }
    let connection = store.open()?;
    let mut statement = connection.prepare(&format!(
        "{SELECT} WHERE mission_id <> ''
         AND (status NOT IN ('completed', 'failed', 'canceled')
              OR (status = 'completed'
                  AND (json_type(result_json, '$.scheduled_result') IS NULL
                       OR json_type(result_json, '$.scheduled_result') = 'null'))
              OR (trigger = 'automatic' AND status = 'completed'
                  AND json_type(result_json, '$.personal_weixin_notification') IS NULL
                  AND CASE WHEN json_valid(frozen_target) THEN
                      json_extract(frozen_target, '$.input.result_notification') = 'personal_weixin'
                      AND json_type(frozen_target, '$.notification_snapshot') = 'text'
                  END)
              OR json_extract(result_json, '$.terminal_notification.state') = 'pending')
         ORDER BY cursor"
    ))?;
    let rows = statement.query_map([], occurrence)?;
    let occurrences = rows.collect::<Result<Vec<_>, _>>()?;
    let mut reconciled = 0usize;
    let mut failures = Vec::new();
    for item in occurrences {
        let id = item.id.clone();
        match reconcile_mission(&connection, item) {
            Ok(_) => reconciled = reconciled.saturating_add(1),
            Err(error) => failures.push(format!("{id}: {error}")),
        }
    }
    if failures.is_empty() {
        Ok(reconciled)
    } else {
        Err(format!(
            "scheduled Mission reconciliation completed {reconciled} occurrence(s), failed {}: {}",
            failures.len(),
            failures.join("; "),
        )
        .into())
    }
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
    let connection = store.open_read_only()?;
    Ok(connection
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
    dispatch_inner(queued, false)
}

#[cfg(test)]
pub(super) fn dispatch_historical_fixture(queued: Occurrence) -> Result<Value, Box<dyn Error>> {
    dispatch_inner(queued, true)
}

fn dispatch_inner(queued: Occurrence, historical_fixture: bool) -> Result<Value, Box<dyn Error>> {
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
    let mut reconcile = true;
    if claimed {
        let raw: String = connection.query_row(
            "SELECT frozen_target FROM scheduled_mission WHERE id = ?1",
            [&id],
            |row| row.get(0),
        )?;
        let target = (|| -> Result<FrozenTarget, Box<dyn Error>> {
            let target: FrozenTarget = serde_json::from_str(&raw)?;
            let request: Request = serde_json::from_value(target.input.clone())?;
            if target.workspace_id.trim().is_empty()
                || target.workspace_root.trim().is_empty()
                || request.project_id.trim().is_empty()
                || matches!(request.approval_policy, ApprovalPolicy::Preauthorized)
                    != request.authorization.is_some()
            {
                return Err("冻结触发记录缺少工作区身份或授权引用".into());
            }
            Ok(target)
        })();
        let allow_new = target
            .as_ref()
            .is_ok_and(|target| historical_fixture || has_native_execution_scope(&target.input));
        let create = || -> Result<Option<crate::mission::MissionView>, Box<dyn Error>> {
            let target = target?;
            if target.input["approval_policy"] == "preauthorized" {
                if !allow_new {
                    return replay_retired_candidate(&target, &id);
                }
                return create_candidate_mission(&target, &id).map(Some);
            }
            let request = target.intent(&id)?;
            // If the exact handoff committed, link it even after retirement
            // or a change to workspace registration.
            if let Some(mission) = entry::replay(&request)? {
                return Ok(Some(mission));
            }
            if !allow_new {
                return Ok(None);
            }
            target.verify_binding(&Registry::load()?)?;
            entry::create(&request).map(Some)
        };
        // A retired occurrence can only link a committed handoff. Reconcile
        // normal projections on later ticks, outside this read-only replay.
        reconcile = allow_new;
        match create() {
            Ok(Some(mission)) => {
                connection.execute(
                    "UPDATE scheduled_mission SET status = 'created', mission_id = ?2, error = ''
                     WHERE id = ?1",
                    params![id, mission.mission_id],
                )?;
            }
            Ok(None) => {
                connection.execute(
                    "UPDATE scheduled_mission SET status = 'skipped', error = ?2 WHERE id = ?1",
                    params![id, NATIVE_DEVELOPMENT_REQUIRED],
                )?;
            }
            Err(error) if super::is_transient_database_lock(error.as_ref()) => {
                connection.execute(
                    "UPDATE scheduled_mission SET error = '正在等待存储，稍后重试' WHERE id = ?1",
                    [&id],
                )?;
            }
            Err(error) if !allow_new => {
                connection.execute(
                    "UPDATE scheduled_mission SET status = 'failed', error = ?2 WHERE id = ?1",
                    params![id, format!("历史触发对账失败：{error}")],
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
    let receipt = if reconcile {
        reconcile_mission(&connection, receipt)?
    } else {
        receipt
    };
    Ok(json!({"occurrence": project_status(&receipt, &connection), "replayed": !claimed}))
}

fn create_candidate_mission(
    target: &FrozenTarget,
    id: &str,
) -> Result<crate::mission::MissionView, Box<dyn Error>> {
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
            &super::candidate::scheduled_storage_root(),
            id,
        )?;
        binding.candidate_root = receipt.candidate_root;
        binding.source_manifest_sha256 = receipt.source_manifest_sha256;
        binding.phase = "prepared".into();
        super::authorization::save_binding(&binding)?;
    }
    let handoff = candidate_handoff(id, &binding, policy);
    let store = MissionStore::open_default()?;
    // A crash may occur after MissionStore commits but before the occurrence
    // binding is saved. Recover that exact handoff before overlap checks: an
    // active source claim must not turn a committed Mission into a false skip.
    let fingerprint = crate::mission::schedule_authorization::sha256(&handoff)?;
    let mission = if let Some(committed) = store.handoff_replay(id, &fingerprint)? {
        committed
    } else {
        // Check again after freezing, including recovery from a prepared
        // binding with no previously committed Mission.
        super::authorization::ensure_source_idle(&target.workspace_root)?;
        let now = super::now_epoch().max(0) as u64;
        super::authorization::active(&reference, now)?;
        super::authorization::remaining_seconds(&binding, now)?;
        store.create_handoff(&handoff)?
    };
    binding.mission_id = mission.mission_id.clone();
    binding.phase = "created".into();
    super::authorization::save_binding(&binding)?;
    Ok(mission)
}

fn candidate_handoff(
    id: &str,
    binding: &super::authorization::Binding,
    policy: &crate::mission::schedule_authorization::CandidatePolicy,
) -> crate::mission::MissionHandoffInput {
    let reference = &binding.authorization;
    crate::mission::MissionHandoffInput {
        idempotency_key: id.into(),
        source_client: "scheduler-candidate".into(),
        source_reference: id.into(),
        source_message_refs: vec![],
        context_summary: format!(
            "宿主冻结的代码候选合同：{}；源源码清单哈希：{}。只向候选目录交付，不自动应用原目录。{}",
            reference.policy_sha256, binding.source_manifest_sha256,
            if policy.is_native() {"使用已批准的原生开发权限和真实功能检查；完全访问的 cwd 不是文件系统沙箱。"} else {"项目脚本未执行。"}
        ),
        title: policy.title.clone(),
        objective: policy.objective.clone(),
        workspace: MissionWorkspace {
            execution_mode: policy.execution_mode().into(),
            root: binding.candidate_root.clone(),
            permission_mode: policy.permission_mode().into(),
            adjustment_mode: MissionAdjustmentMode::ConfirmChanges,
            read_scope: policy.read_paths.clone(),
            write_scope: policy.write_paths.clone(),
        },
        acceptance_criteria: policy.acceptance_criteria.clone(),
        workflow: policy.workflow.clone(),
        plan_mode: crate::mission::MissionPlanMode::Generated,
        imported_plan: None,
    }
}

fn replay_retired_candidate(
    target: &FrozenTarget,
    id: &str,
) -> Result<Option<crate::mission::MissionView>, Box<dyn Error>> {
    let reference = serde_json::from_value(target.input["authorization"].clone())?;
    let Some(binding) = super::authorization::binding_snapshot(id)? else {
        return Ok(None);
    };
    let Some(authorization) = super::authorization::record_snapshot(&reference)? else {
        return Ok(None);
    };
    if binding.occurrence_id != id
        || binding.authorization != reference
        || binding.schedule_id != authorization.policy.schedule_id
        || authorization.policy.workspace_id != target.workspace_id
        || !crate::workspace_registry::paths_equal(
            &authorization.policy.source_root,
            &target.workspace_root,
        )
    {
        return Err("历史触发与冻结授权合同不一致".into());
    }
    if binding.candidate_root.is_empty() {
        return Ok(None);
    }
    let handoff = candidate_handoff(id, &binding, &authorization.policy);
    let fingerprint = crate::mission::schedule_authorization::sha256(&handoff)?;
    let committed = MissionStore::handoff_replay_snapshot_default(id, &fingerprint)?;
    if !binding.mission_id.is_empty()
        && committed
            .as_ref()
            .map(|mission| mission.mission_id.as_str())
            != Some(binding.mission_id.as_str())
    {
        return Err("历史候选绑定与已提交的任务不一致".into());
    }
    Ok(committed)
}

pub(crate) struct WeixinNotice {
    pub notice_id: String,
    pub mission_id: String,
    pub occurrence_id: String,
    pub instance_id: String,
    pub generation: u64,
    pub read_only: bool,
}

pub(crate) fn weixin_notices(
    instance_id: &str,
    generation: u64,
    after: i64,
) -> Result<Vec<(i64, Option<WeixinNotice>)>, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(Vec::new());
    }
    let connection = store.open()?;
    let schedules = super::load_snapshot(false)?;
    let mut scan = connection.prepare(
        "SELECT o.cursor,n.notice_id,n.mission_id,o.id,o.schedule_id,n.schedule_snapshot,
                o.frozen_target,o.result_json
         FROM scheduled_mission_notice n JOIN scheduled_mission o ON o.id=n.occurrence_id
         WHERE n.provider_id='weixin' AND o.status='completed' AND o.cursor>?1
           AND o.mission_id=n.mission_id
           AND CASE WHEN json_valid(o.frozen_target) THEN
               json_extract(o.frozen_target,'$.input.result_notification_route.instance_id')=?2
               AND json_extract(o.frozen_target,'$.input.result_notification_route.generation')=?3
           END
           AND CASE WHEN json_valid(o.result_json) THEN
               json_extract(o.result_json,'$.scheduled_result.schema_version')
                   IN ('scheduled_mission_result.v1',?4)
           END
         ORDER BY o.cursor LIMIT 12",
    )?;
    let rows = scan.query_map(
        params![
            after,
            instance_id,
            generation,
            crate::mission::completion::READ_ONLY_RESULT_SCHEMA
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        },
    )?;
    let mut result = Vec::new();
    for row in rows {
        let (
            cursor,
            notice_id,
            mission_id,
            occurrence_id,
            schedule_id,
            fingerprint,
            frozen_target,
            result_json,
        ) = row?;
        let item = weixin_notice_from_snapshot(
            &schedules,
            notice_id,
            mission_id,
            occurrence_id,
            &schedule_id,
            &fingerprint,
            &frozen_target,
            &result_json,
        )?;
        result.push((cursor, item));
    }
    Ok(result)
}

fn weixin_notice_from_snapshot(
    schedules: &[Schedule],
    notice_id: String,
    mission_id: String,
    occurrence_id: String,
    schedule_id: &str,
    fingerprint: &str,
    frozen_target: &str,
    result_json: &str,
) -> Result<Option<WeixinNotice>, Box<dyn Error>> {
    if !schedules.iter().any(|schedule| {
        schedule.id == schedule_id
            && schedule.enabled
            && notice::snapshot(schedule).as_deref() == Some(fingerprint)
    }) {
        return Ok(None);
    }
    let Ok(frozen) = serde_json::from_str::<FrozenTarget>(frozen_target) else {
        return Ok(None);
    };
    if frozen.notification_snapshot.as_deref() != Some(fingerprint) {
        return Ok(None);
    }
    let Ok(request) = serde_json::from_value::<Request>(frozen.input) else {
        return Ok(None);
    };
    if request.result_notification != Some(notice::ResultNotification::PersonalWeixin)
        || !request.allows_weixin_notification()
        || [&request.project_id, &mission_id, &occurrence_id]
            .into_iter()
            .any(|id| !super::result_refs::valid_id(id))
    {
        return Ok(None);
    }
    if matches!(request.approval_policy, ApprovalPolicy::Preauthorized)
        && !request.authorization.as_ref().is_some_and(|reference| {
            super::authorization::active(reference, now_epoch().max(0) as u64).is_ok()
        })
    {
        return Ok(None);
    }
    let Some(subscription) = request.result_notification_route else {
        return Ok(None);
    };
    if subscription.validate().is_err() {
        return Ok(None);
    }
    let Ok(result) = serde_json::from_str::<Value>(result_json) else {
        return Ok(None);
    };
    let Some(publication) = personal_weixin_publication(&result, &occurrence_id, &mission_id)
    else {
        return Ok(None);
    };
    if result.get("personal_weixin_notification") != Some(&publication) {
        return Ok(None);
    }
    let refs = super::result_refs::resolve(&json!({
        "project_id":request.project_id,"mission_id":mission_id,"occurrence_id":occurrence_id
    }))?;
    Ok(
        (refs["result_state"] == "available").then_some(WeixinNotice {
            notice_id,
            mission_id,
            occurrence_id,
            instance_id: subscription.instance_id,
            generation: subscription.generation,
            read_only: refs["references"]["kind"] == "read_only_check",
        }),
    )
}

pub(crate) fn weixin_notice(notice_id: &str) -> Result<Option<WeixinNotice>, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(None);
    }
    let connection = store.open_read_only()?;
    let row: Option<(String, String, String, String, String, String)> = connection
        .query_row(
            "SELECT n.mission_id,o.id,o.schedule_id,n.schedule_snapshot,o.frozen_target,o.result_json
         FROM scheduled_mission_notice n JOIN scheduled_mission o ON o.id=n.occurrence_id
         WHERE n.notice_id=?1 AND n.provider_id='weixin' AND o.status='completed'
           AND o.mission_id=n.mission_id",
            [notice_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((mission_id, occurrence_id, schedule_id, fingerprint, frozen_target, result_json)) =
        row
    else {
        return Ok(None);
    };
    weixin_notice_from_snapshot(
        &super::load_snapshot(false)?,
        notice_id.into(),
        mission_id,
        occurrence_id,
        &schedule_id,
        &fingerprint,
        &frozen_target,
        &result_json,
    )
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
    match super::authorization::binding_snapshot(&item.id) {
        Ok(Some(binding)) => {
            result["candidate"] = json!({"phase":binding.phase,"candidate_root":binding.candidate_root,
                "source_manifest_sha256":binding.source_manifest_sha256,"error":binding.error});
        }
        Ok(None) => {}
        Err(_) => result["candidate_unavailable"] = json!(true),
    }
    if !item.mission_id.is_empty() {
        match MissionStore::status_snapshot_default(&item.mission_id) {
            Ok(Some((status, updated_at))) => {
                result["mission_status"] = json!(status);
                result["mission_updated_at"] = json!(updated_at);
            }
            Ok(None) | Err(_) => result["mission_unavailable"] = json!(true),
        }
    }
    match notice::read(connection, &item.id, &item.mission_id) {
        Ok(Some(notice)) => result["result_notification"] = json!(notice.with_delivery_status()),
        Ok(None) => {}
        Err(_) => result["result_notification_unavailable"] = json!(true),
    }
    result
}

/// Immutable identity projected from the scheduler database. This carries no
/// permission and deliberately does not depend on the current schedule record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScheduledDraftTarget {
    pub occurrence_id: String,
    pub mission_id: String,
    pub schedule_id: String,
    pub project_id: String,
    pub workspace_id: String,
    pub workspace: MissionWorkspace,
    pub title: String,
    pub objective: String,
    pub acceptance_criteria: Vec<String>,
    pub frozen_target_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_executor: Option<String>,
}

pub(crate) fn human_confirm_draft_target(
    occurrence_id: &str,
    mission_id: &str,
) -> Result<ScheduledDraftTarget, Box<dyn Error>> {
    use sha2::{Digest, Sha256};

    let store = OccurrenceStore::default();
    let connection =
        Connection::open_with_flags(&store.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    let (bound_mission, schedule_id, status, raw): (String, String, String, String) = connection
        .query_row(
        "SELECT mission_id, schedule_id, status, frozen_target FROM scheduled_mission WHERE id=?1",
        [occurrence_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    if bound_mission != mission_id
        || schedule_id.is_empty()
        || !matches!(
            status.as_str(),
            "created"
                | "awaiting_confirmation"
                | "running"
                | "waiting"
                | "completed"
                | "failed"
                | "canceled"
        )
    {
        return Err("schedule occurrence is not bound to this Mission".into());
    }
    let target: FrozenTarget = serde_json::from_str(&raw)?;
    let request: Request = serde_json::from_value(target.input.clone())?;
    if !matches!(request.approval_policy, ApprovalPolicy::HumanConfirm)
        || request.authorization.is_some()
        || request.project_id.trim().is_empty()
        || target.workspace_id.trim().is_empty()
    {
        return Err("schedule occurrence is not a human-confirm project workspace target".into());
    }
    let intent = target.intent(occurrence_id)?;
    Ok(ScheduledDraftTarget {
        occurrence_id: occurrence_id.into(),
        mission_id: mission_id.into(),
        schedule_id,
        project_id: request.project_id,
        workspace_id: target.workspace_id,
        workspace: intent.workspace,
        title: intent.title.trim().into(),
        objective: intent.objective.trim().into(),
        acceptance_criteria: intent.acceptance_criteria,
        frozen_target_sha256: format!("{:x}", Sha256::digest(raw.as_bytes())),
        personal_executor: None,
    })
}

pub(crate) fn verify_draft_target_registration(
    target: &ScheduledDraftTarget,
) -> Result<(), Box<dyn Error>> {
    let current = resolve_binding(&Registry::load()?, &target.project_id, &target.workspace_id)?;
    if !crate::workspace_registry::paths_equal(&current, &target.workspace.root) {
        return Err(
            "registered workspace changed since the scheduled occurrence was recorded".into(),
        );
    }
    Ok(())
}

pub(crate) fn project_id_for_occurrence(
    occurrence_id: &str,
    mission_id: &str,
) -> Result<String, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    let connection = store.open_read_only()?;
    let (bound_mission, frozen_target): (String, String) = connection.query_row(
        "SELECT mission_id, frozen_target FROM scheduled_mission WHERE id=?1",
        [occurrence_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if bound_mission != mission_id {
        return Err("schedule occurrence is bound to another Mission".into());
    }
    let target: FrozenTarget = serde_json::from_str(&frozen_target)?;
    let request: Request = serde_json::from_value(target.input)?;
    if request.project_id.trim().is_empty() {
        return Err("schedule occurrence has no registered project".into());
    }
    Ok(request.project_id)
}

pub(crate) fn native_completion_target(
    mission: &crate::mission::MissionView,
    binding: &super::authorization::Binding,
) -> Result<(String, String, String), Box<dyn Error>> {
    let database = OccurrenceStore::default();
    let connection =
        Connection::open_with_flags(&database.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    let (schedule_id, mission_id, frozen_target): (String, String, String) = connection.query_row(
        "SELECT schedule_id, mission_id, frozen_target FROM scheduled_mission WHERE id=?1",
        [&binding.occurrence_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let target: FrozenTarget = serde_json::from_str(&frozen_target)?;
    let request: Request = serde_json::from_value(target.input)?;
    if schedule_id != binding.schedule_id
        || mission_id != mission.mission_id
        || !matches!(request.approval_policy, ApprovalPolicy::Preauthorized)
        || request.authorization.as_ref() != Some(&binding.authorization)
        || request.execution_mode != "native_tools"
        || request.permission_mode != mission.workspace.permission_mode
        || request.project_id.trim().is_empty()
        || target.workspace_id.trim().is_empty()
        || target.workspace_root.trim().is_empty()
    {
        return Err("native completion does not match its frozen schedule target".into());
    }
    Ok((
        request.project_id,
        target.workspace_id,
        target.workspace_root,
    ))
}

pub(crate) fn persist_terminal_result(
    occurrence_id: &str,
    mission_id: &str,
    result: &Value,
) -> Result<(), Box<dyn Error>> {
    if result.get("occurrence_id").and_then(Value::as_str) != Some(occurrence_id)
        || result.get("mission_id").and_then(Value::as_str) != Some(mission_id)
    {
        return Err("scheduled result identity does not match its occurrence".into());
    }
    let store = OccurrenceStore::default();
    let connection = store.open()?;
    let (bound_mission, raw): (String, String) = connection.query_row(
        "SELECT mission_id, result_json FROM scheduled_mission WHERE id=?1",
        [occurrence_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if bound_mission != mission_id {
        return Err("schedule occurrence is bound to another Mission".into());
    }
    let mut current: Value = serde_json::from_str(&raw)?;
    if !current.is_object() {
        return Err("scheduled occurrence result must be a JSON object".into());
    }
    if let Some(existing) = current.get("scheduled_result") {
        if existing != result {
            return Err("scheduled terminal result already exists with different evidence".into());
        }
        return Ok(());
    }
    current["scheduled_result"] = result.clone();
    let changed = connection.execute(
        "UPDATE scheduled_mission SET result_json=?2
         WHERE id=?1 AND mission_id=?3 AND result_json=?4",
        params![
            occurrence_id,
            serde_json::to_string(&current)?,
            mission_id,
            raw
        ],
    )?;
    if changed != 1 {
        return Err("scheduled terminal result changed concurrently; retry reconciliation".into());
    }
    Ok(())
}

fn mission_occurrence_state(mission: &crate::mission::MissionView) -> (&'static str, String) {
    let error = || {
        mission
            .tasks
            .iter()
            .find(|task| task.status == crate::mission::TaskStatus::Failed)
            .map(|task| format!("任务 {} 失败", task.spec.id))
            .unwrap_or_else(|| "协作任务执行失败".into())
    };
    match mission.status {
        MissionStatus::Active => ("running", String::new()),
        MissionStatus::Waiting => (
            "waiting",
            mission
                .effective_wait
                .as_ref()
                .map(|wait| wait.reason.clone())
                .filter(|reason| !reason.is_empty())
                .unwrap_or_else(|| "协作任务等待处理".into()),
        ),
        MissionStatus::AwaitingConfirmation => ("awaiting_confirmation", "等待人工确认计划".into()),
        MissionStatus::Completed => ("completed", String::new()),
        MissionStatus::Failed => ("failed", error()),
        MissionStatus::Canceled => ("canceled", "协作任务已取消".into()),
        MissionStatus::Draft | MissionStatus::AwaitingAssignment | MissionStatus::Planned => {
            ("created", String::new())
        }
    }
}

fn mission_result_snapshot(mission: &crate::mission::MissionView) -> Value {
    let mut evidence_refs = mission
        .tasks
        .iter()
        .flat_map(|task| task.evidence_refs.iter().cloned())
        .collect::<Vec<_>>();
    evidence_refs.sort();
    evidence_refs.dedup();
    let mut task_counts = serde_json::Map::new();
    for task in &mission.tasks {
        let key = task.status.as_str();
        let count = task_counts
            .get(key)
            .and_then(Value::as_u64)
            .unwrap_or_default()
            .saturating_add(1);
        task_counts.insert(key.into(), json!(count));
    }
    json!({
        "mission_id": mission.mission_id,
        "status": mission.status,
        "updated_at": mission.updated_at,
        "plan_sha256": mission.plan_sha256,
        "workspace_root": mission.workspace.root,
        "evidence_refs": evidence_refs,
        "task_counts": task_counts,
    })
}

fn terminal_notification_status(status: &str) -> Option<&'static str> {
    match status {
        "completed" => Some("candidate_ready"),
        "failed" => Some("failed"),
        "canceled" => Some("canceled"),
        "waiting" | "awaiting_confirmation" => Some("needs_attention"),
        _ => None,
    }
}

pub(super) fn personal_weixin_publication(
    result: &Value,
    occurrence_id: &str,
    mission_id: &str,
) -> Option<Value> {
    let digest = super::result_refs::published_digest(result, occurrence_id, mission_id)?;
    let status = match result["scheduled_result"]["schema_version"].as_str()? {
        crate::mission::completion::READ_ONLY_RESULT_SCHEMA => "read_only_ready",
        "scheduled_mission_result.v1" => "candidate_ready",
        _ => return None,
    };
    let notification = crate::notification_channels::scheduled_mission_notification(
        occurrence_id,
        mission_id,
        status,
    )?;
    Some(json!({
        "state": "published",
        "status": status,
        "notification_id": notification.dedupe_key,
        "result_sha256": digest,
    }))
}

fn apply_terminal_notification(
    result: &mut Value,
    previous: Option<&Value>,
    status: Option<&str>,
    recorded_at: i64,
) -> bool {
    let previous_marker = previous.and_then(|value| value.get("terminal_notification"));
    if let (Some(status), Some(marker)) = (status, previous_marker) {
        if marker.get("status").and_then(Value::as_str) == Some(status)
            && marker.get("state").and_then(Value::as_str) != Some("superseded")
        {
            result["terminal_notification"] = marker.clone();
            // A pending delivery retains its original identity and timestamp.
            // Dispatching is durable uncertainty after a possible send: it,
            // explicit uncertainty and completed receipts must never replay.
            return marker.get("state").and_then(Value::as_str) == Some("pending");
        }
    }
    if let Some(status) = status {
        result["terminal_notification"] = json!({
            "status": status,
            "state": "pending",
            "recorded_at": recorded_at,
        });
        return true;
    }
    if let Some(marker) = previous_marker {
        let mut marker = marker.clone();
        if marker.get("state").and_then(Value::as_str) == Some("pending") {
            marker["state"] = json!("superseded");
        }
        result["terminal_notification"] = marker;
    }
    false
}

struct TerminalNotificationAttempt {
    occurrence_id: String,
    mission_id: String,
    status: String,
    attempt_id: String,
    result_sha256: Option<String>,
}

fn claim_terminal_notification(
    connection: &Connection,
    occurrence_id: &str,
    mission_id: &str,
    status: &str,
) -> Result<Option<TerminalNotificationAttempt>, Box<dyn Error>> {
    use sha2::{Digest, Sha256};

    for _ in 0..PROJECTION_UPDATE_ATTEMPTS {
        let Some(item) = OccurrenceStore::get(connection, occurrence_id)? else {
            return Ok(None);
        };
        if item.mission_id != mission_id || item.personal_weixin_notification {
            return Ok(None);
        }
        let Some(marker) = item
            .result
            .as_ref()
            .and_then(|result| result.get("terminal_notification"))
        else {
            return Ok(None);
        };
        if marker.get("status").and_then(Value::as_str) != Some(status)
            || marker.get("state").and_then(Value::as_str) != Some("pending")
        {
            return Ok(None);
        }
        let attempt_id = format!(
            "scheduled-notification:{:x}",
            Sha256::digest(serde_json::to_vec(&json!([
                occurrence_id,
                mission_id,
                status,
                marker.get("recorded_at")
            ]))?)
        );
        let mut claimed = marker.clone();
        claimed["state"] = json!("dispatching");
        claimed["attempt_id"] = json!(attempt_id);
        claimed["dispatch_started_at"] = json!(now_epoch());
        let mut result = item.result.clone().unwrap_or_else(|| json!({}));
        let result_sha256 = matches!(status, "candidate_ready" | "read_only_ready")
            .then(|| super::result_refs::published_digest(&result, occurrence_id, mission_id))
            .flatten();
        if let Some(digest) = result_sha256.as_ref() {
            claimed["result_sha256"] = json!(digest);
        }
        let attempts = result
            .as_object_mut()
            .ok_or("invalid notification result")?
            .entry("terminal_notification_attempts")
            .or_insert_with(|| json!({}));
        let attempts = attempts
            .as_object_mut()
            .ok_or("invalid notification attempts")?;
        if attempts.contains_key(&attempt_id) {
            return Err(
                "notification attempt already exists; manual receipt reconciliation required"
                    .into(),
            );
        }
        attempts.insert(attempt_id.clone(), claimed.clone());
        result["terminal_notification"] = claimed;
        let changed = connection.execute(
            "UPDATE scheduled_mission SET result_json=?2
             WHERE id=?1 AND mission_id=?3 AND result_json=?4",
            params![
                occurrence_id,
                serde_json::to_string(&result)?,
                mission_id,
                item.result_json
            ],
        )?;
        if changed == 1 {
            return Ok(Some(TerminalNotificationAttempt {
                occurrence_id: occurrence_id.into(),
                mission_id: mission_id.into(),
                status: status.into(),
                attempt_id,
                result_sha256,
            }));
        }
    }
    Ok(None)
}

fn finish_terminal_notification_attempt(
    connection: &Connection,
    attempt: &TerminalNotificationAttempt,
    delivery: (usize, usize),
) -> Result<(), Box<dyn Error>> {
    for _ in 0..PROJECTION_UPDATE_ATTEMPTS {
        let item = OccurrenceStore::get(connection, &attempt.occurrence_id)?
            .ok_or("notification occurrence no longer exists")?;
        if item.mission_id != attempt.mission_id {
            return Err("notification occurrence binding changed after dispatch".into());
        }
        let mut result = item.result.clone().unwrap_or_else(|| json!({}));
        let receipt = result
            .get("terminal_notification_attempts")
            .and_then(|attempts| attempts.get(&attempt.attempt_id))
            .ok_or("notification attempt receipt is missing after dispatch")?;
        if receipt.get("attempt_id").and_then(Value::as_str) != Some(attempt.attempt_id.as_str())
            || receipt.get("status").and_then(Value::as_str) != Some(attempt.status.as_str())
            || receipt.get("result_sha256").and_then(Value::as_str)
                != attempt.result_sha256.as_deref()
        {
            return Err("notification attempt receipt identity changed after dispatch".into());
        }
        if receipt.get("state").and_then(Value::as_str) == Some("handed_off")
            || receipt
                .get("receipt_recorded_at")
                .and_then(Value::as_i64)
                .is_some()
        {
            return Ok(());
        }
        if !matches!(
            receipt.get("state").and_then(Value::as_str),
            Some("dispatching" | "uncertain")
        ) {
            return Err("notification attempt receipt state changed after dispatch".into());
        }
        let mut receipt = receipt.clone();
        let recorded_at = now_epoch();
        receipt["receipt_recorded_at"] = json!(recorded_at);
        if delivery.1 == 0 {
            receipt["state"] = json!("handed_off");
            receipt["handed_off_at"] = json!(recorded_at);
        } else {
            receipt["state"] = json!("uncertain");
        }
        receipt["channels_delivered"] = json!(delivery.0);
        receipt["channels_failed"] = json!(delivery.1);
        result["terminal_notification_attempts"][&attempt.attempt_id] = receipt.clone();
        if result
            .get("terminal_notification")
            .and_then(|marker| marker.get("attempt_id"))
            .and_then(Value::as_str)
            == Some(attempt.attempt_id.as_str())
        {
            result["terminal_notification"] = receipt;
        }
        let changed = connection.execute(
            "UPDATE scheduled_mission SET result_json=?2
             WHERE id=?1 AND mission_id=?3 AND result_json=?4",
            params![
                attempt.occurrence_id,
                serde_json::to_string(&result)?,
                attempt.mission_id,
                item.result_json
            ],
        )?;
        if changed == 1 {
            return Ok(());
        }
        // A competing projection may add results while the send is in flight.
        // Re-read and merge only this attempt's receipt; never send again.
    }
    Err(
        "notification was dispatched but receipt remains uncertain; manual reconciliation required"
            .into(),
    )
}

fn dispatch_terminal_notification_with(
    connection: &Connection,
    occurrence_id: &str,
    mission_id: &str,
    status: &str,
    send: impl FnOnce(&crate::notification_channels::Notification) -> (usize, usize),
) -> Result<bool, Box<dyn Error>> {
    let Some(mut note) = crate::notification_channels::scheduled_mission_notification(
        occurrence_id,
        mission_id,
        status,
    ) else {
        return Ok(false);
    };
    let Some(attempt) = claim_terminal_notification(connection, occurrence_id, mission_id, status)?
    else {
        return Ok(false);
    };
    if let Some(digest) = attempt.result_sha256.as_ref().filter(|_| {
        mission_id.len() <= 160
            && mission_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    }) {
        note.body = format!(
            "正式结果 {}。查看协作任务 himind-agent://open?open=mission&mission_id={mission_id}",
            &digest[..12]
        );
    }
    let delivery = send(&note);
    finish_terminal_notification_attempt(connection, &attempt, delivery)?;
    Ok(true)
}

fn dispatch_terminal_notification(occurrence_id: String, mission_id: String, status: &'static str) {
    let _ = std::thread::Builder::new()
        .name("scheduled-mission-notification".into())
        .spawn(move || {
            use sha2::{Digest, Sha256};

            let store = OccurrenceStore::default();
            let key = format!("{:x}", Sha256::digest(occurrence_id.as_bytes()));
            let lock_path = store
                .path
                .with_file_name(format!("scheduled-notification-{key}"));
            let _guard = match lock(&lock_path) {
                Ok(guard) => guard,
                Err(error) => {
                    eprintln!("scheduled Mission notification lock failed: {error}");
                    return;
                }
            };
            let connection = match store.open() {
                Ok(connection) => connection,
                Err(error) => {
                    eprintln!("scheduled Mission notification store failed: {error}");
                    return;
                }
            };
            if let Err(error) = dispatch_terminal_notification_with(
                &connection,
                &occurrence_id,
                &mission_id,
                status,
                crate::notification_channels::dispatch,
            ) {
                eprintln!("scheduled Mission notification receipt failed: {error}");
            }
        });
}

/// Reconcile the durable occurrence projection with the Mission store. The
/// Mission remains the source of truth; this projection makes history and
/// restart recovery readable without requiring a live worker.
fn reconcile_mission(
    connection: &Connection,
    mut occurrence: Occurrence,
) -> Result<Occurrence, Box<dyn Error>> {
    if occurrence.mission_id.is_empty() {
        return Ok(occurrence);
    }
    let missions = MissionStore::open_default()?;
    let mut publication = None;
    let mut publication_identity = None;
    for _ in 0..PROJECTION_UPDATE_ATTEMPTS {
        let mission = missions.get(&occurrence.mission_id)?;
        let (status, mut error) = mission_occurrence_state(&mission);
        // Preserve independently committed evidence on every CAS retry, then
        // refresh only the Mission-owned projection fields.
        let mut result = occurrence.result.clone().unwrap_or_else(|| json!({}));
        if let Some(snapshot) = mission_result_snapshot(&mission).as_object() {
            for (key, value) in snapshot {
                result[key] = value.clone();
            }
        }
        if let Some(receipt) = missions
            .native_abandonment_receipt(&mission.mission_id)?
            .filter(|_| mission.status == MissionStatus::Canceled)
        {
            result["attempt_disposition"] = json!(receipt);
            error = "已人工放弃未知执行；原生停止与业务完成未证实，工作区占用保留".into();
        }
        let missing_result = result.get("scheduled_result").map_or(true, Value::is_null);
        let mut notification_status = terminal_notification_status(status);
        if mission.status == MissionStatus::Completed {
            if crate::mission::completion::is_read_only_scheduled(&mission) {
                notification_status = Some("read_only_ready");
            }
            if missing_result {
                // Only the final verification transaction's frozen evidence
                // authorizes publication. Completed and the current directory
                // are never enough to reconstruct successful test evidence.
                let identity = (mission.plan_sha256.clone(), mission.updated_at.clone());
                if publication_identity.as_ref() != Some(&identity) {
                    publication = None;
                    publication_identity = Some(identity);
                }
                let published = publication.get_or_insert_with(|| {
                    recover_completed_result(&missions, &mission, &occurrence.id).map_err(|error| {
                        (
                            error
                                .downcast_ref::<CompletionPublicationPending>()
                                .is_some(),
                            error.to_string(),
                        )
                    })
                });
                match published {
                    Ok(published) => {
                        result["scheduled_result"] = published.clone();
                        result["completion_publication"] = json!({"state":"published"});
                    }
                    Err((true, reason)) => {
                        result["completion_publication"] = json!({
                            "state":"pending", "retry":"next_scheduler_tick", "reason":reason,
                        });
                        notification_status = None;
                    }
                    Err((false, reason)) => {
                        error = format!("协作任务已完成，但结果尚未发布：{reason}");
                        result["completion_publication"] =
                            json!({"state":"needs_attention", "reason":reason});
                        notification_status = Some("needs_attention");
                    }
                }
            } else {
                result["completion_publication"] = json!({"state":"published"});
            }
        }
        if occurrence.personal_weixin_notification
            && occurrence.trigger == "automatic"
            && status == "completed"
            && result.get("personal_weixin_notification").is_none()
        {
            if let Some(publication) =
                personal_weixin_publication(&result, &occurrence.id, &occurrence.mission_id)
            {
                result["personal_weixin_notification"] = publication;
            }
        }
        let should_notify = apply_terminal_notification(
            &mut result,
            occurrence.result.as_ref(),
            notification_status.filter(|_| !occurrence.personal_weixin_notification),
            now_epoch(),
        );
        if occurrence.status == status
            && occurrence.error == error
            && occurrence.result.as_ref() == Some(&result)
            && !should_notify
        {
            return OccurrenceStore::get(connection, &occurrence.id)?
                .ok_or_else(|| "scheduled occurrence no longer exists".into());
        }

        // Publication and notification delivery can update the row between
        // reading it and projecting the Mission. Compare the exact stored JSON
        // so the predicate works with legacy JSON formatting as well.
        let result_json = serde_json::to_string(&result)?;
        let changed = connection.execute(
            "UPDATE scheduled_mission SET status=?1, error=?2, result_json=?3
             WHERE id=?4 AND cursor=?5 AND schedule_id=?6 AND mission_id=?7
               AND status=?8 AND error=?9 AND result_json=?10",
            params![
                status,
                error,
                result_json,
                occurrence.id,
                occurrence.cursor,
                occurrence.schedule_id,
                occurrence.mission_id,
                occurrence.status,
                occurrence.error,
                occurrence.result_json,
            ],
        )?;
        if changed == 1 {
            occurrence.status = status.into();
            occurrence.error = error;
            occurrence.result = Some(result);
            occurrence.result_json = result_json;
            if let Some(notification_status) = notification_status.filter(|_| should_notify) {
                dispatch_terminal_notification(
                    occurrence.id.clone(),
                    occurrence.mission_id.clone(),
                    notification_status,
                );
            }
            return Ok(occurrence);
        }

        let current = OccurrenceStore::get(connection, &occurrence.id)?
            .ok_or("scheduled occurrence no longer exists")?;
        if current.cursor != occurrence.cursor
            || current.schedule_id != occurrence.schedule_id
            || current.mission_id != occurrence.mission_id
        {
            return Ok(current);
        }
        occurrence = current;
    }
    // Under sustained contention the next scheduler tick can retry using the
    // latest committed row.
    Ok(occurrence)
}

#[derive(Debug)]
struct CompletionPublicationPending(String);

impl std::fmt::Display for CompletionPublicationPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for CompletionPublicationPending {}

fn completion_publication_lease_busy(reason: &str) -> bool {
    reason.starts_with("workspace is already leased for write by ")
        || reason == "runtime lease is already held by another invocation"
}

fn validate_completion_occurrence_binding(
    prepared: &Value,
    mission: &crate::mission::MissionView,
    occurrence_id: &str,
    project_id: &str,
) -> Result<(), Box<dyn Error>> {
    if prepared["result"]
        .get("occurrence_id")
        .and_then(Value::as_str)
        != Some(occurrence_id)
        || prepared["result"].get("mission_id").and_then(Value::as_str)
            != Some(mission.mission_id.as_str())
        || prepared["checkpoint"]
            .get("project_id")
            .and_then(Value::as_str)
            != Some(project_id)
        || prepared["result"]["checkpoint"]
            .get("project_id")
            .and_then(Value::as_str)
            != Some(project_id)
    {
        return Err("冻结的结果准备证据与触发记录、Mission 或项目绑定不一致".into());
    }
    Ok(())
}

pub(super) fn recover_completed_result(
    missions: &MissionStore,
    mission: &crate::mission::MissionView,
    occurrence_id: &str,
) -> Result<Value, Box<dyn Error>> {
    let prepared = missions
        .scheduled_completion_preparation(&mission.mission_id)?
        .ok_or("缺少最终验证事务冻结的结果准备证据，请人工核对后接管")?;
    let project_id = project_id_for_occurrence(occurrence_id, &mission.mission_id)?;
    if crate::mission::completion::is_read_only_scheduled(mission) {
        if prepared["result"]["occurrence_id"] != occurrence_id
            || prepared["result"]["project_id"] != project_id
        {
            return Err(
                "scheduled read-only result is bound to another occurrence or project".into(),
            );
        }
        let proof = missions.require_confirmed_draft_workspace(mission)?;
        crate::mission::completion::validate_read_only_preparation(
            mission,
            proof.as_ref(),
            &prepared,
        )?;
        return Ok(prepared["result"].clone());
    }
    validate_completion_occurrence_binding(&prepared, mission, occurrence_id, &project_id)?;
    crate::mission::completion::validate_preparation(mission, &prepared)?;
    let lease = match crate::workspace_lease::RuntimeLeaseGuard::acquire(
        Path::new(&mission.workspace.root),
        &format!("scheduled-completion:{}", mission.mission_id),
        120,
    ) {
        Ok(lease) => lease,
        Err(error) if completion_publication_lease_busy(&error.to_string()) => {
            return Err(Box::new(CompletionPublicationPending(error.to_string())));
        }
        Err(error) => return Err(error),
    };
    let published = crate::mission::completion::publish(mission, &prepared, lease.lease_id())?;
    if published.get("schema_version").and_then(Value::as_str)
        != Some("scheduled_mission_result.v1")
        || published.get("occurrence_id").and_then(Value::as_str) != Some(occurrence_id)
        || published.get("mission_id").and_then(Value::as_str) != Some(mission.mission_id.as_str())
    {
        return Err("恢复发布的结果身份与触发记录不一致".into());
    }
    Ok(published)
}

pub(super) fn history(id: &str, before: Option<i64>) -> Result<Value, Box<dyn Error>> {
    let store = OccurrenceStore::default();
    if !store.path.is_file() {
        return Ok(json!({"occurrences": []}));
    }
    let connection = store.open_read_only()?;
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
                    "acceptance_criteria":["通过检查"],"approval_policy":"human_confirm",
                    "execution_mode":"native_tools","permission_mode":"workspace_write"}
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
    fn read_only_occurrence_freezes_verified_result_and_reconciles_once() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let _catalog =
            crate::session_service::runtime::codex_models::test_support::Environment::new(
                &env.root.join("native-catalog-fixture"),
            );
        let source = env.root.join("workspace");
        std::fs::write(source.join("fixture.txt"), "unchanged\n").unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["add", "fixture.txt"],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "baseline",
            ],
        ] {
            assert!(crate::runtime::process::hidden_command("git")
                .current_dir(&source)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let mut schedule = env.schedule();
        schedule.input["permission_mode"] = json!("read_only");
        let occurrence = enqueue_automatic(&schedule, 1_020, 1_020).unwrap();
        dispatch(occurrence.clone()).unwrap();
        let connection = OccurrenceStore::default().open().unwrap();
        let linked = OccurrenceStore::get(&connection, &occurrence.id)
            .unwrap()
            .unwrap();
        let store = MissionStore::open_default().unwrap();
        let id = linked.mission_id.as_str();
        let model = "cli:codex:fixture";
        let roles = ["implementer", "reviewer"].map(|role_id| {
            json!({
                "role_id":role_id,"executor":"personal.codex","label":role_id,
                "expert_selection":"generic","model":model,"service_id":"",
            })
        });
        let assignment = serde_json::from_value(json!({
            "roles": roles,
            "task_roles":[],"applied_by":"fixture","recommended":false
        }))
        .unwrap();
        store.assign_roles(id, &assignment).unwrap();
        let prepared =
            crate::mission::draft_workspace::prepare(id, 0, "prepare-read-only").unwrap();
        let plan = serde_json::from_value(json!({
            "summary":"Check project inputs","required_acceptance":["通过检查"],
            "budget":{"max_rounds":4,"max_minutes":10,"max_repair_attempts":1},
            "tasks":[{"id":"check","title":"Check","objective":"Inspect fixture.txt",
                "read_paths":["fixture.txt"],"write_paths":[],"required_checks":["git diff --check"],
                "acceptance_criteria":["Report fixture contents"],"execution":{
                    "role_id":"implementer","executor":"personal.codex","model":model}}],
        })).unwrap();
        let mission = store.propose_plan(id, &plan).unwrap();
        let tasks = ["check".to_string()];
        assert!(store
            .confirm_plan(
                id,
                &mission.plan_sha256,
                &tasks,
                &["fixture.txt".into()],
                &[],
                &[],
                "fixture"
            )
            .is_err());
        store
            .confirm_plan(id, &mission.plan_sha256, &tasks, &[], &[], &[], "fixture")
            .unwrap();
        store
            .begin_task_attempt_in_workspace(
                id,
                "check",
                "fixture-check",
                Some(&prepared.workspace.root),
            )
            .unwrap();
        store
            .await_task_verification(id, "check", "fixture-check", "observed")
            .unwrap();
        store
            .begin_verification_attempt(id, "check", "fixture-review")
            .unwrap();
        let path = Path::new(&prepared.workspace.root);
        let check =
            crate::scheduler::candidate::run_diff_check(path, Duration::from_secs(20), &|| {
                Ok(false)
            })
            .unwrap();
        assert_eq!(check.exit_code, 0);
        let event = store
            .append_event(
                id,
                "host_verification_checked",
                "check",
                "fixture review",
                json!({
                    "passed":true,"plan_sha256":mission.plan_sha256,
                    "implementation_run_id":"fixture-check","verification_run_id":"fixture-review",
                    "checks":[check],
                }),
            )
            .unwrap();
        let references = vec![
            format!("mission-event:{}", event.event_id),
            "local-run:fixture-review".into(),
        ];
        let finish = || {
            store.record_verification_result(
                id,
                "check",
                "fixture-check",
                "fixture-review",
                true,
                &references,
                "",
            )
        };
        let candidate_file = path.join("fixture.txt");
        let original = std::fs::read(&candidate_file).unwrap();
        std::fs::write(&candidate_file, "unexpected change\n").unwrap();
        assert!(finish().is_err());
        assert!(store
            .scheduled_completion_preparation(id)
            .unwrap()
            .is_none());
        std::fs::write(&candidate_file, original).unwrap();
        let completed = finish().unwrap();
        assert_eq!(completed.status, MissionStatus::Completed);
        assert_eq!(finish().unwrap(), completed);
        let frozen = store.scheduled_completion_preparation(id).unwrap().unwrap();
        assert!(frozen.get("checkpoint").is_none());
        let published = reconcile_mission(&connection, linked).unwrap();
        let repeated = reconcile_mission(&connection, published.clone()).unwrap();
        let result = repeated.result.unwrap();
        assert_eq!(result["scheduled_result"], frozen["result"]);
        assert_eq!(
            result["scheduled_result"]["schema_version"],
            crate::mission::completion::READ_ONLY_RESULT_SCHEMA
        );
        assert_eq!(
            result["scheduled_result"]["checks"][0]["verification_run_id"],
            "fixture-review"
        );
        assert_eq!(
            std::fs::read_to_string(source.join("fixture.txt")).unwrap(),
            "unchanged\n"
        );
    }

    #[test]
    fn weixin_notice_scan_keeps_valid_publication_after_invalid_rows() {
        let env = Environment::new();
        let mut schedule = env.schedule();
        let instance = "weixin-fixture";
        schedule.input["result_notification"] = json!("personal_weixin");
        schedule.input["result_notification_route"] = json!({
            "instance_id": instance, "generation": 2,
            "revision": "cafebabe-cafe-4abe-8afe-000000000001",
        });
        super::super::save(std::slice::from_ref(&schedule)).unwrap();
        let target = serde_json::to_value(FrozenTarget::new(&schedule)).unwrap();
        let fingerprint = notice::snapshot(&schedule).unwrap();
        let mut publication = super::super::result_refs::tests::result();
        publication["personal_weixin_notification"] =
            personal_weixin_publication(&publication, "occurrence", "mission").unwrap();
        let publication = publication.to_string();
        let mut invalid_scope = target.clone();
        invalid_scope["input"]["result_notification_route"]
            .as_object_mut()
            .unwrap()
            .remove("revision");

        let db = OccurrenceStore::default().open().unwrap();
        for (id, frozen, result) in [
            ("invalid-target-json", "{".to_owned(), publication.clone()),
            ("invalid-result-json", target.to_string(), "{".to_owned()),
            (
                "invalid-scope",
                invalid_scope.to_string(),
                publication.clone(),
            ),
            ("occurrence", target.to_string(), publication),
        ] {
            // A legacy manual row can predate or bypass the automatic notice index.
            let trigger = if id == "invalid-target-json" {
                "manual"
            } else {
                "automatic"
            };
            db.execute(
                "INSERT INTO scheduled_mission
                   (id,schedule_id,trigger,recorded_at,status,frozen_target,mission_id,result_json)
                 VALUES(?1,?2,?3,1,'completed',?4,'mission',?5)",
                params![id, schedule.id, trigger, frozen, result],
            )
            .unwrap();
            db.execute(
                "INSERT INTO scheduled_mission_notice
                   (occurrence_id,mission_id,terminal_event_id,schedule_snapshot,notice_id,
                    provider_id,reason,observed_at)
                 VALUES(?1,'mission','terminal',?2,?1,'weixin','fixture',2)",
                params![id, fingerprint],
            )
            .unwrap();
        }

        let page = weixin_notices(instance, 2, 0).unwrap();
        assert_eq!(page.len(), 2);
        assert!(page[0].1.is_none());
        let (cursor, valid) = &page[1];
        let valid = valid.as_ref().unwrap();
        assert_eq!(valid.occurrence_id, "occurrence");
        assert_eq!(valid.mission_id, "mission");
        assert_eq!(valid.notice_id, "occurrence");
        assert!(!valid.read_only);
        assert!(weixin_notices(instance, 2, *cursor).unwrap().is_empty());
        assert!(weixin_notices(instance, 3, 0).unwrap().is_empty());
        assert!(weixin_notice("invalid-target-json").unwrap().is_none());
        assert!(weixin_notice("invalid-scope").unwrap().is_none());
        assert!(weixin_notice("occurrence").unwrap().is_some());

        schedule.input["permission_mode"] = json!("read_only");
        super::super::save(std::slice::from_ref(&schedule)).unwrap();
        let target = FrozenTarget::new(&schedule);
        let mut publication = super::super::result_refs::tests::read_only_result();
        publication["personal_weixin_notification"] =
            personal_weixin_publication(&publication, "occurrence", "mission").unwrap();
        db.execute(
            "UPDATE scheduled_mission SET frozen_target=?1,result_json=?2 WHERE id='occurrence'",
            params![
                serde_json::to_string(&target).unwrap(),
                publication.to_string()
            ],
        )
        .unwrap();
        db.execute(
            "UPDATE scheduled_mission_notice SET schedule_snapshot=?1 WHERE occurrence_id='occurrence'",
            [notice::snapshot(&schedule).unwrap()],
        )
        .unwrap();
        assert!(weixin_notice("occurrence").unwrap().unwrap().read_only);
        let page = weixin_notices(instance, 2, 0).unwrap();
        assert!(page.last().unwrap().1.as_ref().unwrap().read_only);
        publication["personal_weixin_notification"]["notification_id"] = json!("other-occurrence");
        db.execute(
            "UPDATE scheduled_mission SET result_json=?1 WHERE id='occurrence'",
            [publication.to_string()],
        )
        .unwrap();
        assert!(weixin_notice("occurrence").unwrap().is_none());
        assert!(weixin_notices(instance, 2, 0)
            .unwrap()
            .last()
            .unwrap()
            .1
            .is_none());
    }

    fn file_snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        fn collect(root: &Path, current: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in std::fs::read_dir(current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(root, &path, files);
                } else {
                    files.push((
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        std::fs::read(path).unwrap(),
                    ));
                }
            }
        }
        let mut files = Vec::new();
        collect(root, root, &mut files);
        files.sort_by(|left, right| left.0.cmp(&right.0));
        files
    }

    #[test]
    fn schedule_list_projects_empty_and_legacy_stores_without_writing() {
        let _lock = crate::store::paths::test_env_lock();
        for legacy in [false, true] {
            let env = Environment::new();
            if legacy {
                std::fs::write(
                    super::super::legacy_store_path(),
                    serde_json::to_vec(&json!([{
                        "id":"legacy-plan", "workflow_id":"example-workflow", "cron":"* * * * *",
                        "enabled":false
                    }]))
                    .unwrap(),
                )
                .unwrap();
            }
            let before = file_snapshot(&env.root);
            let page = super::super::list(1021).unwrap();
            assert_eq!(
                page["schedules"].as_array().unwrap().len(),
                if legacy { 1 } else { 0 }
            );
            if legacy {
                assert!(!page["schedules"][0]["next_run_at"]
                    .as_str()
                    .unwrap()
                    .is_empty());
            }
            assert_eq!(file_snapshot(&env.root), before);
            assert!(!super::super::store_path().exists());
        }
    }

    #[test]
    fn schedule_queries_do_not_recover_or_notify_a_terminal_occurrence() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let mut schedule = env.schedule();
        schedule.next_run_at.clear();
        super::super::save(&[schedule.clone()]).unwrap();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "readonly-terminal", 1021).unwrap();
        let saved = json!({"terminal_notification":{
            "status":"candidate_ready", "state":"pending", "recorded_at":1021
        }});
        {
            let connection = OccurrenceStore::default().open().unwrap();
            connection.execute(
                "UPDATE scheduled_mission SET status='completed', mission_id='missing-mission', result_json=?2 WHERE id=?1",
                params![queued.id, serde_json::to_string(&saved).unwrap()],
            ).unwrap();
        }
        let before = file_snapshot(&env.root);
        let row = latest(&schedule.id).unwrap().unwrap();
        assert_eq!(row.status, "completed");
        assert_eq!(row.result, Some(saved.clone()));
        let page = history(&schedule.id, None).unwrap();
        assert_eq!(page["occurrences"][0]["result"], saved);
        let list = super::super::list(1021).unwrap();
        assert_eq!(list["schedules"][0]["last_status"], "completed");
        assert!(!list["schedules"][0]["next_run_at"]
            .as_str()
            .unwrap()
            .is_empty());
        assert_eq!(file_snapshot(&env.root), before);
        assert!(!env.root.join("mission-runs.sqlite3").exists());
        assert!(!super::super::authorization::store_path().exists());
        assert!(!env.root.join("workspace/.himind/checkpoints").exists());
    }

    #[test]
    fn schedule_history_keeps_legacy_projection_stores_unchanged() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "readonly-legacy", 1021).unwrap();
        OccurrenceStore::default()
            .open()
            .unwrap()
            .execute(
                "UPDATE scheduled_mission SET mission_id='legacy-mission' WHERE id=?1",
                [&queued.id],
            )
            .unwrap();
        let mission_path = env.root.join("mission-runs.sqlite3");
        let authorization_path = super::super::authorization::store_path();
        Connection::open(&mission_path)
            .unwrap()
            .execute_batch("CREATE TABLE mission_runs(legacy_id TEXT PRIMARY KEY);")
            .unwrap();
        Connection::open(&authorization_path)
            .unwrap()
            .execute_batch("CREATE TABLE schedule_candidate_bindings(legacy_id TEXT PRIMARY KEY);")
            .unwrap();
        let before = file_snapshot(&env.root);
        let page = history(&schedule.id, None).unwrap();
        assert_eq!(page["occurrences"][0]["mission_unavailable"], true);
        assert_eq!(page["occurrences"][0]["candidate_unavailable"], true);
        assert_eq!(file_snapshot(&env.root), before);
        let mission =
            Connection::open_with_flags(&mission_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            mission
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
        let authorization =
            Connection::open_with_flags(&authorization_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        assert_eq!(
            authorization
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
    }

    #[test]
    fn host_tick_recovers_terminal_projection_without_a_runnable_schedule() {
        let _lock = crate::store::paths::test_env_lock();
        for mode in ["disabled", "empty", "missing", "corrupt"] {
            let env = Environment::new();
            let mut schedule = env.schedule();
            let queued =
                enqueue_manual(&[schedule.clone()], &schedule.id, "tick-recovery", 1021).unwrap();
            let receipt = dispatch(queued).unwrap();
            let id = receipt["occurrence"]["id"].as_str().unwrap();
            let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
            Connection::open(env.root.join("mission-runs.sqlite3"))
                .unwrap()
                .execute(
                    "UPDATE mission_runs SET status='completed' WHERE mission_id=?1",
                    [mission_id],
                )
                .unwrap();
            let saved = json!({"terminal_notification":{
                "status":"needs_attention", "state":"handed_off", "handed_off_at":1022
            }});
            let connection = OccurrenceStore::default().open().unwrap();
            connection
                .execute(
                    "UPDATE scheduled_mission SET status='completed', result_json=?2 WHERE id=?1",
                    params![id, serde_json::to_string(&saved).unwrap()],
                )
                .unwrap();
            match mode {
                "disabled" => {
                    schedule.enabled = false;
                    super::super::save(&[schedule]).unwrap();
                }
                "empty" => super::super::save(&[]).unwrap(),
                "missing" => std::fs::remove_file(super::super::store_path()).unwrap(),
                "corrupt" => std::fs::write(super::super::store_path(), b"not valid json").unwrap(),
                _ => unreachable!(),
            }
            let gateway = crate::capability::service::CapabilityGateway::new(
                crate::Options::from_env(),
                std::sync::Arc::new(std::sync::Mutex::new(
                    crate::store::types::LocalWorkerStatus::default(),
                )),
            );
            let tick = super::super::run_due(gateway, 1021);
            assert_eq!(tick.is_err(), mode == "corrupt", "{mode}");
            if let Ok(tick) = tick {
                assert!(tick["fired"].as_array().unwrap().is_empty(), "{mode}");
            }
            let recovered = OccurrenceStore::get(&connection, id).unwrap().unwrap();
            assert_eq!(recovered.status, "completed", "{mode}");
            assert!(recovered.error.contains("结果尚未发布"), "{mode}");
            assert_eq!(
                recovered.result.as_ref().unwrap()["completion_publication"]["state"],
                "needs_attention",
                "{mode}"
            );
            assert_eq!(
                recovered.result.as_ref().unwrap()["terminal_notification"],
                saved["terminal_notification"],
                "{mode}"
            );
            assert!(!env.root.join("workspace/.himind/checkpoints").exists());
        }
    }

    fn pending_notification_fixture(request_id: &str) -> (Environment, Connection, String, String) {
        let env = Environment::new();
        let schedule = env.schedule();
        let queued = enqueue_manual(&[schedule.clone()], &schedule.id, request_id, 1021).unwrap();
        let connection = OccurrenceStore::default().open().unwrap();
        let mission_id = format!("notification-mission-{request_id}");
        let result = json!({
            "scheduled_result":{"checkpoint":"frozen-checkpoint"},
            "terminal_notification":{"status":"candidate_ready", "state":"pending", "recorded_at":1021}
        });
        connection.execute(
            "UPDATE scheduled_mission SET status='completed', mission_id=?2, result_json=?3 WHERE id=?1",
            params![queued.id, mission_id, serde_json::to_string_pretty(&result).unwrap()],
        ).unwrap();
        (env, connection, queued.id, mission_id)
    }

    #[test]
    fn notification_send_observes_committed_claim_and_cannot_send_twice() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, connection, id, mission_id) = pending_notification_fixture("send-after-claim");
        let mut sends = 0;
        assert!(dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| {
                let committed =
                    OccurrenceStore::get(&OccurrenceStore::default().open().unwrap(), &id)
                        .unwrap()
                        .unwrap()
                        .result
                        .unwrap();
                assert_eq!(committed["terminal_notification"]["state"], "dispatching");
                let attempt_id = committed["terminal_notification"]["attempt_id"]
                    .as_str()
                    .unwrap();
                assert_eq!(
                    committed["terminal_notification_attempts"][attempt_id]["state"],
                    "dispatching"
                );
                assert_eq!(committed["terminal_notification"]["recorded_at"], 1021);
                sends += 1;
                (1, 0)
            },
        )
        .unwrap());
        assert_eq!(sends, 1);
        assert!(!dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| panic!("must not send twice"),
        )
        .unwrap());
        let result = OccurrenceStore::get(&connection, &id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(result["terminal_notification"]["state"], "handed_off");
        assert_eq!(result["terminal_notification"]["channels_delivered"], 1);
    }

    #[test]
    fn explicit_personal_weixin_route_does_not_claim_a_global_notification() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, connection, id, mission_id) = pending_notification_fixture("private-route");
        connection.execute(
            "UPDATE scheduled_mission
             SET frozen_target=json_set(frozen_target,'$.input.result_notification','personal_weixin')
             WHERE id=?1",
            [&id],
        ).unwrap();
        assert!(!dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| panic!("personal Weixin subscription must not use the global dispatcher"),
        )
        .unwrap());
        let result = OccurrenceStore::get(&connection, &id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        assert!(result.get("terminal_notification_attempts").is_none());
    }

    #[test]
    fn notification_lost_receipt_keeps_uncertain_attempt_without_automatic_resend() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, connection, id, mission_id) = pending_notification_fixture("lost-receipt");
        let attempt = claim_terminal_notification(&connection, &id, &mission_id, "candidate_ready")
            .unwrap()
            .unwrap();
        // Simulate losing the process after its one send and before recording
        // the receipt. A durable claim alone cannot tell whether it was sent.
        drop(attempt);
        assert!(!dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| panic!("uncertain send must not replay"),
        )
        .unwrap());
        let previous = OccurrenceStore::get(&connection, &id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        let mut projected = json!({});
        assert!(!apply_terminal_notification(
            &mut projected,
            Some(&previous),
            Some("candidate_ready"),
            9000
        ));
        assert_eq!(
            projected["terminal_notification"],
            previous["terminal_notification"]
        );
        assert_eq!(projected["terminal_notification"]["state"], "dispatching");
    }

    #[test]
    fn notification_failure_is_recorded_for_reconciliation_and_never_resent() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, connection, id, mission_id) = pending_notification_fixture("channel-failure");
        assert!(dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| (1, 1),
        )
        .unwrap());
        let result = OccurrenceStore::get(&connection, &id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        let receipt = &result["terminal_notification"];
        assert_eq!(receipt["state"], "uncertain");
        assert_eq!(receipt["channels_delivered"], 1);
        assert_eq!(receipt["channels_failed"], 1);
        assert!(receipt.get("handed_off_at").is_none());
        let attempt_id = receipt["attempt_id"].as_str().unwrap();
        assert_eq!(
            &result["terminal_notification_attempts"][attempt_id],
            receipt
        );
        assert!(!dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| panic!("an uncertain notification cannot be sent again"),
        )
        .unwrap());
    }

    #[test]
    fn notification_receipt_cas_retry_merges_concurrent_evidence_without_resend() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, connection, id, mission_id) = pending_notification_fixture("receipt-cas-race");
        connection.execute_batch(
            "CREATE TRIGGER notification_receipt_race BEFORE UPDATE OF result_json ON scheduled_mission
             WHEN json_extract(NEW.result_json,'$.terminal_notification.state')='handed_off'
                  AND json_extract(OLD.result_json,'$.receipt_race') IS NULL
             BEGIN
                 UPDATE scheduled_mission SET result_json=json_set(OLD.result_json,
                     '$.receipt_race','concurrent-evidence-kept') WHERE id=OLD.id;
                 SELECT RAISE(IGNORE);
             END;",
        ).unwrap();
        let mut sends = 0;
        assert!(dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| {
                sends += 1;
                (1, 0)
            },
        )
        .unwrap());
        assert_eq!(sends, 1);
        let result = OccurrenceStore::get(&connection, &id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(result["receipt_race"], "concurrent-evidence-kept");
        assert_eq!(
            result["scheduled_result"]["checkpoint"],
            "frozen-checkpoint"
        );
        assert_eq!(result["terminal_notification"]["state"], "handed_off");
        let attempt_id = result["terminal_notification"]["attempt_id"]
            .as_str()
            .unwrap();
        assert_eq!(
            result["terminal_notification_attempts"][attempt_id]["state"],
            "handed_off"
        );
        assert!(!dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| panic!("receipt CAS must not resend"),
        )
        .unwrap());
    }

    #[test]
    fn notification_receipt_finishes_only_its_attempt_after_new_status_is_projected() {
        let _lock = crate::store::paths::test_env_lock();
        let (_env, connection, id, mission_id) = pending_notification_fixture("receipt-new-status");
        assert!(dispatch_terminal_notification_with(
            &connection,
            &id,
            &mission_id,
            "candidate_ready",
            |_| {
                let concurrent = OccurrenceStore::default().open().unwrap();
                let mut result = OccurrenceStore::get(&concurrent, &id)
                    .unwrap()
                    .unwrap()
                    .result
                    .unwrap();
                result["terminal_notification"] = json!({
                    "status":"needs_attention", "state":"pending", "recorded_at":2042
                });
                result["external_evidence"] = json!("artifact://concurrent-result");
                concurrent
                    .execute(
                        "UPDATE scheduled_mission SET result_json=?2 WHERE id=?1",
                        params![id, serde_json::to_string_pretty(&result).unwrap()],
                    )
                    .unwrap();
                (1, 0)
            },
        )
        .unwrap());
        let result = OccurrenceStore::get(&connection, &id)
            .unwrap()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(result["terminal_notification"]["status"], "needs_attention");
        assert_eq!(result["terminal_notification"]["state"], "pending");
        assert_eq!(result["external_evidence"], "artifact://concurrent-result");
        let attempts = result["terminal_notification_attempts"]
            .as_object()
            .unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts.values().next().unwrap()["state"], "handed_off");
    }

    #[test]
    fn pending_notification_identity_is_stable_and_uncertain_states_do_not_replay() {
        for (state, should_dispatch) in [
            ("pending", true),
            ("dispatching", false),
            ("uncertain", false),
        ] {
            let previous = json!({"terminal_notification":{
                "status":"candidate_ready", "state":state, "recorded_at":1021, "attempt_id":"stable-attempt"
            }});
            let mut result = json!({});
            assert_eq!(
                apply_terminal_notification(
                    &mut result,
                    Some(&previous),
                    Some("candidate_ready"),
                    9000
                ),
                should_dispatch
            );
            assert_eq!(
                result["terminal_notification"],
                previous["terminal_notification"]
            );
        }
    }

    #[test]
    fn completion_publication_only_retries_known_write_lease_contention() {
        assert!(completion_publication_lease_busy(
            "workspace is already leased for write by himind-runtime: lease-verifier"
        ));
        assert!(completion_publication_lease_busy(
            "runtime lease is already held by another invocation"
        ));
        for failure in [
            "workspace identity mismatch",
            "invalid checkpoint",
            "Permission denied",
            "workspace lease has expired: stale",
        ] {
            assert!(!completion_publication_lease_busy(failure));
        }
        let retry: Box<dyn Error> = Box::new(CompletionPublicationPending(
            "verifier still owns lease".into(),
        ));
        assert!(retry
            .downcast_ref::<CompletionPublicationPending>()
            .is_some());
    }

    #[test]
    fn completion_binding_is_checked_before_checkpoint_publication() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let receipt = dispatch(
            enqueue_manual(
                &[schedule.clone()],
                &schedule.id,
                "completion-binding",
                1021,
            )
            .unwrap(),
        )
        .unwrap();
        let id = receipt["occurrence"]["id"].as_str().unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        let mission = MissionStore::open_default()
            .unwrap()
            .get(mission_id)
            .unwrap();
        let prepared = json!({"checkpoint":{"project_id":"project"}, "result":{
            "occurrence_id":id, "mission_id":mission_id, "checkpoint":{"project_id":"project"}
        }});
        assert!(validate_completion_occurrence_binding(&prepared, &mission, id, "project").is_ok());
        assert!(validate_completion_occurrence_binding(
            &prepared,
            &mission,
            "another-occurrence",
            "project"
        )
        .is_err());
        assert!(
            validate_completion_occurrence_binding(&prepared, &mission, id, "another-project")
                .is_err()
        );
        let mut wrong_mission = prepared;
        wrong_mission["result"]["mission_id"] = json!("another-mission");
        assert!(
            validate_completion_occurrence_binding(&wrong_mission, &mission, id, "project")
                .is_err()
        );
        assert!(!env.root.join("workspace/.himind/checkpoints").exists());
    }

    #[test]
    fn tracked_completed_publication_recovers_across_processes_and_leases_exactly_once() {
        let _lock = crate::store::paths::test_env_lock();
        for file_published_before_crash in [false, true] {
            let env = Environment::new();
            let root = env.root.join("workspace");
            std::fs::create_dir_all(root.join("frontend/src")).unwrap();
            let git = |args: &[&str]| {
                let output = crate::runtime::process::hidden_command("git")
                    .arg("-C")
                    .arg(&root)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            git(&["init", "--quiet"]);
            git(&["config", "core.autocrlf", "false"]);
            git(&["config", "user.email", "test@example.com"]);
            git(&["config", "user.name", "Test"]);
            std::fs::write(root.join("frontend/src/app.js"), "initial\n").unwrap();
            git(&["add", "."]);
            git(&[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ]);

            let schedule = env.schedule();
            let request_id = if file_published_before_crash {
                "recover-after-file"
            } else {
                "recover-before-file"
            };
            let queued =
                enqueue_manual(&[schedule.clone()], &schedule.id, request_id, 1021).unwrap();
            let missions = MissionStore::open_default().unwrap();
            let created = missions
                .create(&crate::mission::MissionCreateInput {
                    title: "Scheduler completion publication fixture".into(),
                    objective: "Persist one verified task and recover its frozen result".into(),
                    workspace: MissionWorkspace {
                        execution_mode: String::new(),
                        root: root.to_string_lossy().into_owned(),
                        permission_mode: "workspace_write".into(),
                        adjustment_mode: MissionAdjustmentMode::ConfirmChanges,
                        read_scope: vec!["frontend".into()],
                        write_scope: vec!["frontend".into()],
                    },
                    acceptance_criteria: vec!["Frozen result is published exactly once".into()],
                })
                .unwrap();
            let id = &created.mission_id;
            let plan: crate::mission::MissionPlanProposal = serde_json::from_value(json!({
                "summary":"One independently verified fixture delivery",
                "tasks":[{
                    "id":"fix", "title":"Fixture delivery", "objective":"Exercise storage recovery",
                    "depends_on":[], "read_paths":["frontend"], "write_paths":["frontend/src"],
                    "acceptance_criteria":["Fixture verification passes"],
                    "required_checks":["npm test"],
                    "execution":{"executor":"himind.builtin", "role_id":"ui.implementer",
                        "service_id":"", "model":""},
                    "repair_of":""
                }],
                "required_acceptance":["One verified task"],
                "budget":{"max_rounds":8, "max_minutes":120, "max_repair_attempts":2}
            }))
            .unwrap();
            let planned = missions.propose_plan(id, &plan).unwrap();
            missions
                .confirm_plan(
                    id,
                    &planned.plan_sha256,
                    &["fix".into()],
                    &["frontend/src".into()],
                    &[],
                    &[],
                    "test-user",
                )
                .unwrap();
            missions
                .begin_task_attempt(id, "fix", "fixture-impl")
                .unwrap();
            missions
                .await_task_verification(id, "fix", "fixture-impl", "ready")
                .unwrap();
            missions
                .begin_verification_attempt(id, "fix", "fixture-review")
                .unwrap();
            let event = missions.append_event(
                id, "host_verification_checked", "fix", "isolated fixture evidence",
                json!({"passed":true, "plan_sha256":planned.plan_sha256,
                    "implementation_run_id":"fixture-impl", "verification_run_id":"fixture-review"}),
            ).unwrap();
            let evidence = vec![
                format!("mission-event:{}", event.event_id),
                "local-run:fixture-review".into(),
            ];
            let original_lease = crate::workspace_lease::RuntimeLeaseGuard::acquire(
                &root,
                "scheduled-completion-original-owner",
                120,
            )
            .unwrap();
            let original_lease_id = original_lease.lease_id().to_string();
            let checkpoint = crate::development_checkpoint::prepare(&json!({
                "workspace_root":root, "project_id":"project", "tests":["npm test"],
                "created_by":{"client":"scheduler", "session_id":id, "lease_id":original_lease_id}
            }))
            .unwrap();
            // Persist the state an earlier host would already have committed
            // before crashing. Fresh scheduled verification now requires a
            // prepared workspace and is exercised by its own integration test.
            missions
                .record_verification_result(
                    id,
                    "fix",
                    "fixture-impl",
                    "fixture-review",
                    true,
                    &evidence,
                    "",
                )
                .unwrap();
            let history = Connection::open(env.root.join("mission-runs.sqlite3")).unwrap();
            history
                .execute(
                    "UPDATE mission_runs SET handoff_json=?2 WHERE mission_id=?1",
                    params![
                        id,
                        json!({
                            "idempotency_key":queued.id,"source_client":"scheduler",
                            "source_reference":queued.id,"request_sha256":"0".repeat(64),
                            "received_at":"2026-11-21T00:00:00Z",
                        })
                        .to_string()
                    ],
                )
                .unwrap();
            let completed = missions.get(id).unwrap();
            assert_eq!(completed.status, MissionStatus::Completed);
            assert_eq!(completed.tasks.len(), 1);
            assert_eq!(
                completed.tasks[0].status,
                crate::mission::TaskStatus::Completed
            );
            assert_eq!(completed.tasks[0].verification_passed, Some(true));
            let prepared = crate::mission::completion::prepare(&completed, &checkpoint).unwrap();
            assert!(prepared["checkpoint"]["artifacts"]
                .as_array()
                .unwrap()
                .is_empty());
            missions
                .append_event(
                    id,
                    "scheduled_completion_prepared",
                    "",
                    "historical frozen result fixture",
                    prepared.clone(),
                )
                .unwrap();
            assert!(!root.join(".himind/checkpoints").exists());

            let original_file = if file_published_before_crash {
                let result = crate::mission::completion::publish(
                    &completed,
                    &prepared,
                    original_lease.lease_id(),
                )
                .unwrap();
                Some(std::fs::read(result["artifacts"][0]["uri"].as_str().unwrap()).unwrap())
            } else {
                None
            };
            let occurrences = OccurrenceStore::default().open().unwrap();
            // Suppress unrelated real notification transport. Its state machine has
            // dedicated no-real-send tests; this test targets result publication.
            let stale_projection = json!({"terminal_notification":{
                "status":"candidate_ready", "state":"handed_off", "handed_off_at":1022
            }});
            occurrences.execute(
                "UPDATE scheduled_mission SET status='completed',mission_id=?2,result_json=?3 WHERE id=?1",
                params![queued.id, id, serde_json::to_string_pretty(&stale_projection).unwrap()],
            ).unwrap();
            assert!(OccurrenceStore::get(&occurrences, &queued.id)
                .unwrap()
                .unwrap()
                .result
                .unwrap()
                .get("scheduled_result")
                .is_none());
            drop(original_lease);
            assert!(
                crate::workspace_lease::validate_active(&original_lease_id, &root, "write")
                    .is_err()
            );

            let child = crate::runtime::process::hidden_command(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "scheduler::scheduled_mission::tests::restart_completion_publication_child",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("HIMIND_COMPLETION_RESTART_FIXTURE", "publish")
                .env("HIMIND_COMPLETION_OCCURRENCE_ID", &queued.id)
                .env("HIMIND_COMPLETION_MISSION_ID", id)
                .env("HIMIND_COMPLETION_ORIGINAL_LEASE_ID", &original_lease_id)
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );

            let item = OccurrenceStore::get(&occurrences, &queued.id)
                .unwrap()
                .unwrap();
            let result = &item.result.as_ref().unwrap()["scheduled_result"];
            assert_eq!(
                result["checkpoint"],
                serde_json::to_value(&checkpoint).unwrap()
            );
            assert_eq!(
                result["checkpoint"]["created_by"]["lease_id"],
                original_lease_id
            );
            let path = result["artifacts"][0]["uri"].as_str().unwrap();
            if let Some(original_file) = original_file {
                assert_eq!(std::fs::read(path).unwrap(), original_file);
            }
            assert_eq!(
                missions.scheduled_completion_preparation(id).unwrap(),
                Some(prepared)
            );
            assert_eq!(
                missions
                    .snapshot(id, 0)
                    .unwrap()
                    .events
                    .iter()
                    .filter(|e| e.event_type == "scheduled_completion_prepared")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn restart_completion_publication_child() {
        if std::env::var("HIMIND_COMPLETION_RESTART_FIXTURE").as_deref() != Ok("publish") {
            return;
        }
        let id = std::env::var("HIMIND_COMPLETION_OCCURRENCE_ID").unwrap();
        let mission_id = std::env::var("HIMIND_COMPLETION_MISSION_ID").unwrap();
        let original_lease_id = std::env::var("HIMIND_COMPLETION_ORIGINAL_LEASE_ID").unwrap();
        let missions = MissionStore::open_default().unwrap();
        let mission = missions.get(&mission_id).unwrap();
        let frozen = missions
            .scheduled_completion_preparation(&mission_id)
            .unwrap()
            .unwrap();
        assert_eq!(mission.status, MissionStatus::Completed);
        assert_eq!(mission.tasks.len(), 1);
        assert_eq!(mission.tasks[0].verification_passed, Some(true));
        assert!(crate::workspace_lease::validate_active(
            &original_lease_id,
            Path::new(&mission.workspace.root),
            "write",
        )
        .is_err());
        assert_eq!(reconcile_tracked().unwrap(), 1);
        let occurrences = OccurrenceStore::default().open().unwrap();
        let first = OccurrenceStore::get(&occurrences, &id).unwrap().unwrap();
        assert_eq!(first.status, "completed");
        let result = first.result.as_ref().unwrap();
        assert_eq!(result["completion_publication"]["state"], "published");
        assert_eq!(result["terminal_notification"]["state"], "handed_off");
        let published = &result["scheduled_result"];
        assert_eq!(published["schema_version"], "scheduled_mission_result.v1");
        assert_eq!(published["occurrence_id"], id);
        assert_eq!(published["mission_id"], mission_id);
        assert_eq!(published["checks"].as_array().unwrap().len(), 1);
        assert_eq!(published["checks"][0]["verification_passed"], true);
        assert_eq!(published["checkpoint"], frozen["checkpoint"]);
        assert_eq!(
            published["checkpoint"]["created_by"]["lease_id"],
            original_lease_id
        );
        let checkpoint_path = PathBuf::from(published["artifacts"][0]["uri"].as_str().unwrap());
        let original_bytes = std::fs::read(&checkpoint_path).unwrap();
        let files =
            std::fs::read_dir(Path::new(&mission.workspace.root).join(".himind/checkpoints"))
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .count();
        assert_eq!(files, 1);
        assert_eq!(reconcile_tracked().unwrap(), 0);
        let second = OccurrenceStore::get(&occurrences, &id).unwrap().unwrap();
        assert_eq!(second.result, first.result);
        assert_eq!(
            history(&first.schedule_id, None).unwrap()["occurrences"][0]["result"]
                ["scheduled_result"],
            *published
        );
        assert_eq!(
            latest(&first.schedule_id).unwrap().unwrap().result.unwrap()["scheduled_result"],
            *published
        );
        assert_eq!(std::fs::read(checkpoint_path).unwrap(), original_bytes);
        assert_eq!(
            missions
                .scheduled_completion_preparation(&mission_id)
                .unwrap(),
            Some(frozen)
        );
    }

    #[test]
    fn terminal_notification_preserves_result_and_marks_pending() {
        let previous = json!({
            "status": "completed",
            "scheduled_result": {"checkpoint": "artifact-1"}
        });
        let mut result = json!({
            "status": "completed",
            "scheduled_result": {"checkpoint": "artifact-1"}
        });
        assert!(apply_terminal_notification(
            &mut result,
            Some(&previous),
            Some("candidate_ready"),
            1000,
        ));
        assert_eq!(result["scheduled_result"]["checkpoint"], "artifact-1");
        assert_eq!(result["terminal_notification"]["status"], "candidate_ready");
        assert_eq!(result["terminal_notification"]["state"], "pending");
    }

    #[test]
    fn handed_off_terminal_notification_is_idempotent() {
        let previous = json!({
            "scheduled_result": {"checkpoint": "artifact-1"},
            "terminal_notification": {
                "status": "candidate_ready",
                "state": "handed_off",
                "handed_off_at": 1001
            }
        });
        let mut result = json!({
            "scheduled_result": {"checkpoint": "artifact-1"},
            "status": "completed"
        });
        assert!(!apply_terminal_notification(
            &mut result,
            Some(&previous),
            Some("candidate_ready"),
            2000,
        ));
        assert_eq!(result["status"], "completed");
        assert_eq!(result["scheduled_result"], previous["scheduled_result"]);
        assert_eq!(
            result["terminal_notification"],
            previous["terminal_notification"]
        );
    }

    #[test]
    fn pending_terminal_notification_is_superseded_when_status_is_not_terminal() {
        let previous = json!({
            "terminal_notification": {
                "status": "candidate_ready",
                "state": "pending"
            }
        });
        let mut result = json!({"status": "running"});
        assert!(!apply_terminal_notification(
            &mut result,
            Some(&previous),
            None,
            2000
        ));
        assert_eq!(result["terminal_notification"]["state"], "superseded");
        let superseded = result.clone();
        assert!(apply_terminal_notification(
            &mut result,
            Some(&superseded),
            Some("candidate_ready"),
            9000,
        ));
        assert_eq!(result["terminal_notification"]["state"], "pending");
        assert_eq!(result["terminal_notification"]["recorded_at"], 9000);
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
        assert_eq!(mission.workspace.write_scope, vec!["."]);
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
    fn read_queries_keep_committed_projection_until_host_tick() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "latest-refresh", 1021).unwrap();
        let receipt = dispatch(queued).unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();

        OccurrenceStore::default()
            .open()
            .unwrap()
            .execute(
                "UPDATE scheduled_mission SET status='running', error='旧错误', result_json='{}' WHERE id=?1",
                [&receipt["occurrence"]["id"].as_str().unwrap()],
            )
            .unwrap();

        let before = latest(&schedule.id).unwrap().unwrap();
        assert_eq!(before.status, "running");
        assert_eq!(before.error, "旧错误");
        let page = history(&schedule.id, None).unwrap();
        assert_eq!(page["occurrences"][0]["status"], "running");
        assert_eq!(page["occurrences"][0]["error"], "旧错误");
        assert_eq!(
            page["occurrences"][0]["mission_status"],
            "awaiting_assignment"
        );
        assert!(page["occurrences"][0]["mission_updated_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        assert!(before.result.is_none());
        let unchanged =
            OccurrenceStore::get(&OccurrenceStore::default().open().unwrap(), &before.id)
                .unwrap()
                .unwrap();
        assert_eq!(unchanged.result_json, before.result_json);
        assert_eq!(unchanged.status, "running");

        assert_eq!(reconcile_tracked().unwrap(), 1);
        let latest = latest(&schedule.id).unwrap().unwrap();
        assert_eq!(latest.status, "created");
        assert!(latest.error.is_empty());
        assert_eq!(latest.mission_id, mission_id);
        assert_eq!(
            latest.result.as_ref().unwrap()["status"],
            "awaiting_assignment"
        );
    }

    #[test]
    fn tracked_reconciliation_keeps_one_orphan_from_starving_later_missions() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let orphan =
            enqueue_manual(&[schedule.clone()], &schedule.id, "orphan-first", 1021).unwrap();
        let healthy =
            enqueue_manual(&[schedule.clone()], &schedule.id, "healthy-second", 1022).unwrap();
        let receipt = dispatch(healthy).unwrap();
        let healthy_id = receipt["occurrence"]["id"].as_str().unwrap();
        let connection = OccurrenceStore::default().open().unwrap();
        connection.execute(
            "UPDATE scheduled_mission SET status='completed',mission_id='missing-mission' WHERE id=?1",
            [&orphan.id],
        ).unwrap();
        connection.execute(
            "UPDATE scheduled_mission SET status='running',error='旧投影',result_json='{}' WHERE id=?1",
            [healthy_id],
        ).unwrap();
        let error = reconcile_tracked().unwrap_err().to_string();
        assert!(error.contains(&orphan.id), "{error}");
        assert!(error.contains("mission not found"), "{error}");
        assert!(error.contains("completed 1 occurrence(s)"), "{error}");
        let healthy = OccurrenceStore::get(&connection, healthy_id)
            .unwrap()
            .unwrap();
        assert_eq!(healthy.status, "created");
        assert!(healthy.error.is_empty());
        assert_eq!(
            healthy.result.as_ref().unwrap()["status"],
            "awaiting_assignment"
        );
        assert!(healthy
            .result
            .as_ref()
            .unwrap()
            .get("scheduled_result")
            .is_none());
        let orphan = OccurrenceStore::get(&connection, &orphan.id)
            .unwrap()
            .unwrap();
        assert_eq!(orphan.status, "completed");
        assert_eq!(orphan.mission_id, "missing-mission");
        assert!(orphan.result.is_none());
        assert!(!env.root.join("workspace/.himind/checkpoints").exists());
    }

    #[test]
    fn tracked_reconciliation_selects_completed_occurrences_without_published_results() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued = enqueue_manual(
            &[schedule.clone()],
            &schedule.id,
            "completed-publication-recovery",
            1021,
        )
        .unwrap();
        let receipt = dispatch(queued).unwrap();
        let id = receipt["occurrence"]["id"].as_str().unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        Connection::open(env.root.join("mission-runs.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE mission_runs SET status='completed' WHERE mission_id=?1",
                [mission_id],
            )
            .unwrap();
        let saved = json!({"terminal_notification":{
            "status":"needs_attention", "state":"handed_off", "handed_off_at":1022
        }});
        let connection = OccurrenceStore::default().open().unwrap();
        connection
            .execute(
                "UPDATE scheduled_mission SET status='completed', result_json=?2 WHERE id=?1",
                params![id, serde_json::to_string(&saved).unwrap()],
            )
            .unwrap();

        assert_eq!(reconcile_tracked().unwrap(), 1);
        let recovered = OccurrenceStore::get(&connection, id).unwrap().unwrap();
        assert_eq!(recovered.status, "completed");
        assert!(recovered.error.contains("结果尚未发布"));
        let result = recovered.result.unwrap();
        assert!(result.get("scheduled_result").is_none());
        assert_eq!(result["completion_publication"]["state"], "needs_attention");
        assert_eq!(result["terminal_notification"]["status"], "needs_attention");
        assert_eq!(result["terminal_notification"]["state"], "handed_off");
        // A completed Mission with an incomplete publication remains eligible
        // even after its needs-attention notification has been handed off.
        assert_eq!(reconcile_tracked().unwrap(), 1);
    }

    #[test]
    fn completed_mission_without_frozen_preparation_is_never_reconstructed() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued = enqueue_manual(
            &[schedule.clone()],
            &schedule.id,
            "completed-without-proof",
            1021,
        )
        .unwrap();
        let receipt = dispatch(queued).unwrap();
        let id = receipt["occurrence"]["id"].as_str().unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        Connection::open(env.root.join("mission-runs.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE mission_runs SET status='completed' WHERE mission_id=?1",
                [mission_id],
            )
            .unwrap();
        let missions = MissionStore::open_default().unwrap();
        let mission = missions.get(mission_id).unwrap();
        let error = recover_completed_result(&missions, &mission, id).unwrap_err();
        assert!(error.to_string().contains("缺少最终验证事务冻结"));
        assert!(!env.root.join("workspace/.himind/checkpoints").exists());
        assert!(
            OccurrenceStore::get(&OccurrenceStore::default().open().unwrap(), id)
                .unwrap()
                .unwrap()
                .result
                .unwrap()
                .get("scheduled_result")
                .is_none()
        );
    }

    #[test]
    fn native_abandonment_projection_retains_unknown_and_existing_notification_once() {
        // Projection-only fixture: the separately tested disposition service owns
        // all authorization and exact-attempt checks. No native command is sent.
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued = enqueue_manual(
            &[schedule.clone()],
            &schedule.id,
            "abandoned-projection",
            1021,
        )
        .unwrap();
        let receipt = dispatch(queued).unwrap();
        let id = receipt["occurrence"]["id"].as_str().unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        let missions = MissionStore::open_default().unwrap();
        let decision = missions.append_event(mission_id,"mission_attempt_abandoned","",
            "synthetic disposition for projection", json!({"delivery_state":"unknown",
                "native_stop_proven":false,"business_completion_proven":false,"automatic_retry_allowed":false,
                "workspace_claim_retained":true})).unwrap();
        missions.control(mission_id, "cancel").unwrap();
        let occurrences = OccurrenceStore::default().open().unwrap();
        let notification = json!({"status":"canceled","state":"handed_off","handed_off_at":1022});
        occurrences
            .execute(
                "UPDATE scheduled_mission SET result_json=?2 WHERE id=?1",
                params![
                    id,
                    json!({"terminal_notification":notification,"external_evidence":{"kept":true}})
                        .to_string()
                ],
            )
            .unwrap();
        let before_events = missions.snapshot(mission_id, 0).unwrap().events.len();
        let first = reconcile_mission(
            &occurrences,
            OccurrenceStore::get(&occurrences, id).unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(first.status, "canceled");
        assert!(first.error.contains("原生停止与业务完成未证实"));
        let result = first.result.as_ref().unwrap();
        assert_eq!(result["attempt_disposition"], json!(decision));
        assert_eq!(result["terminal_notification"], notification);
        assert_eq!(result["external_evidence"]["kept"], true);
        assert!(result.get("scheduled_result").is_none());
        let second = reconcile_mission(&occurrences, first.clone()).unwrap();
        assert_eq!(second.result, first.result);
        assert_eq!(
            missions.snapshot(mission_id, 0).unwrap().events.len(),
            before_events
        );
        assert!(!env.root.join("workspace/.himind/checkpoints").exists());
    }

    #[test]
    fn completion_recovery_cas_retry_preserves_concurrently_published_evidence() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued = enqueue_manual(
            &[schedule.clone()],
            &schedule.id,
            "completion-publication-cas",
            1021,
        )
        .unwrap();
        let receipt = dispatch(queued).unwrap();
        let id = receipt["occurrence"]["id"].as_str().unwrap();
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        Connection::open(env.root.join("mission-runs.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE mission_runs SET status='completed' WHERE mission_id=?1",
                [mission_id],
            )
            .unwrap();
        let store = OccurrenceStore::default();
        let reader = store.open().unwrap();
        reader
            .execute(
                "UPDATE scheduled_mission SET status='running', result_json='{}' WHERE id=?1",
                [id],
            )
            .unwrap();
        let stale = OccurrenceStore::get(&reader, id).unwrap().unwrap();
        let terminal_result = json!({
            "schema_version":"scheduled_mission_result.v1",
            "occurrence_id":id, "mission_id":mission_id, "checkpoint":"frozen-checkpoint"
        });
        let concurrent = json!({
            "scheduled_result":terminal_result,
            "external_evidence":{"artifact":"artifact://published-while-projecting"},
            "completion_publication":{"state":"published"},
            "terminal_notification":{
                "status":"candidate_ready", "state":"handed_off", "handed_off_at":1022
            }
        });
        store
            .open()
            .unwrap()
            .execute(
                "UPDATE scheduled_mission SET result_json=?2 WHERE id=?1",
                params![id, serde_json::to_string_pretty(&concurrent).unwrap()],
            )
            .unwrap();

        let recovered = reconcile_mission(&reader, stale).unwrap();
        assert_eq!(recovered.status, "completed");
        assert!(recovered.error.is_empty());
        let result = recovered.result.unwrap();
        assert_eq!(result["scheduled_result"], terminal_result);
        assert_eq!(result["external_evidence"], concurrent["external_evidence"]);
        assert_eq!(result["completion_publication"]["state"], "published");
        assert_eq!(
            result["terminal_notification"],
            concurrent["terminal_notification"]
        );
        let persisted = OccurrenceStore::get(&reader, id).unwrap().unwrap();
        assert_eq!(persisted.result, Some(result));
        assert_eq!(reconcile_tracked().unwrap(), 0);
    }

    #[test]
    fn stale_projection_preserves_concurrent_result_and_notification_receipt() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "result-race", 1021).unwrap();
        let id = queued.id.clone();
        dispatch(queued).unwrap();

        let store = OccurrenceStore::default();
        let reader = store.open().unwrap();
        reader
            .execute(
                "UPDATE scheduled_mission SET status='running', error='旧错误', result_json='{}'
                 WHERE id=?1",
                [&id],
            )
            .unwrap();
        let stale = OccurrenceStore::get(&reader, &id).unwrap().unwrap();
        let terminal_result = json!({
            "occurrence_id": id,
            "mission_id": stale.mission_id,
            "checkpoint": "artifact-1",
        });
        persist_terminal_result(&id, &stale.mission_id, &terminal_result).unwrap();
        let notification = json!({
            "status": "candidate_ready",
            "state": "handed_off",
            "handed_off_at": 1022,
        });
        let concurrently_saved = json!({
            "scheduled_result": terminal_result,
            "terminal_notification": notification,
        });
        store
            .open()
            .unwrap()
            .execute(
                "UPDATE scheduled_mission SET result_json=?2 WHERE id=?1",
                params![
                    id,
                    serde_json::to_string_pretty(&concurrently_saved).unwrap()
                ],
            )
            .unwrap();

        let updated = reconcile_mission(&reader, stale).unwrap();
        assert_eq!(updated.status, "created");
        assert!(updated.error.is_empty());
        let persisted = OccurrenceStore::get(&reader, &id).unwrap().unwrap();
        assert_eq!(updated.result, persisted.result);
        let result = persisted.result.unwrap();
        assert_eq!(result["scheduled_result"], terminal_result);
        assert_eq!(result["terminal_notification"], notification);
    }

    #[test]
    fn stale_projection_does_not_publish_data_for_a_changed_binding() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let queued =
            enqueue_manual(&[schedule.clone()], &schedule.id, "binding-race", 1021).unwrap();
        let id = queued.id.clone();
        dispatch(queued).unwrap();

        let store = OccurrenceStore::default();
        let reader = store.open().unwrap();
        reader
            .execute(
                "UPDATE scheduled_mission SET status='running', result_json='{}' WHERE id=?1",
                [&id],
            )
            .unwrap();
        let stale = OccurrenceStore::get(&reader, &id).unwrap().unwrap();
        store
            .open()
            .unwrap()
            .execute(
                "UPDATE scheduled_mission SET mission_id='replacement-mission' WHERE id=?1",
                [&id],
            )
            .unwrap();

        let current = reconcile_mission(&reader, stale).unwrap();
        assert_eq!(current.mission_id, "replacement-mission");
        assert_eq!(current.status, "running");
        assert!(current.result.is_none());
        let persisted = OccurrenceStore::get(&reader, &id).unwrap().unwrap();
        assert_eq!(persisted.mission_id, current.mission_id);
        assert_eq!(persisted.status, current.status);
        assert!(persisted.result.is_none());
    }

    #[test]
    fn opening_legacy_occurrence_store_adds_result_snapshot_without_losing_rows() {
        let _lock = crate::store::paths::test_env_lock();
        let _env = Environment::new();
        let path = OccurrenceStore::default().path;
        let legacy = rusqlite::Connection::open(&path).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE scheduled_mission (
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
                INSERT INTO scheduled_mission
                    (id,schedule_id,trigger,recorded_at,status,frozen_target)
                VALUES ('legacy-occurrence','legacy-plan','manual',1000,'created','{}');",
            )
            .unwrap();
        drop(legacy);

        let before = std::fs::read(&path).unwrap();
        assert!(latest("legacy-plan").is_err());
        assert!(history("legacy-plan", None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let migrated = OccurrenceStore::default().open().unwrap();
        let result_column: bool = migrated
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('scheduled_mission') WHERE name='result_json')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(result_column);
        let occurrence = latest("legacy-plan").unwrap().unwrap();
        assert_eq!(occurrence.id, "legacy-occurrence");
        assert_eq!(occurrence.status, "created");
        assert!(occurrence.result.is_none());
    }

    #[test]
    fn retirement_requires_explicit_native_mode_for_save_and_only_allows_exact_pause() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let mut update = super::super::schedule_json(&schedule);
        update["id"] = json!("new-plan");
        update["input"]
            .as_object_mut()
            .unwrap()
            .remove("permission_mode");
        assert!(super::super::set(&update, 1020)
            .unwrap_err()
            .to_string()
            .contains(NATIVE_DEVELOPMENT_REQUIRED));
        update["input"]["permission_mode"] = json!("full_access");
        super::super::set(&update, 1020).unwrap();

        let mut legacy = schedule.clone();
        legacy
            .input
            .as_object_mut()
            .unwrap()
            .remove("execution_mode");
        legacy
            .input
            .as_object_mut()
            .unwrap()
            .remove("permission_mode");
        legacy.input["approval_policy"] = json!("preauthorized");
        legacy.input["authorization"] =
            json!({"id":"expired-or-missing","revision":1,"policy_sha256":"retained"});
        legacy.last_error = "preserve failure".into();
        super::super::save(&[legacy.clone()]).unwrap();
        std::fs::remove_file(crate::workspace_registry::registry_path()).unwrap();
        let mut pause = super::super::schedule_json(&legacy);
        pause["enabled"] = json!(false);
        let mut edit = pause.clone();
        edit["name"] = json!("not a pure pause");
        assert!(super::super::set(&edit, 1030)
            .unwrap_err()
            .to_string()
            .contains(NATIVE_DEVELOPMENT_REQUIRED));
        super::super::set(&pause, 1040).unwrap();
        let saved = super::super::load().unwrap().remove(0);
        assert!(!saved.enabled);
        assert_eq!(saved.input, legacy.input);
        assert_eq!(saved.last_error, legacy.last_error);
        assert_eq!(saved.next_run_at, legacy.next_run_at);
        assert_eq!(saved.mission_workspace_root, legacy.mission_workspace_root);
        pause["enabled"] = json!(true);
        assert!(super::super::set(&pause, 1050)
            .unwrap_err()
            .to_string()
            .contains(NATIVE_DEVELOPMENT_REQUIRED));
    }

    #[test]
    fn retired_manual_and_automatic_occurrences_do_not_create_legacy_missions() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let mut old = env.schedule();
        old.input.as_object_mut().unwrap().remove("execution_mode");
        old.input.as_object_mut().unwrap().remove("permission_mode");
        super::super::save(&[old.clone()]).unwrap();

        assert!(enqueue_manual(&[old.clone()], &old.id, "new-legacy", 1021)
            .err()
            .unwrap()
            .to_string()
            .contains(NATIVE_DEVELOPMENT_REQUIRED));
        assert!(manual_replay(&old.id, "new-legacy").unwrap().is_none());
        let automatic = enqueue_automatic(&old, 1020, 1021).unwrap();
        assert_eq!(automatic.status, "skipped");
        assert_eq!(automatic.error, NATIVE_DEVELOPMENT_REQUIRED);
        let pending_legacy =
            enqueue_historical_fixture(&[old.clone()], &old.id, "old-pending", 1021).unwrap();
        let skipped = dispatch(pending_legacy).unwrap();
        assert_eq!(skipped["occurrence"]["status"], "skipped");
        assert_eq!(skipped["occurrence"]["error"], NATIVE_DEVELOPMENT_REQUIRED);
        assert!(MissionStore::open_default()
            .unwrap()
            .list(20)
            .unwrap()
            .is_empty());

        let committed =
            enqueue_historical_fixture(&[old.clone()], &old.id, "committed-legacy", 1021).unwrap();
        let mission =
            entry::create(&FrozenTarget::new(&old).intent(&committed.id).unwrap()).unwrap();
        std::fs::remove_file(crate::workspace_registry::registry_path()).unwrap();
        let recovered = super::super::trigger_mission(&old.id, "committed-legacy", 1030).unwrap();
        assert_eq!(recovered["occurrence"]["mission_id"], mission.mission_id);
        std::fs::write(super::super::store_path(), "broken schedule store").unwrap();
        let replayed = super::super::trigger_mission(&old.id, "committed-legacy", 1031).unwrap();
        assert_eq!(replayed["occurrence"]["mission_id"], mission.mission_id);
        assert_eq!(replayed["replayed"], true);
        assert_eq!(
            super::super::trigger_mission("another-plan", "committed-legacy", 1032)
                .unwrap_err()
                .to_string(),
            "该触发请求已经用于其他计划"
        );
        assert_eq!(
            MissionStore::open_default()
                .unwrap()
                .list(20)
                .unwrap()
                .len(),
            1
        );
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
    fn changed_ownership_fails_closed() {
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
    }

    #[test]
    fn empty_expert_catalog_keeps_scheduled_implementation_and_review_roles() {
        let _lock = crate::store::paths::test_env_lock();
        let env = Environment::new();
        let schedule = env.schedule();
        let expert_root = env.root.join("experts");
        for expert in ["software-engineer", "quality-engineer"] {
            let directory = expert_root.join(format!("com.himind.expert.{expert}/versions/1.0.0"));
            std::fs::remove_file(directory.join("expert.json")).unwrap();
        }
        assert!(crate::expert::list_team_candidates().unwrap().is_empty());

        let queued = enqueue_automatic(&schedule, 1080, 1081).unwrap();
        let receipt = dispatch(queued).unwrap();
        assert_eq!(receipt["occurrence"]["status"], "created");
        let mission_id = receipt["occurrence"]["mission_id"].as_str().unwrap();
        let mission = MissionStore::open_default()
            .unwrap()
            .get(mission_id)
            .unwrap();
        assert_eq!(mission.status, MissionStatus::AwaitingAssignment);
        assert!(mission.confirmation.is_none());
        assert!(mission.tasks.is_empty());
        let pin = mission.workflow.unwrap();
        let (method, _) = crate::workflow::WorkflowStore::open_default()
            .unwrap()
            .load_pinned_version(
                &pin.workflow_id,
                &pin.workflow_version,
                &pin.workflow_sha256,
            )
            .unwrap();
        assert!(method.roles.contains_key("implementer"));
        assert!(method.roles.contains_key("reviewer"));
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
