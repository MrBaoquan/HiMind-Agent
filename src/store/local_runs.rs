use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::Duration;

use crate::agent_core_contracts::{
    InteractionEnvelope, InteractionSource, LocalRun, LocalRunStatus, LocalStepStatus,
    RunPauseKind, RuntimeEvent, RuntimeEventType,
};

fn unmatched_mission_delivery_start<'a>(
    events: &'a [RuntimeEvent],
    step_id: &str,
    attempt: u32,
) -> Option<&'a RuntimeEvent> {
    if attempt == 0 {
        return None;
    }
    events
        .iter()
        .rev()
        .find(|event| {
            if event.step_id != step_id {
                return false;
            }
            let recorded = event.payload["runtime_attempt"].as_u64();
            match event.event_type {
                RuntimeEventType::ToolStarted => {
                    recorded.is_none() || recorded == Some(u64::from(attempt))
                }
                RuntimeEventType::ToolCompleted | RuntimeEventType::Error => {
                    recorded == Some(u64::from(attempt))
                        && event.payload["receipt_recovery_only"] != true
                        && event.payload["delivery_state"] != "uncertain"
                }
                _ => false,
            }
        })
        .filter(|event| event.event_type == RuntimeEventType::ToolStarted)
}

// Private scheduled proposal outbox. Dispatch is gated separately by Mission.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod mission_proposals;
mod session_checkpoints;
mod session_history_revert;
mod session_requests;
mod session_side_chats;
pub(crate) use session_requests::SessionRequestRecord;
pub(crate) mod channel_bindings;
#[cfg(test)]
mod channel_migration_tests;
pub(crate) mod channel_records;
pub(crate) mod channel_session_profiles;
pub(crate) mod channel_work_queue;
mod channel_workflow;
pub(crate) mod channel_workspace_grants;
pub(crate) mod desktop_im_inbox;
pub(crate) mod managed_session_inbox;
mod personal_chat_selection;
#[cfg(windows)]
pub(crate) mod personal_index_files_reply;
#[cfg(windows)]
pub(crate) mod personal_index_workflow;
pub(crate) mod personal_markdown_index;
pub(crate) mod personal_mission_query;
#[cfg(all(test, windows))]
mod personal_mission_query_e2e;
#[cfg(all(test, windows))]
pub(crate) use personal_mission_query_e2e::activate_weixin_for_notification_fixture;
pub(crate) mod personal_mission_request_store;
pub(crate) mod personal_mission_response;
pub(crate) mod personal_turn_control;
pub(crate) mod personal_turn_control_reply;
pub(crate) mod personal_workspace_check;
mod session_catalog;
mod session_catalog_snapshot;
mod session_events;
#[cfg(test)]
mod session_execution_access_tests;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod session_executor;
#[cfg(test)]
mod session_executor_tests;
pub(crate) mod session_image_drafts;
mod session_request_results;
mod session_result_catalog;
pub(crate) mod session_segments;
mod session_service_routes;
mod session_usage;
mod session_window;
mod session_work_catalog;
pub(crate) mod weixin_interrupt_grants;
pub(crate) mod weixin_provisioning;
pub(crate) mod weixin_respond_grants;
mod workflow_executor;
#[cfg(test)]
mod workflow_executor_tests;

pub(crate) const LOCAL_RUN_DB_FILE: &str = "local-runs.sqlite3";
const SCHEMA_VERSION: i64 = 22;
const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(30);
/// Workflow steps may block in a long model call without touching SQLite for
/// several minutes. Keep a generous lease TTL; the renewal thread refreshes it
/// every 30 seconds, and the stale sweep also verifies that the owning process
/// is gone before declaring the run abandoned.
pub(crate) const RUN_LEASE_TTL_SECONDS: u64 = 900;
// Capability audit writes are best effort, but a burst of concurrent reads can
// legitimately keep SQLite busy longer than a quarter second. Waiting briefly
// preserves the audit trail without delaying the capability result indefinitely.
const BEST_EFFORT_BUSY_TIMEOUT: Duration = Duration::from_secs(3);
// DDL and migration inserts need a write lock. Initialize each ledger once per
// Agent process; every later connection then skips the expensive locked path.
static INITIALIZED_LEDGERS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Debug, Clone)]
pub(crate) struct LocalRunLedger {
    path: PathBuf,
    busy_timeout: Duration,
}

#[derive(Clone, Copy)]
enum RunLeaseClaim {
    Execute,
    Recover {
        force: bool,
    },
    #[cfg(windows)]
    FinalizePrivateImplementation,
    Abandon {
        grace_seconds: i64,
    },
    Fail,
}

/// Recovery holds the same exclusive claim as execution until the new
/// snapshot and evidence are persisted. Drop cannot clear a successor's claim.
struct RunRecoveryLease<'a> {
    ledger: &'a LocalRunLedger,
    run_id: &'a str,
    owner: String,
}

impl Drop for RunRecoveryLease<'_> {
    fn drop(&mut self) {
        let _ = self.ledger.release_run_lease(self.run_id, &self.owner);
    }
}

pub(crate) struct CapabilityRunLease {
    ledger: LocalRunLedger,
    run_id: String,
    owner: String,
}

impl Drop for CapabilityRunLease {
    fn drop(&mut self) {
        if let Err(error) = self.ledger.release_run_lease(&self.run_id, &self.owner) {
            eprintln!(
                "capability run lease release failed for {}: {error}",
                self.run_id
            );
        }
    }
}

pub(crate) fn new_run_lease_owner() -> String {
    format!(
        "workflow-pid-{}-{:032x}",
        std::process::id(),
        rand::random::<u128>()
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ProjectionOutboxRecord {
    pub id: i64,
    pub projection_type: String,
    pub aggregate_id: String,
    pub dedupe_key: String,
    pub payload: Value,
    pub status: String,
    pub attempts: u32,
    pub next_attempt_at: String,
    pub last_error: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ProjectionOutboxSummary {
    pub total: u64,
    pub pending: u64,
    pub retrying: u64,
    pub projected: u64,
    pub dead_letter: u64,
    pub oldest_pending_at: String,
    pub last_error: String,
}

/// 死信按 last_error 归组后的结果：排障时先看「卡在哪几类错误上」，再决定重投范围。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ProjectionDeadLetterGroup {
    pub last_error: String,
    pub count: u64,
    pub oldest_at: String,
    pub newest_at: String,
}

impl LocalRunLedger {
    pub(crate) fn open_default() -> Result<Self, Box<dyn Error>> {
        let root = crate::store::paths::agent_home();
        fs::create_dir_all(&root)?;
        Ok(Self::new(root.join(LOCAL_RUN_DB_FILE)))
    }

    pub(crate) fn open_default_best_effort() -> Result<Self, Box<dyn Error>> {
        let root = crate::store::paths::agent_home();
        fs::create_dir_all(&root)?;
        Ok(Self::new_best_effort(root.join(LOCAL_RUN_DB_FILE)))
    }

    pub(crate) fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            busy_timeout: DEFAULT_BUSY_TIMEOUT,
        }
    }

    pub(crate) fn new_best_effort(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            busy_timeout: BEST_EFFORT_BUSY_TIMEOUT,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn register_session_binding(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
    ) -> Result<crate::session_service::runtime::control::SessionRuntimeReference, Box<dyn Error>>
    {
        self.register_session_binding_with_access(reference, None)
    }

    /// Access is chosen only at creation and committed with its binding. A
    /// history attachment cannot widen an existing session's permissions.
    pub(crate) fn register_session_binding_with_access(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
        execution_access: Option<&str>,
    ) -> Result<crate::session_service::runtime::control::SessionRuntimeReference, Box<dyn Error>>
    {
        self.register_session_binding_with_executor(reference, execution_access, None)
    }

    /// A concrete executor can be chosen only with a new native binding, in the
    /// same transaction as permissions. Legacy/history attachment never binds
    /// or replaces an executor implicitly.
    pub(crate) fn register_session_binding_with_executor(
        &self,
        reference: &crate::session_service::runtime::control::SessionRuntimeReference,
        execution_access: Option<&str>,
        executor: Option<&session_executor::SessionExecutorBinding>,
    ) -> Result<crate::session_service::runtime::control::SessionRuntimeReference, Box<dyn Error>>
    {
        use crate::session_service::runtime::control::SessionRuntimeReference;

        reference.validate().map_err(std::io::Error::other)?;
        if let Some(executor) = executor {
            executor.validate(&reference.runtime_provider)?;
        }
        if execution_access.is_some_and(|access| !match reference.runtime_provider.as_str() {
            crate::runtime::PROVIDER_CODEX => matches!(
                access,
                "workspace_tools"
                    | "workspace_tools_unelevated"
                    | "read_only"
                    | "workspace_write"
                    | "full_access"
            ),
            "personal.claude" => {
                matches!(access, "read_only" | "full_access" | "approval_required")
            }
            crate::runtime::acp::managed::OPENCODE_PROVIDER
            | crate::runtime::acp::managed::WORKBUDDY_PROVIDER => {
                matches!(access, "read_only" | "full_access")
            }
            crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER => access == "full_access",
            "acp.deepseek-harness" => {
                matches!(access, "read_only" | "workspace_write" | "full_access")
            }
            _ => false,
        }) {
            return Err("CODEX_EXECUTION_ACCESS_INVALID".into());
        }
        if !reference.session_id.starts_with("managed:") {
            return Err(std::io::Error::other("SESSION_BINDING_MANAGED_ID_REQUIRED").into());
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let by_runtime: Option<String> = transaction
            .query_row(
                "SELECT session_id FROM managed_sessions
                 WHERE runtime_provider = ?1 AND provider_session_id = ?2",
                params![reference.runtime_provider, reference.provider_session_id],
                |row| row.get(0),
            )
            .optional()?;
        let by_history: Option<String> = reference
            .history_session_id
            .as_deref()
            .map(|history_id| {
                transaction
                    .query_row(
                        "SELECT session_id FROM managed_sessions WHERE history_session_id = ?1",
                        params![history_id],
                        |row| row.get(0),
                    )
                    .optional()
            })
            .transpose()?
            .flatten();
        if by_runtime.is_some() && by_history.is_some() && by_runtime != by_history {
            return Err(std::io::Error::other("SESSION_BINDING_ALIAS_CONFLICT").into());
        }

        let result = if let Some(session_id) = by_runtime.or(by_history) {
            if let Some(requested) = executor {
                let stored = session_executor::read(&transaction, &session_id)?
                    .ok_or("SESSION_EXECUTOR_UNBOUND")?;
                stored.ensure_matches(requested)?;
            }
            if let Some(requested) = execution_access {
                let stored: Option<String> = transaction
                    .query_row("SELECT execution_access FROM managed_session_execution_access WHERE session_id=?1",
                        params![session_id], |row| row.get(0)).optional()?;
                if stored.as_deref() != Some(requested) {
                    return Err("SESSION_EXECUTION_ACCESS_CONFLICT".into());
                }
            }
            let existing = transaction.query_row(
                "SELECT session_id, runtime_provider, provider_session_id, history_session_id,
                        workspace_ref, project_id
                 FROM managed_sessions WHERE session_id = ?1",
                params![session_id],
                |row| {
                    Ok(SessionRuntimeReference {
                        session_id: row.get(0)?,
                        runtime_provider: row.get(1)?,
                        provider_session_id: row.get(2)?,
                        history_session_id: row.get(3)?,
                        workspace_ref: row
                            .get::<_, String>(4)
                            .map(|value| (!value.is_empty()).then_some(value))?,
                        project_id: row
                            .get::<_, String>(5)
                            .map(|value| (!value.is_empty()).then_some(value))?,
                    })
                },
            )?;
            existing.validate().map_err(std::io::Error::other)?;
            if existing.runtime_provider != reference.runtime_provider
                || existing.provider_session_id != reference.provider_session_id
                || (existing.history_session_id.is_some()
                    && reference.history_session_id.is_some()
                    && existing.history_session_id != reference.history_session_id)
            {
                return Err(std::io::Error::other("SESSION_BINDING_ALIAS_CONFLICT").into());
            }
            transaction.execute(
                "UPDATE managed_sessions SET
                    history_session_id = COALESCE(history_session_id, ?2),
                    workspace_ref = CASE WHEN ?3 = '' THEN workspace_ref ELSE ?3 END,
                    project_id = CASE WHEN ?4 = '' THEN project_id ELSE ?4 END,
                    updated_at = ?5
                 WHERE session_id = ?1",
                params![
                    existing.session_id,
                    reference.history_session_id,
                    reference.workspace_ref.as_deref().unwrap_or_default(),
                    reference.project_id.as_deref().unwrap_or_default(),
                    unix_now_string(),
                ],
            )?;
            let mut resolved = existing;
            if resolved.history_session_id.is_none() {
                resolved.history_session_id = reference.history_session_id.clone();
            }
            if reference.workspace_ref.is_some() {
                resolved.workspace_ref = reference.workspace_ref.clone();
            }
            if reference.project_id.is_some() {
                resolved.project_id = reference.project_id.clone();
            }
            resolved
        } else {
            transaction.execute(
                "INSERT INTO managed_sessions(
                    session_id, runtime_provider, provider_session_id, history_session_id,
                    workspace_ref, project_id, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![
                    reference.session_id,
                    reference.runtime_provider,
                    reference.provider_session_id,
                    reference.history_session_id,
                    reference.workspace_ref.as_deref().unwrap_or_default(),
                    reference.project_id.as_deref().unwrap_or_default(),
                    unix_now_string(),
                ],
            )?;
            if let Some(access) = execution_access {
                transaction.execute(
                    "INSERT INTO managed_session_execution_access(session_id,execution_access) VALUES(?1,?2)",
                    params![reference.session_id,access],
                )?;
            }
            if let Some(executor) = executor {
                transaction.execute(
                    "INSERT INTO managed_session_executors(session_id,binding_json) VALUES(?1,?2)",
                    params![reference.session_id, serde_json::to_string(executor)?],
                )?;
            }
            reference.clone()
        };
        result.validate().map_err(std::io::Error::other)?;
        transaction.commit()?;
        Ok(result)
    }

    pub(crate) fn session_execution_access(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, Box<dyn Error>> {
        let value: Option<(String, String)> = self
            .connection()?
            .query_row(
                "SELECT COALESCE(p.execution_access,a.execution_access),s.runtime_provider
             FROM managed_sessions s
             LEFT JOIN managed_session_execution_access a ON a.session_id=s.session_id
             LEFT JOIN managed_session_next_access p ON p.session_id=s.session_id
             WHERE s.session_id=?1 AND COALESCE(p.execution_access,a.execution_access) IS NOT NULL",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match value {
            None => Ok(None),
            Some((access, provider))
                if (provider == crate::runtime::PROVIDER_CODEX
                    && matches!(
                        access.as_str(),
                        "workspace_tools"
                            | "workspace_tools_unelevated"
                            | "read_only"
                            | "workspace_write"
                            | "full_access"
                    ))
                    || (matches!(
                        provider.as_str(),
                        "personal.claude"
                            | crate::runtime::acp::managed::OPENCODE_PROVIDER
                            | crate::runtime::acp::managed::WORKBUDDY_PROVIDER
                    ) && matches!(access.as_str(), "read_only" | "full_access"))
                    || (provider == "personal.claude" && access == "approval_required")
                    || (provider == crate::runtime::acp::managed::ANTIGRAVITY_PROVIDER
                        && access == "full_access")
                    || (provider == "acp.deepseek-harness"
                        && matches!(
                            access.as_str(),
                            "read_only" | "workspace_write" | "full_access"
                        )) =>
            {
                Ok(Some(access))
            }
            _ => Err("CODEX_EXECUTION_ACCESS_INVALID".into()),
        }
    }

    pub(crate) fn get_session_binding(
        &self,
        session_id: &str,
    ) -> Result<
        Option<crate::session_service::runtime::control::SessionRuntimeReference>,
        Box<dyn Error>,
    > {
        self.lookup_session_binding(session_id, true)
    }

    /// Legacy desktop and capability routes have no authenticated personal owner scope.
    pub(crate) fn get_public_session_binding(
        &self,
        session_id: &str,
    ) -> Result<
        Option<crate::session_service::runtime::control::SessionRuntimeReference>,
        Box<dyn Error>,
    > {
        self.lookup_session_binding(session_id, false)
    }

    fn lookup_session_binding(
        &self,
        session_id: &str,
        include_personal: bool,
    ) -> Result<
        Option<crate::session_service::runtime::control::SessionRuntimeReference>,
        Box<dyn Error>,
    > {
        let connection = self.connection()?;
        let reference = connection
            .query_row(
                "SELECT session_id, runtime_provider, provider_session_id, history_session_id,
                        workspace_ref, project_id
                 FROM managed_sessions WHERE session_id = ?1
                   AND (?2 OR NOT EXISTS (
                       SELECT 1 FROM managed_personal_chat_profiles
                       WHERE session_id = managed_sessions.session_id
                   ))",
                params![session_id, include_personal],
                |row| {
                    Ok(
                        crate::session_service::runtime::control::SessionRuntimeReference {
                            session_id: row.get(0)?,
                            runtime_provider: row.get(1)?,
                            provider_session_id: row.get(2)?,
                            history_session_id: row.get(3)?,
                            workspace_ref: row
                                .get::<_, String>(4)
                                .map(|value| (!value.is_empty()).then_some(value))?,
                            project_id: row
                                .get::<_, String>(5)
                                .map(|value| (!value.is_empty()).then_some(value))?,
                        },
                    )
                },
            )
            .optional()?;
        if let Some(reference) = &reference {
            reference.validate().map_err(std::io::Error::other)?;
        }
        Ok(reference)
    }

    pub(crate) fn list_session_bindings(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<
        (
            Vec<crate::session_service::runtime::control::SessionRuntimeReference>,
            u64,
        ),
        Box<dyn Error>,
    > {
        if !(1..=200).contains(&limit) || offset > 1_000_000 {
            return Err(std::io::Error::other("SESSION_LIMIT_INVALID").into());
        }
        let connection = self.connection()?;
        let total = connection.query_row("SELECT COUNT(*) FROM managed_sessions", [], |row| {
            row.get::<_, u64>(0)
        })?;
        let mut statement = connection.prepare(
            "SELECT session_id, runtime_provider, provider_session_id, history_session_id,
                    workspace_ref, project_id
             FROM managed_sessions
             ORDER BY updated_at DESC, session_id ASC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = statement.query_map(params![limit as u64, offset as u64], |row| {
            Ok(
                crate::session_service::runtime::control::SessionRuntimeReference {
                    session_id: row.get(0)?,
                    runtime_provider: row.get(1)?,
                    provider_session_id: row.get(2)?,
                    history_session_id: row.get(3)?,
                    workspace_ref: row
                        .get::<_, String>(4)
                        .map(|value| (!value.is_empty()).then_some(value))?,
                    project_id: row
                        .get::<_, String>(5)
                        .map(|value| (!value.is_empty()).then_some(value))?,
                },
            )
        })?;
        let mut references = Vec::new();
        for row in rows {
            let reference = row?;
            reference.validate().map_err(std::io::Error::other)?;
            references.push(reference);
        }
        Ok((references, total))
    }

    pub(crate) fn session_binding_for_runtime(
        &self,
        provider: &str,
        native: &str,
    ) -> Result<
        Option<crate::session_service::runtime::control::SessionRuntimeReference>,
        Box<dyn Error>,
    > {
        let id:Option<String>=self.connection()?.query_row("SELECT session_id FROM managed_sessions WHERE runtime_provider=?1 AND provider_session_id=?2",params![provider,native],|row|row.get(0)).optional()?;
        match id {
            Some(id) => self.get_session_binding(&id),
            None => Ok(None),
        }
    }

    pub(crate) fn record_interaction(
        &self,
        interaction: &InteractionEnvelope,
    ) -> Result<bool, Box<dyn Error>> {
        let mut connection = self.connection()?;
        // Parallel runners create distinct interactions in the same ledger.
        // Reserve the writer before reading identity, avoiding an un-retryable
        // deferred read-to-write upgrade when another runner commits first.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recorded = Self::record_interaction_in(&transaction, interaction)?;
        transaction.commit()?;
        Ok(recorded)
    }

    fn record_interaction_in(
        transaction: &Transaction<'_>,
        interaction: &InteractionEnvelope,
    ) -> Result<bool, Box<dyn Error>> {
        interaction.validate().map_err(std::io::Error::other)?;
        let payload = serde_json::to_string(interaction)?;

        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT payload_json, idempotency_key
                 FROM local_interactions
                 WHERE interaction_id = ?1",
                params![interaction.interaction_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((existing_payload, existing_idempotency)) = existing {
            if existing_payload != payload || existing_idempotency != interaction.idempotency_key {
                return Err(std::io::Error::other(
                    "local interaction identity conflicts with persisted data",
                )
                .into());
            }
            return Ok(false);
        }

        let conflicting_id: Option<String> = transaction
            .query_row(
                "SELECT interaction_id
                 FROM local_interactions
                 WHERE idempotency_key = ?1",
                params![interaction.idempotency_key],
                |row| row.get(0),
            )
            .optional()?;
        if conflicting_id
            .as_deref()
            .is_some_and(|value| value != interaction.interaction_id)
        {
            return Err(std::io::Error::other(
                "idempotency_key is already bound to another interaction",
            )
            .into());
        }

        transaction.execute(
            "INSERT INTO local_interactions(
                interaction_id,
                correlation_id,
                idempotency_key,
                source,
                payload_json,
                created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                interaction.interaction_id,
                interaction.correlation_id,
                interaction.idempotency_key,
                serde_json::to_value(&interaction.source)?
                    .as_str()
                    .unwrap_or_default(),
                payload,
                interaction.created_at,
            ],
        )?;
        Ok(true)
    }

    pub(crate) fn workflow_launch_receipt(
        &self,
        interaction_id: &str,
        fingerprint: &str,
    ) -> Result<Option<LocalRun>, Box<dyn Error>> {
        Self::workflow_launch_receipt_on(&self.connection()?, interaction_id, fingerprint)
    }

    fn workflow_launch_receipt_on(
        connection: &Connection,
        interaction_id: &str,
        fingerprint: &str,
    ) -> Result<Option<LocalRun>, Box<dyn Error>> {
        let saved: Option<(String, Option<String>)> = connection
            .query_row(
                "SELECT i.payload_json, r.payload_json FROM local_interactions i
                 LEFT JOIN local_runs r ON r.run_id = 'workflow_run_' || i.correlation_id
                    AND r.interaction_id = i.interaction_id
                 WHERE i.interaction_id = ?1",
                [interaction_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((interaction, run)) = saved else {
            return Ok(None);
        };
        let interaction = InteractionEnvelope::decode_persisted(&interaction)?;
        if interaction.policy_context["workflow_launch_fingerprint"].as_str() != Some(fingerprint) {
            return Err("WORKFLOW_LAUNCH_REQUEST_CONFLICT".into());
        }
        let run = run.ok_or("WORKFLOW_LAUNCH_RECEIPT_INCOMPLETE")?;
        Ok(Some(LocalRun::decode_persisted(&run)?))
    }

    pub(crate) fn record_workflow_launch(
        &self,
        interaction: &InteractionEnvelope,
        run: &LocalRun,
        fingerprint: &str,
    ) -> Result<(LocalRun, bool), Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recorded = Self::workflow_launch_receipt_on(
            &transaction,
            &interaction.interaction_id,
            fingerprint,
        )?;
        if let Some(existing) = recorded {
            return Ok((existing, false));
        }
        Self::record_interaction_in(&transaction, interaction)?;
        Self::save_run_in(&transaction, run, false)?;
        transaction.commit()?;
        Ok((run.clone(), true))
    }

    pub(crate) fn save_run(&self, run: &LocalRun) -> Result<bool, Box<dyn Error>> {
        self.save_run_with_channel_recorder(run, false)
    }

    /// Publish the initial audit and its process-owned lease atomically. A
    /// concurrent stale-run sweep must never see an unclaimed live invocation.
    pub(crate) fn begin_leased_capability_run(
        &self,
        interaction: &InteractionEnvelope,
        run: &LocalRun,
        started: &RuntimeEvent,
    ) -> Result<CapabilityRunLease, Box<dyn Error>> {
        if interaction.source == InteractionSource::Channel
            || run.source == InteractionSource::Channel
        {
            return Err("channel capability audit uses its own admission".into());
        }
        let owner = new_run_lease_owner();
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::record_interaction_in(&transaction, interaction)?;
        if !Self::save_run_in(&transaction, run, false)? {
            return Err("capability run already exists".into());
        }
        Self::append_event_in(&transaction, started)?;
        let now = unix_now_i64();
        transaction.execute(
            "INSERT INTO local_run_leases(run_id, owner, expires_at, heartbeat_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                run.run_id,
                owner,
                now.saturating_add(RUN_LEASE_TTL_SECONDS as i64),
                now
            ],
        )?;
        transaction.commit()?;
        Ok(CapabilityRunLease {
            ledger: self.clone(),
            run_id: run.run_id.clone(),
            owner,
        })
    }

    /// Only the local capability recorder can finish its admitted channel audit.
    /// Workflow snapshots retain their read-only boundary for every channel row.
    pub(crate) fn save_capability_run(&self, run: &LocalRun) -> Result<bool, Box<dyn Error>> {
        if run.source != InteractionSource::Channel {
            return self.save_run(run);
        }
        let interaction = self
            .get_interaction(&run.interaction_id)?
            .ok_or("CHANNEL_CAPABILITY_RECORDER_BINDING_MISMATCH")?;
        interaction.validate().map_err(std::io::Error::other)?;
        if interaction.source != InteractionSource::Channel
            || interaction.runtime_hint != "himind.agent"
            || run.runtime_provider != "himind.agent"
            || run.run_id != format!("run_{}", interaction.correlation_id)
            || run.transport != interaction.transport
            || run.workspace_ref != interaction.workspace_ref
            || run.created_at != interaction.created_at
            || run.parent_kind != crate::agent_core_contracts::LocalRunParentKind::Unspecified
            || !run.parent_run_id.is_empty()
            || run.execution_plan.is_some()
            || run.steps.len() != 1
            || run.steps[0].step_id != "capability"
            || run.steps[0].runtime_provider != "himind.agent"
        {
            return Err("CHANNEL_CAPABILITY_RECORDER_BINDING_MISMATCH".into());
        }
        self.save_run_with_channel_recorder(run, true)
    }

    fn save_run_with_channel_recorder(
        &self,
        run: &LocalRun,
        channel_recorder: bool,
    ) -> Result<bool, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let written = Self::save_run_in(&transaction, run, channel_recorder)?;
        transaction.commit()?;
        Ok(written)
    }

    pub(crate) fn save_run_in(
        transaction: &Transaction<'_>,
        run: &LocalRun,
        channel_recorder: bool,
    ) -> Result<bool, Box<dyn Error>> {
        run.validate().map_err(std::io::Error::other)?;
        let payload = serde_json::to_string(run)?;
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT status, payload_json
                 FROM local_runs
                 WHERE run_id = ?1",
                params![run.run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((existing_status, existing_payload)) = existing {
            if existing_payload == payload {
                return Ok(false);
            }
            // Recheck the original owner under the write transaction. Generic
            // Workflow recovery cannot write channel rows; the local capability
            // recorder may only settle its unchanged, originally running audit.
            let existing_run: LocalRun = serde_json::from_str(&existing_payload)?;
            if existing_run.source == InteractionSource::Channel
                || run.source == InteractionSource::Channel
            {
                if !channel_recorder
                    || existing_run.source != InteractionSource::Channel
                    || run.source != InteractionSource::Channel
                    || existing_run.status != LocalRunStatus::Running
                    || existing_run.current_step_id != "capability"
                    || existing_run.steps.len() != 1
                    || existing_run.steps[0].status != LocalStepStatus::Running
                    || !run.status.is_terminal()
                {
                    return Err("channel-owned local run is read-only in this runtime".into());
                }
                let mut expected = existing_run.clone();
                expected.status = run.status.clone();
                expected.current_step_id.clear();
                expected.updated_at = run.updated_at.clone();
                expected.error = run.error.clone();
                expected.steps[0].status = match run.status {
                    LocalRunStatus::Succeeded => LocalStepStatus::Succeeded,
                    LocalRunStatus::Failed => LocalStepStatus::Failed,
                    LocalRunStatus::Canceled => LocalStepStatus::Canceled,
                    _ => unreachable!("terminal status checked above"),
                };
                expected.steps[0].finished_at = run.updated_at.clone();
                expected.steps[0].error = run.error.clone();
                if expected != *run {
                    return Err("CHANNEL_CAPABILITY_RECORDER_BINDING_MISMATCH".into());
                }
            }
            let existing_status: LocalRunStatus =
                serde_json::from_value(Value::String(existing_status))?;
            // This private terminal was committed with native evidence and
            // its original reservation in one transaction. Generic snapshot
            // writers cannot mutate its attempt/plan or reopen it for retry.
            if existing_status == LocalRunStatus::Failed
                && transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM runtime_events WHERE run_id=?1 AND event_type='error'
                     AND json_extract(payload_json,'$.payload.delivery_mode')='mission_native_terminal_v1')",
                    [&run.run_id], |row| row.get::<_, bool>(0),
                )?
            {
                return Err("MISSION_NATIVE_TERMINAL_IMMUTABLE".into());
            }
            if existing_status.is_terminal() && existing_status != run.status {
                return Err(
                    std::io::Error::other("terminal local run status cannot be changed").into(),
                );
            }
            if existing_status == LocalRunStatus::Waiting
                && !matches!(run.status, LocalRunStatus::Canceled)
                && serde_json::from_str::<LocalRun>(&existing_payload)?
                    .awaits_delivery_reconciliation()
                && !run.awaits_delivery_reconciliation()
            {
                return Err(LocalRun::DELIVERY_UNCERTAIN.into());
            }
            transaction.execute(
                "UPDATE local_runs
                 SET interaction_id = ?2,
                     parent_run_id = ?3,
                     status = ?4,
                     runtime_provider = ?5,
                     workspace_ref = ?6,
                     current_step_id = ?7,
                     payload_json = ?8,
                     updated_at = ?9
                 WHERE run_id = ?1",
                params![
                    run.run_id,
                    run.interaction_id,
                    run.parent_run_id,
                    serde_json::to_value(&run.status)?
                        .as_str()
                        .unwrap_or_default(),
                    run.runtime_provider,
                    run.workspace_ref,
                    run.current_step_id,
                    payload,
                    run.updated_at,
                ],
            )?;
        } else {
            if channel_recorder
                && (run.status != LocalRunStatus::Running
                    || run.current_step_id != "capability"
                    || run.steps[0].status != LocalStepStatus::Running)
            {
                return Err("CHANNEL_CAPABILITY_RECORDER_BINDING_MISMATCH".into());
            }
            transaction.execute(
                "INSERT INTO local_runs(
                    run_id,
                    interaction_id,
                    parent_run_id,
                    status,
                    runtime_provider,
                    workspace_ref,
                    current_step_id,
                    payload_json,
                    created_at,
                    updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    run.run_id,
                    run.interaction_id,
                    run.parent_run_id,
                    serde_json::to_value(&run.status)?
                        .as_str()
                        .unwrap_or_default(),
                    run.runtime_provider,
                    run.workspace_ref,
                    run.current_step_id,
                    payload,
                    run.created_at,
                    run.updated_at,
                ],
            )?;
        }
        Ok(true)
    }

    pub(crate) fn get_run(&self, run_id: &str) -> Result<Option<LocalRun>, Box<dyn Error>> {
        let connection = self.connection()?;
        let payload: Option<String> = connection
            .query_row(
                "SELECT payload_json FROM local_runs WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .as_deref()
            .map(LocalRun::decode_persisted)
            .transpose()
    }

    /// Observation only: no directory creation, migration, WAL setting, lease
    /// cleanup or recovery. Used when reading executor events after reconnect.
    pub(crate) fn get_existing_run_snapshot(
        &self,
        run_id: &str,
    ) -> Result<Option<LocalRun>, Box<dyn Error>> {
        let connection =
            Connection::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(self.busy_timeout)?;
        let payload: Option<String> = connection
            .query_row(
                "SELECT payload_json FROM local_runs WHERE run_id=?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
            .transpose()
    }

    /// 收尾后台执行线程的非业务异常。
    ///
    /// 工作流执行器通常会把业务错误写回 Run；但启动失败、线程 panic 或
    /// 运行时边界错误可能在执行器之外发生。这里统一把它们转换成可见的
    /// 终态，避免等待 stale-run sweep 后丢失真正原因。
    pub(crate) fn mark_run_failed(
        &self,
        run_id: &str,
        reason: &str,
    ) -> Result<bool, Box<dyn Error>> {
        let Some(_lease) = self.claim_run_recovery(run_id, RunLeaseClaim::Fail)? else {
            return Ok(false);
        };
        let Some(mut run) = self.get_run(run_id)? else {
            return Ok(false);
        };
        if run.status.is_terminal() {
            return Ok(false);
        }
        if run.awaits_delivery_reconciliation() {
            return Ok(false);
        }
        if self.hold_uncertain_mission_delivery(&mut run)? {
            return Ok(false);
        }
        let reason = reason.trim();
        let reason = if reason.is_empty() {
            "workflow execution failed"
        } else {
            reason
        };
        let step_id = run.current_step_id.clone();
        for step in &mut run.steps {
            if step.status == LocalStepStatus::Running {
                step.status = LocalStepStatus::Failed;
                step.finished_at = unix_now_string();
                step.error = reason.to_string();
            }
        }
        run.status = LocalRunStatus::Failed;
        run.error = reason.to_string();
        run.current_step_id.clear();
        run.updated_at = unix_now_string();
        self.save_run(&run)?;
        let sequence = self.next_runtime_sequence(run_id)?;
        self.append_event(&RuntimeEvent {
            schema_version: crate::agent_core_contracts::RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: format!("{run_id}:failed:{sequence}"),
            run_id: run_id.to_string(),
            step_id,
            capability_id: String::new(),
            sequence,
            occurred_at: run.updated_at.clone(),
            provider: if run.runtime_provider.trim().is_empty() {
                "himind.workflow".to_string()
            } else {
                run.runtime_provider.clone()
            },
            event_type: RuntimeEventType::Error,
            payload: serde_json::json!({
                "background_failure": true,
                "error": reason,
            }),
        })?;
        Ok(true)
    }

    pub(crate) fn get_interaction(
        &self,
        interaction_id: &str,
    ) -> Result<Option<InteractionEnvelope>, Box<dyn Error>> {
        let connection = self.connection()?;
        let payload: Option<String> = connection
            .query_row(
                "SELECT payload_json
                 FROM local_interactions
                 WHERE interaction_id = ?1",
                params![interaction_id],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .as_deref()
            .map(InteractionEnvelope::decode_persisted)
            .transpose()
    }

    pub(crate) fn list_runs(&self, limit: usize) -> Result<Vec<LocalRun>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT payload_json
             FROM local_runs
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit.clamp(1, 500) as i64], |row| {
            row.get::<_, String>(0)
        })?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(LocalRun::decode_persisted(&row?)?);
        }
        Ok(runs)
    }

    /// Dispatch candidates are Workflow-owned queued runs, not the newest
    /// entries from every writer of this shared ledger. Filter before LIMIT
    /// so channel activity cannot starve an older queued Workflow forever.
    pub(crate) fn list_queued_workflow_runs(
        &self,
        limit: usize,
    ) -> Result<Vec<LocalRun>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT payload_json FROM local_runs
             WHERE status = 'queued'
               AND json_extract(payload_json, '$.source') = 'workflow'
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit.clamp(1, 500) as i64], |row| {
            row.get::<_, String>(0)
        })?;
        rows.map(|row| serde_json::from_str(&row?).map_err(Into::into))
            .collect()
    }

    pub(crate) fn acquire_run_lease(
        &self,
        run_id: &str,
        owner: &str,
        ttl_seconds: u64,
    ) -> Result<bool, Box<dyn Error>> {
        self.claim_run_lease(run_id, owner, ttl_seconds, RunLeaseClaim::Execute)
    }

    /// A completed private application can be read back immediately after
    /// its process exits. It still cannot displace any live owner and this
    /// claim is never handed to a sending path.
    #[cfg(windows)]
    pub(super) fn claim_private_implementation_readback(
        &self,
        run_id: &str,
        owner: &str,
    ) -> Result<bool, Box<dyn Error>> {
        self.claim_run_lease(
            run_id,
            owner,
            RUN_LEASE_TTL_SECONDS,
            RunLeaseClaim::FinalizePrivateImplementation,
        )
    }

    fn claim_run_recovery<'a>(
        &'a self,
        run_id: &'a str,
        claim: RunLeaseClaim,
    ) -> Result<Option<RunRecoveryLease<'a>>, Box<dyn Error>> {
        let owner = new_run_lease_owner();
        if !self.claim_run_lease(run_id, &owner, RUN_LEASE_TTL_SECONDS, claim)? {
            return Ok(None);
        }
        Ok(Some(RunRecoveryLease {
            ledger: self,
            run_id,
            owner,
        }))
    }

    fn claim_run_lease(
        &self,
        run_id: &str,
        owner: &str,
        ttl_seconds: u64,
        claim: RunLeaseClaim,
    ) -> Result<bool, Box<dyn Error>> {
        require_text("run lease owner", owner)?;
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT r.status, CAST(r.updated_at AS INTEGER), l.owner, l.expires_at, r.payload_json
                 FROM local_runs r LEFT JOIN local_run_leases l ON l.run_id = r.run_id
                 WHERE r.run_id = ?1",
                params![run_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((status, updated_at, previous_owner, expires_at, payload)) = row else {
            return Ok(false);
        };
        // Reading a shared ledger entry does not transfer execution ownership.
        // Check inside the claim transaction, before touching its lease. Keep
        // unknown origins/malformed payloads as errors rather than granting a
        // generic Workflow claim merely because the indexed status is eligible.
        let persisted = LocalRun::decode_persisted(&payload)?;
        if persisted.source == InteractionSource::Channel {
            return Ok(false);
        }
        let now = unix_now_i64();
        let eligible = match claim {
            RunLeaseClaim::Execute | RunLeaseClaim::Fail => {
                matches!(status.as_str(), "queued" | "running" | "waiting")
            }
            RunLeaseClaim::Recover { force } => {
                status == "running" && (force || expires_at.is_some_and(|expiry| expiry <= now))
            }
            #[cfg(windows)]
            RunLeaseClaim::FinalizePrivateImplementation => {
                matches!(status.as_str(), "running" | "waiting")
            }
            RunLeaseClaim::Abandon { grace_seconds } => {
                let age = if status == "queued" {
                    grace_seconds.max(0).saturating_mul(15)
                } else {
                    grace_seconds.max(0)
                };
                matches!(status.as_str(), "queued" | "running")
                    && updated_at <= now.saturating_sub(age)
            }
        };
        let ignore_expiry = matches!(
            claim,
            RunLeaseClaim::Recover { force: true } | RunLeaseClaim::Fail
        );
        #[cfg(windows)]
        let ignore_expiry =
            ignore_expiry || matches!(claim, RunLeaseClaim::FinalizePrivateImplementation);
        if !eligible
            || (!ignore_expiry && expires_at.is_some_and(|expiry| expiry > now))
            || previous_owner
                .as_deref()
                .is_some_and(lease_owner_process_alive)
        {
            return Ok(false);
        }
        // A delayed heartbeat does not revoke a live worker's authority.
        // A fresh acquisition never doubles as a renewal, even for the same PID.
        let expires_at = now.saturating_add(ttl_seconds.max(30) as i64);
        tx.execute(
            "INSERT INTO local_run_leases(run_id, owner, expires_at, heartbeat_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(run_id) DO UPDATE SET
                owner = excluded.owner,
                expires_at = excluded.expires_at,
                heartbeat_at = excluded.heartbeat_at",
            params![run_id, owner, expires_at, now],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn renew_run_lease(
        &self,
        run_id: &str,
        owner: &str,
        ttl_seconds: u64,
    ) -> Result<bool, Box<dyn Error>> {
        let now = unix_now_i64();
        let expires_at = now.saturating_add(ttl_seconds.max(30) as i64);
        let connection = self.connection()?;
        let changed = connection.execute(
            "UPDATE local_run_leases
             SET expires_at = ?3, heartbeat_at = ?4
             WHERE run_id = ?1 AND owner = ?2
               AND EXISTS (
                   SELECT 1 FROM local_runs r
                   WHERE r.run_id = local_run_leases.run_id
                     AND json_extract(r.payload_json, '$.source') IN (
                         'dashboard','dingtalk','mcp','acp','cli','cron','tauri','local','workflow'
                     )
               )",
            params![run_id, owner, expires_at, now],
        )?;
        Ok(changed > 0)
    }

    /// Return a single snapshot of the run and the matching unexpired lease.
    /// Reading the run and owner separately could validate two different states.
    pub(crate) fn get_run_under_live_lease(
        &self,
        run_id: &str,
        owner: &str,
    ) -> Result<Option<LocalRun>, Box<dyn Error>> {
        let payload: Option<String> = self
            .connection()?
            .query_row(
                "SELECT r.payload_json
                 FROM local_runs r JOIN local_run_leases l ON l.run_id=r.run_id
                 WHERE r.run_id=?1 AND l.owner=?2 AND l.expires_at>?3",
                params![run_id, owner, unix_now_i64()],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .as_deref()
            .map(LocalRun::decode_persisted)
            .transpose()
    }

    pub(crate) fn release_run_lease(
        &self,
        run_id: &str,
        owner: &str,
    ) -> Result<bool, Box<dyn Error>> {
        let connection = self.connection()?;
        let changed = connection.execute(
            "DELETE FROM local_run_leases
             WHERE run_id = ?1 AND owner = ?2
               AND EXISTS (
                   SELECT 1 FROM local_runs r
                   WHERE r.run_id = local_run_leases.run_id
                     AND json_extract(r.payload_json, '$.source') IN (
                         'dashboard','dingtalk','mcp','acp','cli','cron','tauri','local','workflow'
                     )
               )",
            params![run_id, owner],
        )?;
        Ok(changed > 0)
    }

    pub(crate) fn recover_running_runs(
        &self,
        force: bool,
        limit: usize,
    ) -> Result<Vec<LocalRun>, Box<dyn Error>> {
        let run_ids = if force {
            let connection = self.connection()?;
            let mut statement = connection.prepare(
                "SELECT local_runs.run_id
                 FROM local_runs
                 WHERE local_runs.status = 'running'
                   AND json_extract(local_runs.payload_json, '$.source') IS NOT 'channel'
                 ORDER BY local_runs.updated_at ASC
                 LIMIT ?1",
            )?;
            let rows = statement.query_map(params![limit.clamp(1, 100) as i64], |row| {
                row.get::<_, String>(0)
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        } else {
            let connection = self.connection()?;
            let mut statement = connection.prepare(
                "SELECT local_runs.run_id
                 FROM local_runs
                 JOIN local_run_leases
                   ON local_run_leases.run_id = local_runs.run_id
                 WHERE local_runs.status = 'running'
                   AND json_extract(local_runs.payload_json, '$.source') IS NOT 'channel'
                   AND local_run_leases.expires_at <= ?2
                 ORDER BY local_run_leases.expires_at ASC
                 LIMIT ?1",
            )?;
            let rows = statement
                .query_map(params![limit.clamp(1, 100) as i64, unix_now_i64()], |row| {
                    row.get::<_, String>(0)
                })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut recovered = Vec::new();
        for run_id in run_ids {
            let Some(_lease) =
                self.claim_run_recovery(&run_id, RunLeaseClaim::Recover { force })?
            else {
                continue;
            };
            let Some(mut run) = self.get_run(&run_id)? else {
                continue;
            };
            // 这个函数负责“恢复到可重跑”的状态，只处理正在运行的运行。
            if run.status != LocalRunStatus::Running {
                continue;
            }
            if self.hold_uncertain_mission_delivery(&mut run)? {
                recovered.push(run);
                continue;
            }
            let interrupted_step_id = run.current_step_id.clone();
            for step in &mut run.steps {
                if step.status == crate::agent_core_contracts::LocalStepStatus::Running {
                    step.status = crate::agent_core_contracts::LocalStepStatus::Pending;
                    step.started_at.clear();
                    step.finished_at.clear();
                    step.error.clear();
                }
            }
            run.status = LocalRunStatus::Queued;
            run.error = "workflow run recovered after lease expiry".to_string();
            run.current_step_id.clear();
            run.updated_at = unix_now_string();
            self.save_run(&run)?;
            let sequence = self.next_runtime_sequence(&run_id)?;
            self.append_event(&RuntimeEvent {
                schema_version: crate::agent_core_contracts::RUNTIME_EVENT_SCHEMA_VERSION
                    .to_string(),
                event_id: format!("{run_id}:recovery:{sequence}"),
                run_id: run_id.clone(),
                step_id: interrupted_step_id,
                capability_id: String::new(),
                sequence,
                occurred_at: run.updated_at.clone(),
                provider: run.runtime_provider.clone(),
                event_type: RuntimeEventType::Error,
                payload: serde_json::json!({"recovered": true}),
            })?;
            recovered.push(run);
        }
        Ok(recovered)
    }

    /// A start event is committed before the executor can receive the request.
    /// Match it against an outcome for the same attempt. Legacy start events
    /// lacked the attempt number, so an unmatched legacy start is ambiguous.
    pub(crate) fn hold_uncertain_mission_delivery(
        &self,
        run: &mut LocalRun,
    ) -> Result<bool, Box<dyn Error>> {
        self.hold_uncertain_mission_delivery_with_diagnostic(run, None)
    }

    /// Passive reconciliation uses the same boundary as startup recovery.
    /// Cancellation is a user decision, not a native delivery receipt.
    pub(crate) fn requires_mission_delivery_reconciliation(
        &self,
        run: &LocalRun,
    ) -> Result<bool, Box<dyn Error>> {
        // A caller may retain a pre-dispatch snapshot with attempt=0. Retry
        // admission must inspect the persisted attempt, including user pauses.
        let run = self
            .get_run(&run.run_id)?
            .ok_or("workflow run is missing from the ledger")?;
        if !run.is_mission_workflow() {
            return Ok(false);
        }
        let events = self.list_events(&run.run_id)?;
        Ok(run.steps.iter().any(|step| {
            unmatched_mission_delivery_start(&events, &step.step_id, step.attempt).is_some()
        }))
    }

    pub(crate) fn hold_uncertain_mission_delivery_with_diagnostic(
        &self,
        run: &mut LocalRun,
        diagnostic: Option<&crate::agent_core_contracts::PrivateMissionSendError>,
    ) -> Result<bool, Box<dyn Error>> {
        let user_paused = run.status == LocalRunStatus::Waiting && run.pause_kind.is_user_pause();
        if !(matches!(run.status, LocalRunStatus::Running | LocalRunStatus::Queued) || user_paused)
            || !run.is_mission_workflow()
            || !run.steps.iter().any(|step| step.attempt > 0)
        {
            return Ok(false);
        }
        let events = self.list_events(&run.run_id)?;
        for step in &mut run.steps {
            if step.attempt == 0 {
                continue;
            }
            let attempt = u64::from(step.attempt);
            let Some(start) =
                unmatched_mission_delivery_start(&events, &step.step_id, step.attempt)
            else {
                continue;
            };
            // A user pause is normally honored at the next step boundary.
            // The private transport's committed start still requires
            // reconciliation, even if the user paused during its send.
            if user_paused && start.payload["delivery_mode"] != "private_proposal_v1" {
                continue;
            }
            let request_id = format!("{}:{}:{attempt}", run.run_id, step.step_id);
            let reason = format!(
                "{}：执行器可能已接收请求。请先核对原执行记录和隔离工作区。请求 ID {request_id}",
                LocalRun::DELIVERY_UNCERTAIN,
            );
            step.status = LocalStepStatus::Waiting;
            step.error = reason.clone();
            run.status = LocalRunStatus::Waiting;
            run.pause_kind = RunPauseKind::External;
            run.current_step_id = step.step_id.clone();
            run.error = reason.clone();
            run.updated_at = unix_now_string();
            let mut event = RuntimeEvent {
                schema_version: crate::agent_core_contracts::RUNTIME_EVENT_SCHEMA_VERSION
                    .to_string(),
                event_id: format!("{request_id}:delivery-uncertain"),
                run_id: run.run_id.clone(),
                step_id: step.step_id.clone(),
                capability_id: step.capability_id.clone(),
                sequence: self.next_runtime_sequence(&run.run_id)?,
                occurred_at: run.updated_at.clone(),
                provider: start.provider.clone(),
                event_type: RuntimeEventType::Error,
                payload: serde_json::json!({
                    "error": reason,
                    "delivery_state": "uncertain",
                    "manual_takeover_required": true,
                    "runtime_attempt": attempt,
                    "request_id": request_id,
                    "last_evidence_event_id": start.event_id,
                }),
            };
            if let Some(diagnostic) = diagnostic {
                diagnostic.append_to(&mut event.payload);
            }
            // Write the recovery event first. If the host dies before saving
            // the snapshot, the next pass sees the same original evidence.
            if !events
                .iter()
                .any(|existing| existing.event_id == event.event_id)
            {
                self.append_event(&event)?;
            }
            self.save_run(run)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// 把「进程已经消失」的运行收尾为 failed。
    ///
    /// 运行期间持有租约，进程活着会不断续租；租约过期就说明执行者已经不在了。
    /// `recover_running_runs` 把这类运行改回 `queued`（等人工 dispatch），但没人
    /// dispatch 时它同样是个不会结束的僵尸状态 —— 界面上会一直显示“排队中”。
    /// 这里给出诚实的终态：失败 + 明确原因，需要重跑就重新发起。
    ///
    /// `grace_seconds` 用于避开刚启动、还没来得及取租约的运行。
    pub(crate) fn abandon_stale_runs(
        &self,
        reason: &str,
        grace_seconds: i64,
        limit: usize,
    ) -> Result<Vec<LocalRun>, Box<dyn Error>> {
        let now = unix_now_i64();
        let run_ids = {
            let connection = self.connection()?;
            let mut statement = connection.prepare(
                "SELECT local_runs.run_id
                 FROM local_runs
                 LEFT JOIN local_run_leases
                   ON local_run_leases.run_id = local_runs.run_id
                 WHERE local_runs.status IN ('running', 'queued')
                   AND json_extract(local_runs.payload_json, '$.source') IS NOT 'channel'
                   AND (
                     local_run_leases.run_id IS NULL
                     OR local_run_leases.expires_at <= ?2
                   )
                   -- queued 可能正等着被 dispatch：给更长的宽限期，避免误杀排队中的运行。
                   AND (
                     local_runs.status = 'running'
                     OR CAST(local_runs.updated_at AS INTEGER) <= ?4
                   )
                   AND CAST(local_runs.updated_at AS INTEGER) <= ?3
                 ORDER BY local_runs.updated_at ASC
                 LIMIT ?1",
            )?;
            let rows = statement.query_map(
                params![
                    limit.clamp(1, 500) as i64,
                    now,
                    now.saturating_sub(grace_seconds.max(0)),
                    now.saturating_sub(grace_seconds.max(0).saturating_mul(15)),
                ],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut abandoned = Vec::new();
        for run_id in run_ids {
            let Some(_lease) =
                self.claim_run_recovery(&run_id, RunLeaseClaim::Abandon { grace_seconds })?
            else {
                continue;
            };
            let Some(mut run) = self.get_run(&run_id)? else {
                continue;
            };
            // queued 也在这里收尾：被 recover 过、又没人 dispatch 的运行同样是僵尸。
            if !matches!(run.status, LocalRunStatus::Running | LocalRunStatus::Queued) {
                continue;
            }
            if self.hold_uncertain_mission_delivery(&mut run)? {
                continue;
            }
            for step in &mut run.steps {
                if step.status == crate::agent_core_contracts::LocalStepStatus::Running {
                    step.status = crate::agent_core_contracts::LocalStepStatus::Failed;
                    step.finished_at = unix_now_string();
                    step.error = reason.to_string();
                } else if step.status == crate::agent_core_contracts::LocalStepStatus::Pending
                    && run.status == LocalRunStatus::Queued
                {
                    // 排队中且长期没人调度的步骤：标成跳过，别让它看起来还会执行。
                    step.status = crate::agent_core_contracts::LocalStepStatus::Skipped;
                    step.finished_at = unix_now_string();
                    step.error = reason.to_string();
                }
            }
            run.status = LocalRunStatus::Failed;
            run.error = reason.to_string();
            run.current_step_id.clear();
            run.updated_at = unix_now_string();
            self.save_run(&run)?;
            let sequence = self.next_runtime_sequence(&run_id)?;
            self.append_event(&RuntimeEvent {
                schema_version: crate::agent_core_contracts::RUNTIME_EVENT_SCHEMA_VERSION
                    .to_string(),
                event_id: format!("{run_id}:abandoned:{sequence}"),
                run_id: run_id.clone(),
                step_id: String::new(),
                capability_id: String::new(),
                sequence,
                occurred_at: run.updated_at.clone(),
                provider: run.runtime_provider.clone(),
                event_type: RuntimeEventType::Error,
                payload: serde_json::json!({
                    "abandoned": true,
                    "reason": reason,
                }),
            })?;
            abandoned.push(run);
        }
        Ok(abandoned)
    }

    pub(crate) fn append_event(&self, event: &RuntimeEvent) -> Result<bool, Box<dyn Error>> {
        let mut connection = self.connection()?;
        // append_event also reads run existence before inserting. Acquire the
        // write lock up front for the same reason as save_run.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = Self::append_event_in(&transaction, event)?;
        transaction.commit()?;
        Ok(inserted)
    }

    pub(crate) fn append_event_in(
        transaction: &Transaction<'_>,
        event: &RuntimeEvent,
    ) -> Result<bool, Box<dyn Error>> {
        event.validate().map_err(std::io::Error::other)?;
        let payload = serde_json::to_string(event)?;
        let run_exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_runs WHERE run_id = ?1)",
            params![event.run_id],
            |row| row.get(0),
        )?;
        if !run_exists {
            return Err(std::io::Error::other("runtime event run does not exist").into());
        }

        let existing_payload: Option<String> = transaction
            .query_row(
                "SELECT payload_json FROM runtime_events WHERE event_id = ?1",
                params![event.event_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing_payload) = existing_payload {
            if existing_payload != payload {
                return Err(std::io::Error::other(
                    "runtime event id conflicts with persisted data",
                )
                .into());
            }
            return Ok(false);
        }

        let sequence_owner: Option<String> = transaction
            .query_row(
                "SELECT event_id
                 FROM runtime_events
                 WHERE run_id = ?1 AND sequence = ?2",
                params![event.run_id, event.sequence as i64],
                |row| row.get(0),
            )
            .optional()?;
        if sequence_owner
            .as_deref()
            .is_some_and(|value| value != event.event_id)
        {
            return Err(std::io::Error::other("runtime event sequence is already occupied").into());
        }

        transaction.execute(
            "INSERT INTO runtime_events(
                event_id,
                run_id,
                step_id,
                capability_id,
                sequence,
                provider,
                event_type,
                occurred_at,
                payload_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                event.event_id,
                event.run_id,
                event.step_id,
                event.capability_id,
                event.sequence as i64,
                event.provider,
                serde_json::to_value(&event.event_type)?
                    .as_str()
                    .unwrap_or_default(),
                event.occurred_at,
                payload,
            ],
        )?;
        Ok(true)
    }

    pub(crate) fn list_events(&self, run_id: &str) -> Result<Vec<RuntimeEvent>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT payload_json
             FROM runtime_events
             WHERE run_id = ?1
             ORDER BY sequence ASC",
        )?;
        let rows = statement.query_map(params![run_id], |row| row.get::<_, String>(0))?;
        let mut events = Vec::new();
        for row in rows {
            events.push(serde_json::from_str(&row?)?);
        }
        Ok(events)
    }

    pub(crate) fn next_runtime_sequence(&self, run_id: &str) -> Result<u64, Box<dyn Error>> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sequence = Self::next_runtime_sequence_in(&transaction, run_id)?;
        transaction.commit()?;
        Ok(sequence)
    }

    pub(crate) fn next_runtime_sequence_in(
        transaction: &Transaction<'_>,
        run_id: &str,
    ) -> Result<u64, Box<dyn Error>> {
        let run_exists: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_runs WHERE run_id = ?1)",
            params![run_id],
            |row| row.get(0),
        )?;
        if !run_exists {
            return Err(std::io::Error::other("runtime event run does not exist").into());
        }
        let next: i64 = transaction.query_row(
            "INSERT INTO runtime_sequence_allocations(run_id, next_sequence)
             VALUES (?1, 1)
             ON CONFLICT(run_id) DO UPDATE
                SET next_sequence = runtime_sequence_allocations.next_sequence + 1
             RETURNING next_sequence",
            params![run_id],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(next).unwrap_or(u64::MAX))
    }

    pub(crate) fn enqueue_projection(
        &self,
        projection_type: &str,
        aggregate_id: &str,
        dedupe_key: &str,
        payload: &Value,
    ) -> Result<i64, Box<dyn Error>> {
        require_text("projection_type", projection_type)?;
        require_text("dedupe_key", dedupe_key)?;
        if projection_type == "run_projection"
            && crate::agent_core_contracts::channel_projection_is_local(payload)
        {
            return Err("CHANNEL_PROJECTION_LOCAL_ONLY".into());
        }
        let payload = serde_json::to_string(payload)?;
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT INTO projection_outbox(
                projection_type,
                aggregate_id,
                dedupe_key,
                payload_json,
                status,
                attempts,
                next_attempt_at,
                last_error,
                created_at,
                updated_at
             ) VALUES (?1, ?2, ?3, ?4, 'pending', 0, '', '', ?5, ?5)
             ON CONFLICT(dedupe_key) DO UPDATE SET
                projection_type = excluded.projection_type,
                aggregate_id = excluded.aggregate_id,
                payload_json = excluded.payload_json,
                status = CASE
                    WHEN projection_outbox.payload_json = excluded.payload_json
                         AND projection_outbox.status = 'projected'
                    THEN 'projected'
                    ELSE 'pending'
                END,
                attempts = CASE
                    WHEN projection_outbox.payload_json = excluded.payload_json
                    THEN projection_outbox.attempts
                    ELSE 0
                END,
                next_attempt_at = '',
                last_error = CASE
                    WHEN projection_outbox.payload_json = excluded.payload_json
                    THEN projection_outbox.last_error
                    ELSE ''
                END,
                updated_at = excluded.updated_at",
            params![
                projection_type,
                aggregate_id,
                dedupe_key,
                payload,
                unix_now_string(),
            ],
        )?;
        let id = transaction.query_row(
            "SELECT id FROM projection_outbox WHERE dedupe_key = ?1",
            params![dedupe_key],
            |row| row.get(0),
        )?;
        transaction.commit()?;
        Ok(id)
    }

    pub(crate) fn pending_projections(
        &self,
        limit: usize,
    ) -> Result<Vec<ProjectionOutboxRecord>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT id,
                    projection_type,
                    aggregate_id,
                    dedupe_key,
                    payload_json,
                    status,
                    attempts,
                    next_attempt_at,
                    last_error
             FROM projection_outbox
             WHERE status = 'pending'
             ORDER BY id ASC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit.clamp(1, 500) as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (
                id,
                projection_type,
                aggregate_id,
                dedupe_key,
                payload,
                status,
                attempts,
                next_attempt_at,
                last_error,
            ) = row?;
            records.push(ProjectionOutboxRecord {
                id,
                projection_type,
                aggregate_id,
                dedupe_key,
                payload: serde_json::from_str(&payload)?,
                status,
                attempts: attempts.max(0) as u32,
                next_attempt_at,
                last_error,
            });
        }
        Ok(records)
    }

    pub(crate) fn projections_for_aggregate(
        &self,
        aggregate_id: &str,
        limit: usize,
    ) -> Result<Vec<ProjectionOutboxRecord>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT id,
                    projection_type,
                    aggregate_id,
                    dedupe_key,
                    payload_json,
                    status,
                    attempts,
                    next_attempt_at,
                    last_error
             FROM projection_outbox
             WHERE aggregate_id = ?1
             ORDER BY id DESC
             LIMIT ?2",
        )?;
        let rows =
            statement.query_map(params![aggregate_id, limit.clamp(1, 500) as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                ))
            })?;
        let mut records = Vec::new();
        for row in rows {
            let (
                id,
                projection_type,
                aggregate_id,
                dedupe_key,
                payload,
                status,
                attempts,
                next_attempt_at,
                last_error,
            ) = row?;
            records.push(ProjectionOutboxRecord {
                id,
                projection_type,
                aggregate_id,
                dedupe_key,
                payload: serde_json::from_str(&payload)?,
                status,
                attempts: attempts.max(0) as u32,
                next_attempt_at,
                last_error,
            });
        }
        Ok(records)
    }

    pub(crate) fn projection_outbox_summary(
        &self,
    ) -> Result<ProjectionOutboxSummary, Box<dyn Error>> {
        let connection = self.connection()?;
        let total = connection.query_row("SELECT COUNT(*) FROM projection_outbox", [], |row| {
            row.get::<_, i64>(0)
        })?;
        let pending = connection.query_row(
            "SELECT COUNT(*) FROM projection_outbox WHERE status = 'pending'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let retrying = connection.query_row(
            "SELECT COUNT(*) FROM projection_outbox WHERE status = 'pending' AND attempts > 0",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let projected = connection.query_row(
            "SELECT COUNT(*) FROM projection_outbox WHERE status = 'projected'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let dead_letter = connection.query_row(
            "SELECT COUNT(*) FROM projection_outbox WHERE status = 'dead_letter'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let oldest_pending_at = connection
            .query_row(
                "SELECT updated_at FROM projection_outbox
                 WHERE status = 'pending'
                 ORDER BY updated_at ASC, id ASC
                 LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_default();
        let last_error = connection
            .query_row(
                "SELECT last_error FROM projection_outbox
                 WHERE last_error <> ''
                 ORDER BY updated_at DESC, id DESC
                 LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_default();
        Ok(ProjectionOutboxSummary {
            total: total.max(0) as u64,
            pending: pending.max(0) as u64,
            retrying: retrying.max(0) as u64,
            projected: projected.max(0) as u64,
            dead_letter: dead_letter.max(0) as u64,
            oldest_pending_at,
            last_error,
        })
    }

    pub(crate) fn mark_projection_projected(&self, id: i64) -> Result<(), Box<dyn Error>> {
        let connection = self.connection()?;
        connection.execute(
            "UPDATE projection_outbox
             SET status = 'projected',
                 last_error = '',
                 next_attempt_at = '',
                 updated_at = ?2
             WHERE id = ?1",
            params![id, unix_now_string()],
        )?;
        Ok(())
    }

    pub(crate) fn mark_projection_failed(
        &self,
        id: i64,
        error: &str,
        next_attempt_at: &str,
    ) -> Result<(), Box<dyn Error>> {
        let connection = self.connection()?;
        connection.execute(
            "UPDATE projection_outbox
             SET status = 'pending',
                 attempts = attempts + 1,
                 next_attempt_at = ?2,
                 last_error = ?3,
                 updated_at = ?4
             WHERE id = ?1",
            params![id, next_attempt_at, error, unix_now_string()],
        )?;
        Ok(())
    }

    pub(crate) fn mark_projection_dead_letter(
        &self,
        id: i64,
        error: &str,
    ) -> Result<(), Box<dyn Error>> {
        let connection = self.connection()?;
        connection.execute(
            "UPDATE projection_outbox
             SET status = 'dead_letter',
                 attempts = attempts + 1,
                 next_attempt_at = '',
                 last_error = ?2,
                 updated_at = ?3
             WHERE id = ?1",
            params![id, error, unix_now_string()],
        )?;
        Ok(())
    }

    pub(crate) fn requeue_dead_letter_projections_with_error_fragment(
        &self,
        error_fragment: &str,
    ) -> Result<usize, Box<dyn Error>> {
        self.requeue_dead_letter_projections(Some(error_fragment))
    }

    /// 重投死信：`None` 覆盖全部死信，`Some(片段)` 只覆盖 `last_error` 命中该片段的记录。
    ///
    /// 重投只把记录放回待发队列并清零重试计数，不修改内容；若故障仍未修复，记录会重新落回死信，
    /// 因此调用方不需要担心「重投即丢数据」。
    pub(crate) fn requeue_dead_letter_projections(
        &self,
        error_fragment: Option<&str>,
    ) -> Result<usize, Box<dyn Error>> {
        let fragment = match error_fragment {
            None => None,
            Some(value) => match value.trim() {
                "" => return Ok(0),
                trimmed => Some(trimmed),
            },
        };
        let connection = self.connection()?;
        let changed = match fragment {
            Some(fragment) => connection.execute(
                "UPDATE projection_outbox
                 SET status = 'pending',
                     attempts = 0,
                     next_attempt_at = '',
                     last_error = '',
                     updated_at = ?2
                 WHERE status = 'dead_letter'
                   AND instr(last_error, ?1) > 0",
                params![fragment, unix_now_string()],
            )?,
            None => connection.execute(
                "UPDATE projection_outbox
                 SET status = 'pending',
                     attempts = 0,
                     next_attempt_at = '',
                     last_error = '',
                     updated_at = ?1
                 WHERE status = 'dead_letter'",
                params![unix_now_string()],
            )?,
        };
        Ok(changed)
    }

    /// 死信按错误归组，供 CLI 与界面回答「同步失败卡在哪一类原因上」。
    pub(crate) fn dead_letter_projection_groups(
        &self,
        limit: usize,
    ) -> Result<Vec<ProjectionDeadLetterGroup>, Box<dyn Error>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(
            "SELECT last_error,
                    COUNT(*),
                    MIN(updated_at),
                    MAX(updated_at)
             FROM projection_outbox
             WHERE status = 'dead_letter'
             GROUP BY last_error
             ORDER BY COUNT(*) DESC, last_error ASC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit.clamp(1, 20) as i64], |row| {
            Ok(ProjectionDeadLetterGroup {
                last_error: row.get(0)?,
                count: row.get::<_, i64>(1)?.max(0) as u64,
                oldest_at: row.get(2)?,
                newest_at: row.get(3)?,
            })
        })?;
        let mut groups = Vec::new();
        for row in rows {
            groups.push(row?);
        }
        Ok(groups)
    }

    fn connection(&self) -> Result<Connection, Box<dyn Error>> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(self.busy_timeout)?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        let key = self
            .path
            .canonicalize()
            .unwrap_or_else(|_| self.path.clone());
        let mut initialized = INITIALIZED_LEDGERS
            .lock()
            .map_err(|_| std::io::Error::other("local ledger initialization lock is poisoned"))?;
        if !initialized.contains(&key) {
            if !self.path.is_file() {
                if let Err(error) = connection.execute_batch("PRAGMA journal_mode = WAL;") {
                    if !is_sqlite_busy(&error) {
                        return Err(error.into());
                    }
                }
            }
            initialize_schema(&connection)?;
            initialized.insert(key);
        }
        drop(initialized);
        Ok(connection)
    }
}

fn initialize_schema(connection: &Connection) -> Result<(), Box<dyn Error>> {
    connection.pragma_update(None, "foreign_keys", "ON")?;
    // Group schema DDL so the first connection performs one durable commit
    // while other readers are waiting for initialization.
    let schema = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    schema.execute_batch(
        "CREATE TABLE IF NOT EXISTS local_schema_migrations(
            version INTEGER PRIMARY KEY
         );
         CREATE TABLE IF NOT EXISTS channel_workflow_deliveries(
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL UNIQUE,
            rule_id TEXT NOT NULL,
            rule_revision INTEGER NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('queued','upload_unknown','accepted')),
            target_json TEXT NOT NULL,
            receipt_json TEXT
         );
         CREATE TABLE IF NOT EXISTS channel_workflow_events(
            request_id TEXT NOT NULL,
            rule_id TEXT NOT NULL,
            delivery_id TEXT NOT NULL REFERENCES channel_workflow_deliveries(id),
            PRIMARY KEY(request_id,rule_id)
         );
         CREATE TABLE IF NOT EXISTS channel_workflow_intents(
            request_id TEXT NOT NULL,
            rule_id TEXT NOT NULL,
            revision INTEGER NOT NULL,
            intent_json TEXT NOT NULL,
            PRIMARY KEY(request_id,rule_id,revision)
         );
         CREATE TABLE IF NOT EXISTS local_interactions(
            interaction_id TEXT PRIMARY KEY,
            correlation_id TEXT NOT NULL,
            idempotency_key TEXT NOT NULL UNIQUE,
            source TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            created_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS local_runs(
            run_id TEXT PRIMARY KEY,
            interaction_id TEXT NOT NULL,
            parent_run_id TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL,
            runtime_provider TEXT NOT NULL DEFAULT '',
            workspace_ref TEXT NOT NULL DEFAULT '',
            current_step_id TEXT NOT NULL DEFAULT '',
            payload_json TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_local_runs_interaction
            ON local_runs(interaction_id);
         CREATE INDEX IF NOT EXISTS idx_local_runs_status_updated
            ON local_runs(status, updated_at DESC);
         CREATE TABLE IF NOT EXISTS managed_sessions(
            session_id TEXT PRIMARY KEY,
            runtime_provider TEXT NOT NULL,
            provider_session_id TEXT NOT NULL,
            history_session_id TEXT UNIQUE,
            workspace_ref TEXT NOT NULL DEFAULT '',
            project_id TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(runtime_provider, provider_session_id)
         );
         CREATE INDEX IF NOT EXISTS idx_managed_sessions_project_updated
            ON managed_sessions(project_id, updated_at DESC);
         CREATE INDEX IF NOT EXISTS idx_managed_sessions_recent
            ON managed_sessions(CAST(updated_at AS INTEGER) DESC, session_id ASC);
         CREATE TABLE IF NOT EXISTS managed_session_segments(
            root_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            number INTEGER NOT NULL,
            internal_id TEXT NOT NULL UNIQUE REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            activation_request TEXT NOT NULL,
            PRIMARY KEY(root_id, number)
         );
         CREATE TABLE IF NOT EXISTS managed_session_switches(
            root_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            intent_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_switch_prompts(
            request_id TEXT PRIMARY KEY,
            root_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            input_sha256 TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_service_selection(
            root_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            route_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_service_route(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            route_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_service_acceptance(
            root_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            request_id TEXT NOT NULL,
            route_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_completion(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            completed_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_delivery(
            session_id TEXT PRIMARY KEY REFERENCES managed_session_completion(session_id) ON DELETE CASCADE,
            summary TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_execution_access(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            execution_access TEXT NOT NULL CHECK(execution_access IN ('workspace_tools','workspace_tools_unelevated','read_only','workspace_write','full_access','approval_required'))
         );
         CREATE TABLE IF NOT EXISTS managed_session_executors(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            binding_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_next_access(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            execution_access TEXT NOT NULL CHECK(execution_access IN ('read_only','workspace_write','full_access'))
         );
         CREATE TABLE IF NOT EXISTS managed_session_access_changes(
            id INTEGER PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            previous_access TEXT NOT NULL,
            execution_access TEXT NOT NULL,
            changed_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_turn_access(
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            provider_request_id TEXT NOT NULL,
            execution_access TEXT NOT NULL,
            PRIMARY KEY(session_id,provider_request_id)
         );
         CREATE TABLE IF NOT EXISTS managed_session_organization(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            title TEXT,
            pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
            archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
            updated_at TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_managed_session_pinned
            ON managed_session_organization(session_id) WHERE pinned=1;
         CREATE INDEX IF NOT EXISTS idx_managed_session_archived
            ON managed_session_organization(session_id) WHERE archived=1;
         CREATE TABLE IF NOT EXISTS managed_session_deletions(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS managed_session_recovery_deletion_log(
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            deleted_at_ms INTEGER NOT NULL,
            reason TEXT NOT NULL,
            PRIMARY KEY(session_id,deleted_at_ms)
         );
         CREATE TABLE IF NOT EXISTS managed_session_side_chats(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            source_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            inherited_turns TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_managed_side_chats_source ON managed_session_side_chats(source_id);
         CREATE TABLE IF NOT EXISTS managed_session_branches(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            source_id TEXT NOT NULL REFERENCES managed_sessions(session_id),
            boundary_turn TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_managed_branches_source ON managed_session_branches(source_id);
         CREATE TABLE IF NOT EXISTS managed_session_history_revert(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            request_id TEXT NOT NULL UNIQUE
         );
         CREATE TABLE IF NOT EXISTS managed_session_reverted_turns(
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            turn_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            PRIMARY KEY(session_id,turn_id)
         );
         CREATE TABLE IF NOT EXISTS managed_session_events(
            session_id TEXT NOT NULL REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            sequence INTEGER NOT NULL,
            provider_event_id TEXT NOT NULL,
            observed_at TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            PRIMARY KEY(session_id, sequence),
            UNIQUE(session_id, provider_event_id)
         );
         CREATE INDEX IF NOT EXISTS idx_managed_events_first_title
            ON managed_session_events(session_id, sequence, substr(json_extract(payload_json,'$.payload.content'),1,80))
            WHERE CASE WHEN json_valid(payload_json)
                   THEN json_extract(payload_json,'$.event_type')='message.user' ELSE 0 END;
         DROP INDEX IF EXISTS idx_managed_events_user_title;
         CREATE INDEX IF NOT EXISTS idx_managed_events_turn_started
            ON managed_session_events(session_id, sequence)
            WHERE CASE WHEN json_valid(payload_json)
                   THEN json_extract(payload_json,'$.event_type')='turn.started' ELSE 0 END;
         CREATE TABLE IF NOT EXISTS managed_session_checkpoints(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            provider_sequence INTEGER NOT NULL,
            projection_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_stream_states(
            session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
            state TEXT NOT NULL,
            last_error TEXT NOT NULL,
            updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS managed_session_requests(
            request_id TEXT PRIMARY KEY,
            operation TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            state TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS local_run_leases(
            run_id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            heartbeat_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_local_run_leases_expiry
            ON local_run_leases(expires_at);
         CREATE TABLE IF NOT EXISTS runtime_events(
            event_id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES local_runs(run_id) ON DELETE CASCADE,
            step_id TEXT NOT NULL DEFAULT '',
            capability_id TEXT NOT NULL DEFAULT '',
            sequence INTEGER NOT NULL,
            provider TEXT NOT NULL,
            event_type TEXT NOT NULL,
            occurred_at TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            UNIQUE(run_id, sequence)
         );
         CREATE TABLE IF NOT EXISTS runtime_sequence_allocations(
            run_id TEXT PRIMARY KEY,
            next_sequence INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_runtime_events_run_sequence
            ON runtime_events(run_id, sequence);
         CREATE TABLE IF NOT EXISTS projection_outbox(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            projection_type TEXT NOT NULL,
            aggregate_id TEXT NOT NULL DEFAULT '',
            dedupe_key TEXT NOT NULL UNIQUE,
            payload_json TEXT NOT NULL,
            status TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            next_attempt_at TEXT NOT NULL DEFAULT '',
            last_error TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_projection_outbox_status
            ON projection_outbox(status, next_attempt_at, id);",
    )?;

    // Additive private table, like the other ledger tables above. Existing
    // schema-8 ledgers must get it even after the sequence backfill ran.
    schema.execute_batch(mission_proposals::SCHEMA)?;
    schema.execute_batch(workflow_executor::SCHEMA)?;
    schema.execute_batch(personal_chat_selection::SCHEMA)?;
    schema.execute_batch(session_usage::SCHEMA)?;
    schema.execute_batch(channel_records::STREAM_METADATA_SCHEMA)?;
    schema.execute_batch(desktop_im_inbox::SCHEMA)?;
    schema.commit()?;

    migrate_managed_session_execution_access(connection)?;

    let migration_applied: bool = connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM local_schema_migrations WHERE version = ?1
         )",
        params![SCHEMA_VERSION],
        |row| row.get(0),
    )?;
    if migration_applied {
        return personal_mission_request_store::ensure_executor_source_session(connection);
    }

    let transaction = connection.unchecked_transaction()?;
    channel_records::migrate(&transaction)?;
    channel_bindings::migrate(&transaction)?;
    channel_session_profiles::migrate(&transaction)?;
    weixin_provisioning::migrate(&transaction)?;
    channel_work_queue::migrate(&transaction)?;
    managed_session_inbox::migrate(&transaction)?;
    session_image_drafts::migrate(&transaction)?;
    channel_workspace_grants::migrate(&transaction)?;
    personal_mission_request_store::migrate(&transaction)?;
    personal_mission_query::migrate(&transaction)?;
    personal_mission_response::migrate(&transaction)?;
    weixin_respond_grants::migrate(&transaction)?;
    weixin_interrupt_grants::migrate(&transaction)?;
    personal_turn_control::migrate(&transaction)?;
    personal_turn_control_reply::migrate(&transaction)?;
    let inserted = transaction.execute(
        "INSERT OR IGNORE INTO local_schema_migrations(version) VALUES (?1)",
        params![SCHEMA_VERSION],
    )?;
    if inserted > 0 {
        channel_records::backfill_weixin_send_slots(&transaction)?;
        transaction.execute(
            "INSERT OR IGNORE INTO runtime_sequence_allocations(run_id, next_sequence)
             SELECT run_id, COALESCE(MAX(sequence), -1) + 1
             FROM runtime_events
             GROUP BY run_id",
            [],
        )?;
    }
    transaction.commit()?;
    personal_mission_request_store::ensure_executor_source_session(connection)
}

/// Upgrade only the private access table's CHECK contract, in one transaction.
/// Existing bindings keep their exact values; missing rows remain text-only.
/// This runs even for ledgers whose historical sequence migration already ran.
fn migrate_managed_session_execution_access(connection: &Connection) -> Result<(), Box<dyn Error>> {
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let sql: String = transaction.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='managed_session_execution_access'",
        [], |row| row.get(0),
    )?;
    if [
        "'read_only'",
        "'workspace_write'",
        "'full_access'",
        "'approval_required'",
    ]
    .iter()
    .any(|mode| !sql.contains(mode))
    {
        // Rebuilding the table drops its indexes and triggers, including the
        // personal chat access guards. Restore their original definitions in
        // this transaction so reopening an existing ledger retains its policy.
        let schema_objects = transaction
            .prepare(
                "SELECT sql FROM sqlite_master WHERE tbl_name='managed_session_execution_access'
                 AND type IN ('index','trigger') AND sql IS NOT NULL ORDER BY type,name",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        transaction.execute_batch(
            "CREATE TABLE managed_session_execution_access_upgrade(
                session_id TEXT PRIMARY KEY REFERENCES managed_sessions(session_id) ON DELETE CASCADE,
                execution_access TEXT NOT NULL CHECK(execution_access IN
                    ('workspace_tools','workspace_tools_unelevated','read_only','workspace_write','full_access','approval_required'))
             );
             INSERT INTO managed_session_execution_access_upgrade(session_id,execution_access)
                SELECT session_id,execution_access FROM managed_session_execution_access;
             DROP TABLE managed_session_execution_access;
             ALTER TABLE managed_session_execution_access_upgrade
                RENAME TO managed_session_execution_access;",
        )?;
        for definition in schema_objects {
            transaction.execute_batch(&definition)?;
        }
    }
    transaction.commit()?;
    Ok(())
}

fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

fn require_text(name: &str, value: &str) -> Result<(), Box<dyn Error>> {
    if value.trim().is_empty() {
        return Err(std::io::Error::other(format!("{name} is required")).into());
    }
    Ok(())
}

fn unix_now_string() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

fn unix_now_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or_default()
}

fn lease_owner_process_alive(owner: &str) -> bool {
    owner
        .strip_prefix("workflow-pid-")
        .and_then(|rest| rest.split('-').next())
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(crate::mcp_ipc::process_is_alive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_core_contracts::{
        InteractionSource, InteractionTransport, LocalApprovalStatus, LocalRunApproval,
        LocalRunArtifact, LocalRunParentKind, LocalRunStatus, LocalRunStep, LocalStepStatus,
        RuntimeEventType, INTERACTION_ENVELOPE_SCHEMA_VERSION, LOCAL_RUN_SCHEMA_VERSION,
        RUNTIME_EVENT_SCHEMA_VERSION, RUN_PROJECTION_SCHEMA_VERSION,
    };
    use serde_json::json;
    use std::time::Instant;

    fn ledger() -> LocalRunLedger {
        let root = std::env::temp_dir().join(format!(
            "himind-local-runs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE))
    }

    fn interaction() -> InteractionEnvelope {
        serde_json::from_value(json!({
            "schema_version": INTERACTION_ENVELOPE_SCHEMA_VERSION,
            "interaction_id": "int-1",
            "correlation_id": "corr-1",
            "idempotency_key": "idem-1",
            "source": "mcp",
            "transport": "stdio",
            "principal": {"local_principal_id": "ai-client:codex"},
            "agent_id": "agent-1",
            "created_at": "2026-09-16T00:00:00Z"
        }))
        .unwrap()
    }

    fn run(status: LocalRunStatus) -> LocalRun {
        LocalRun {
            schema_version: LOCAL_RUN_SCHEMA_VERSION.to_string(),
            run_id: "run-1".to_string(),
            interaction_id: "int-1".to_string(),
            parent_run_id: String::new(),
            parent_kind: LocalRunParentKind::Unspecified,
            source: InteractionSource::Mcp,
            transport: InteractionTransport::Stdio,
            status,
            runtime_provider: "himind.builtin".to_string(),
            workspace_ref: "F:/workspace".to_string(),
            current_step_id: "step-1".to_string(),
            pause_kind: crate::agent_core_contracts::RunPauseKind::None,
            completion_mode: "full".to_string(),
            execution_plan: None,
            steps: vec![LocalRunStep {
                step_id: "step-1".to_string(),
                title: "Inspect".to_string(),
                status: LocalStepStatus::Running,
                capability_id: "workspace.inspect".to_string(),
                runtime_provider: String::new(),
                model: String::new(),
                role_id: String::new(),
                attempt: 1,
                started_at: String::new(),
                finished_at: String::new(),
                error: String::new(),
            }],
            approvals: vec![LocalRunApproval {
                approval_id: "approval-1".to_string(),
                capability_id: "workspace.inspect".to_string(),
                risk_level: "R2".to_string(),
                status: LocalApprovalStatus::Pending,
                owner: "agent".to_string(),
                expires_at: String::new(),
            }],
            artifacts: vec![LocalRunArtifact {
                artifact_id: "artifact-1".to_string(),
                artifact_type: "report".to_string(),
                name: "report.json".to_string(),
                uri: String::new(),
                sha256: String::new(),
                size_bytes: 0,
            }],
            usage: None,
            error: String::new(),
            created_at: "2026-09-16T00:00:00Z".to_string(),
            updated_at: "2026-09-16T00:00:01Z".to_string(),
        }
    }

    fn event(event_id: &str, sequence: u64) -> RuntimeEvent {
        RuntimeEvent {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION.to_string(),
            event_id: event_id.to_string(),
            run_id: "run-1".to_string(),
            step_id: "step-1".to_string(),
            capability_id: "workspace.inspect".to_string(),
            sequence,
            occurred_at: "2026-09-16T00:00:01Z".to_string(),
            provider: "himind.builtin".to_string(),
            event_type: RuntimeEventType::ToolCompleted,
            payload: json!({"ok": true}),
        }
    }

    fn channel_source_snapshot(ledger: &LocalRunLedger, run_id: &str) -> Value {
        let connection = ledger.connection().unwrap();
        let stored: (String, String, String) = connection
            .query_row(
                "SELECT status, payload_json, updated_at FROM local_runs WHERE run_id=?1",
                [run_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        let lease: Option<(String, i64, i64)> = connection
            .query_row(
                "SELECT owner, expires_at, heartbeat_at FROM local_run_leases WHERE run_id=?1",
                [run_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .unwrap();
        let sequence: Option<i64> = connection
            .query_row(
                "SELECT next_sequence FROM runtime_sequence_allocations WHERE run_id=?1",
                [run_id],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        let projections: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM projection_outbox WHERE aggregate_id=?1",
                [run_id],
                |row| row.get(0),
            )
            .unwrap();
        json!({
            "stored": stored,
            "lease": lease,
            "sequence": sequence,
            "events": ledger.list_events(run_id).unwrap(),
            "projections": projections,
        })
    }

    fn seed_channel_source_lease(ledger: &LocalRunLedger, run_id: &str) {
        ledger
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO local_run_leases(run_id,owner,expires_at,heartbeat_at)
                 VALUES (?1,'channel-retained-owner',0,0)",
                [run_id],
            )
            .unwrap();
    }

    #[test]
    fn channel_source_shared_metadata_remains_readable_without_workflow_ownership() {
        let ledger = ledger();
        let envelope = crate::agent_core_contracts::channel_test_projection().interaction;
        ledger.record_interaction(&envelope).unwrap();
        let mut channel = run(LocalRunStatus::Running);
        channel.interaction_id = envelope.interaction_id.clone();
        channel.source = InteractionSource::Channel;
        channel.schema_version =
            crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
        ledger.save_run(&channel).unwrap();
        let before = channel_source_snapshot(&ledger, &channel.run_id);
        assert_eq!(
            ledger
                .get_interaction(&envelope.interaction_id)
                .unwrap()
                .unwrap()
                .source,
            InteractionSource::Channel,
        );
        assert_eq!(
            ledger.list_runs(10).unwrap()[0].source,
            InteractionSource::Channel
        );
        assert_eq!(
            ledger.get_run(&channel.run_id).unwrap().unwrap().source,
            InteractionSource::Channel
        );
        assert!(!ledger.save_run(&channel).unwrap());
        assert_eq!(channel_source_snapshot(&ledger, &channel.run_id), before);
    }

    #[test]
    fn channel_source_recovery_and_failure_claims_leave_payload_and_lease_unchanged() {
        let ledger = ledger();
        let mut channel = run(LocalRunStatus::Running);
        channel.source = InteractionSource::Channel;
        channel.schema_version =
            crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
        channel.updated_at = "0".into();
        ledger.save_run(&channel).unwrap();
        seed_channel_source_lease(&ledger, &channel.run_id);
        let before = channel_source_snapshot(&ledger, &channel.run_id);
        assert!(!ledger
            .acquire_run_lease(&channel.run_id, &new_run_lease_owner(), 30)
            .unwrap());
        assert!(!ledger
            .renew_run_lease(&channel.run_id, "channel-retained-owner", 30)
            .unwrap());
        assert!(!ledger
            .release_run_lease(&channel.run_id, "channel-retained-owner")
            .unwrap());
        assert!(!ledger
            .mark_run_failed(&channel.run_id, "generic failure")
            .unwrap());
        assert!(ledger.recover_running_runs(false, 1).unwrap().is_empty());
        assert!(ledger.recover_running_runs(true, 1).unwrap().is_empty());
        assert!(ledger
            .abandon_stale_runs("generic sweep", 0, 1)
            .unwrap()
            .is_empty());
        assert_eq!(channel_source_snapshot(&ledger, &channel.run_id), before);
    }

    #[test]
    fn channel_source_does_not_starve_core_recovery_before_limit() {
        for force in [false, true] {
            let ledger = ledger();
            let mut channel = run(LocalRunStatus::Running);
            channel.source = InteractionSource::Channel;
            channel.schema_version =
                crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
            channel.updated_at = "0".into();
            ledger.save_run(&channel).unwrap();
            seed_channel_source_lease(&ledger, &channel.run_id);
            let mut core = run(LocalRunStatus::Running);
            core.run_id = "core-run".into();
            core.updated_at = "1".into();
            ledger.save_run(&core).unwrap();
            seed_channel_source_lease(&ledger, &core.run_id);
            let before = channel_source_snapshot(&ledger, &channel.run_id);
            let recovered = ledger.recover_running_runs(force, 1).unwrap();
            assert_eq!(recovered.len(), 1);
            assert_eq!(recovered[0].run_id, core.run_id);
            assert_eq!(recovered[0].status, LocalRunStatus::Queued);
            assert_eq!(channel_source_snapshot(&ledger, &channel.run_id), before);
        }
    }

    #[test]
    fn channel_source_does_not_starve_stale_running_or_queued_sweep_before_limit() {
        for status in [LocalRunStatus::Running, LocalRunStatus::Queued] {
            let ledger = ledger();
            let mut channel = run(status.clone());
            channel.source = InteractionSource::Channel;
            channel.schema_version =
                crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
            channel.updated_at = "0".into();
            ledger.save_run(&channel).unwrap();
            seed_channel_source_lease(&ledger, &channel.run_id);
            let mut core = run(status);
            core.run_id = "core-run".into();
            core.updated_at = "1".into();
            ledger.save_run(&core).unwrap();
            let before = channel_source_snapshot(&ledger, &channel.run_id);
            let abandoned = ledger.abandon_stale_runs("generic sweep", 0, 1).unwrap();
            assert_eq!(abandoned.len(), 1);
            assert_eq!(abandoned[0].run_id, core.run_id);
            assert_eq!(abandoned[0].status, LocalRunStatus::Failed);
            assert_eq!(channel_source_snapshot(&ledger, &channel.run_id), before);
        }
    }

    #[test]
    fn channel_source_existing_rows_reject_changed_or_stale_workflow_snapshots() {
        let ledger = ledger();
        let mut channel = run(LocalRunStatus::Running);
        channel.source = InteractionSource::Channel;
        channel.schema_version =
            crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
        ledger.save_run(&channel).unwrap();
        let before = channel_source_snapshot(&ledger, &channel.run_id);
        let mut changed = channel.clone();
        changed.status = LocalRunStatus::Canceled;
        assert!(ledger
            .save_run(&changed)
            .unwrap_err()
            .to_string()
            .contains("channel"));
        changed.source = InteractionSource::Workflow;
        changed.schema_version = crate::agent_core_contracts::LOCAL_RUN_SCHEMA_VERSION.into();
        assert!(ledger
            .save_run(&changed)
            .unwrap_err()
            .to_string()
            .contains("channel"));
        assert_eq!(channel_source_snapshot(&ledger, &channel.run_id), before);
    }

    #[test]
    fn channel_source_unknown_or_missing_origins_fail_before_any_lease_write() {
        for source in [Some(json!("future_unrecognized_origin")), None] {
            let ledger = ledger();
            let current = run(LocalRunStatus::Running);
            ledger.save_run(&current).unwrap();
            seed_channel_source_lease(&ledger, &current.run_id);
            let mut payload = serde_json::to_value(&current).unwrap();
            match source {
                Some(value) => payload["source"] = value,
                None => {
                    payload.as_object_mut().unwrap().remove("source");
                }
            }
            ledger
                .connection()
                .unwrap()
                .execute(
                    "UPDATE local_runs SET payload_json=?2 WHERE run_id=?1",
                    params![current.run_id, serde_json::to_string(&payload).unwrap()],
                )
                .unwrap();
            let before = channel_source_snapshot(&ledger, &current.run_id);
            assert!(ledger.list_runs(10).is_err());
            assert!(ledger
                .acquire_run_lease(&current.run_id, &new_run_lease_owner(), 30)
                .is_err());
            assert!(!ledger
                .renew_run_lease(&current.run_id, "channel-retained-owner", 30)
                .unwrap());
            assert!(!ledger
                .release_run_lease(&current.run_id, "channel-retained-owner")
                .unwrap());
            assert!(ledger.recover_running_runs(true, 1).is_err());
            assert!(ledger.abandon_stale_runs("generic sweep", 0, 1).is_err());
            assert_eq!(channel_source_snapshot(&ledger, &current.run_id), before);
        }
    }

    #[test]
    fn channel_source_newer_shared_activity_cannot_starve_queued_workflow_dispatch() {
        let ledger = ledger();
        let mut workflow = run(LocalRunStatus::Queued);
        workflow.source = InteractionSource::Workflow;
        workflow.updated_at = "0".into();
        ledger.save_run(&workflow).unwrap();
        for (index, source) in [
            InteractionSource::Channel,
            InteractionSource::Channel,
            InteractionSource::Mcp,
        ]
        .into_iter()
        .enumerate()
        {
            let mut other = run(LocalRunStatus::Queued);
            other.run_id = format!("shared-run-{index}");
            other.source = source;
            if other.source == InteractionSource::Channel {
                other.schema_version =
                    crate::agent_core_contracts::CHANNEL_LOCAL_RUN_SCHEMA_VERSION.into();
            }
            other.updated_at = (index + 1).to_string();
            ledger.save_run(&other).unwrap();
        }
        assert_ne!(ledger.list_runs(1).unwrap()[0].run_id, workflow.run_id);
        let pending = ledger.list_queued_workflow_runs(1).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].run_id, workflow.run_id);
        assert_eq!(pending[0].source, InteractionSource::Workflow);
        assert_eq!(pending[0].status, LocalRunStatus::Queued);
    }

    #[test]
    fn interaction_roundtrip_is_idempotent() {
        let ledger = ledger();
        let interaction = interaction();
        assert!(ledger.record_interaction(&interaction).unwrap());
        assert!(!ledger.record_interaction(&interaction).unwrap());
    }

    #[test]
    fn concurrent_best_effort_connections_initialize_once() {
        let root = std::env::temp_dir().join(format!(
            "himind-local-runs-concurrent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ledger = LocalRunLedger::new_best_effort(root.join(LOCAL_RUN_DB_FILE));
        let started = Instant::now();
        let handles = (0..16)
            .map(|_| {
                let ledger = ledger.clone();
                std::thread::spawn(move || {
                    ledger
                        .connection()
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                })
            })
            .collect::<Vec<_>>();
        let results = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        let elapsed = started.elapsed();
        assert!(results.iter().all(Result::is_ok), "results={results:?}");
        assert!(elapsed < Duration::from_secs(5), "waited {elapsed:?}");
    }

    #[test]
    fn run_roundtrip_and_terminal_status_guard() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        assert!(ledger.save_run(&run(LocalRunStatus::Running)).unwrap());
        assert!(!ledger.save_run(&run(LocalRunStatus::Running)).unwrap());

        let mut succeeded = run(LocalRunStatus::Succeeded);
        succeeded.current_step_id = String::new();
        succeeded.steps[0].status = LocalStepStatus::Succeeded;
        succeeded.updated_at = "2026-09-16T00:00:02Z".to_string();
        assert!(ledger.save_run(&succeeded).unwrap());

        let mut failed = succeeded.clone();
        failed.status = LocalRunStatus::Failed;
        failed.updated_at = "2026-09-16T00:00:03Z".to_string();
        assert!(ledger.save_run(&failed).is_err());

        let loaded = ledger.get_run("run-1").unwrap().unwrap();
        assert_eq!(loaded.status, LocalRunStatus::Succeeded);
    }

    #[test]
    fn runtime_events_are_idempotent_and_sequence_safe() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        ledger.save_run(&run(LocalRunStatus::Running)).unwrap();
        assert!(ledger.append_event(&event("event-1", 1)).unwrap());
        assert!(!ledger.append_event(&event("event-1", 1)).unwrap());
        assert!(ledger.append_event(&event("event-2", 1)).is_err());
    }

    #[test]
    fn runtime_sequence_allocations_are_atomic_across_threads() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        ledger.save_run(&run(LocalRunStatus::Running)).unwrap();
        let handles = (0..4)
            .map(|_| {
                let ledger = ledger.clone();
                std::thread::spawn(move || {
                    (0..25)
                        .map(|_| ledger.next_runtime_sequence("run-1").unwrap())
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let mut sequences = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        sequences.sort_unstable();
        assert_eq!(sequences, (1..=100).collect::<Vec<_>>());
    }

    #[test]
    fn projection_outbox_deduplicates_and_marks_projected() {
        let ledger = ledger();
        let payload = json!({"run_id": "run-1", "status": "running"});
        let first = ledger
            .enqueue_projection("local_run", "run-1", "local-run:run-1", &payload)
            .unwrap();
        let second = ledger
            .enqueue_projection("local_run", "run-1", "local-run:run-1", &payload)
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(ledger.pending_projections(10).unwrap().len(), 1);
        ledger.mark_projection_projected(first).unwrap();
        assert!(ledger.pending_projections(10).unwrap().is_empty());
    }

    #[test]
    fn projection_outbox_rejects_channel_v2_and_downgraded_channel_origins() {
        let ledger = ledger();
        let channel =
            serde_json::to_value(crate::agent_core_contracts::channel_test_projection()).unwrap();
        assert_eq!(
            ledger
                .enqueue_projection("run_projection", "private-run", "channel-v2", &channel)
                .unwrap_err()
                .to_string(),
            "CHANNEL_PROJECTION_LOCAL_ONLY"
        );

        let mut downgraded =
            serde_json::to_value(crate::agent_core_contracts::channel_test_projection()).unwrap();
        downgraded["schema_version"] = json!(RUN_PROJECTION_SCHEMA_VERSION);
        downgraded["interaction"]["schema_version"] = json!(INTERACTION_ENVELOPE_SCHEMA_VERSION);
        downgraded["interaction"]["source"] = json!("local");
        downgraded["run"]["schema_version"] = json!(LOCAL_RUN_SCHEMA_VERSION);
        downgraded["run"]["source"] = json!("local");
        assert_eq!(
            ledger
                .enqueue_projection(
                    "run_projection",
                    "private-run",
                    "channel-origin",
                    &downgraded
                )
                .unwrap_err()
                .to_string(),
            "CHANNEL_PROJECTION_LOCAL_ONLY"
        );
        assert_eq!(ledger.projection_outbox_summary().unwrap().total, 0);
    }

    #[test]
    fn ledger_reads_explicit_versions_and_rejects_downgraded_channel_rows() {
        let ledger = ledger();
        let channel = crate::agent_core_contracts::channel_test_projection();
        ledger.record_interaction(&channel.interaction).unwrap();
        ledger.save_run(&channel.run).unwrap();
        let interaction_id = &channel.interaction.interaction_id;
        let run_id = &channel.run.run_id;
        assert_eq!(
            ledger.get_interaction(interaction_id).unwrap().unwrap(),
            channel.interaction
        );
        assert_eq!(ledger.get_run(run_id).unwrap().unwrap(), channel.run);
        assert_eq!(ledger.list_runs(10).unwrap(), vec![channel.run.clone()]);

        let connection = ledger.connection().unwrap();
        let mut invalid = channel.interaction;
        invalid.schema_version = INTERACTION_ENVELOPE_SCHEMA_VERSION.into();
        connection
            .execute(
                "UPDATE local_interactions SET payload_json=?1 WHERE interaction_id=?2",
                params![
                    serde_json::to_string(&invalid).unwrap(),
                    invalid.interaction_id
                ],
            )
            .unwrap();
        assert!(ledger.get_interaction(&invalid.interaction_id).is_err());

        let mut invalid = channel.run;
        invalid.schema_version = LOCAL_RUN_SCHEMA_VERSION.into();
        connection
            .execute(
                "UPDATE local_runs SET payload_json=?1 WHERE run_id=?2",
                params![serde_json::to_string(&invalid).unwrap(), invalid.run_id],
            )
            .unwrap();
        assert!(ledger.get_run(&invalid.run_id).is_err());
        assert!(ledger.list_runs(10).is_err());
    }

    #[test]
    fn projection_outbox_can_enter_dead_letter() {
        let ledger = ledger();
        let payload = json!({"run_id": "run-1"});
        let id = ledger
            .enqueue_projection("run_projection", "run-1", "run:run-1", &payload)
            .unwrap();
        ledger
            .mark_projection_dead_letter(id, "payload conflict")
            .unwrap();
        assert!(ledger.pending_projections(10).unwrap().is_empty());
        let connection = ledger.connection().unwrap();
        let status: String = connection
            .query_row(
                "SELECT status FROM projection_outbox WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "dead_letter");
    }

    #[test]
    fn stale_queued_runs_are_abandoned_instead_of_waiting_forever() {
        let ledger = ledger();
        let mut queued = run(LocalRunStatus::Queued);
        queued.steps[0].status = LocalStepStatus::Pending;
        queued.current_step_id.clear();
        // 一小时前恢复、从此没人调度的运行。
        queued.updated_at = (unix_now_i64() - 3600).to_string();
        ledger.save_run(&queued).unwrap();

        let abandoned = ledger
            .abandon_stale_runs("运行中断：执行进程已退出（租约过期，未续租）", 120, 10)
            .unwrap();
        assert_eq!(abandoned.len(), 1);
        let stored = ledger.get_run("run-1").unwrap().unwrap();
        assert_eq!(stored.status, LocalRunStatus::Failed);
        assert!(stored.error.contains("运行中断"));
        // 排队的步骤不能继续显示成“待执行”。
        assert_eq!(stored.steps[0].status, LocalStepStatus::Skipped);
    }

    #[test]
    fn fresh_queued_runs_are_left_alone() {
        let ledger = ledger();
        let mut queued = run(LocalRunStatus::Queued);
        queued.steps[0].status = LocalStepStatus::Pending;
        queued.updated_at = unix_now_string();
        ledger.save_run(&queued).unwrap();
        // 刚排队的运行可能正在等待 dispatch，不能立刻判死。
        assert!(ledger
            .abandon_stale_runs("stale", 120, 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn recoverable_dead_letters_can_be_requeued_without_replaying_conflicts() {
        let ledger = ledger();
        let recoverable = ledger
            .enqueue_projection(
                "run_projection",
                "run-recoverable",
                "projection:run-recoverable",
                &serde_json::json!({"run_id": "run-recoverable"}),
            )
            .unwrap();
        let conflict = ledger
            .enqueue_projection(
                "run_projection",
                "run-conflict",
                "projection:run-conflict",
                &serde_json::json!({"run_id": "run-conflict"}),
            )
            .unwrap();
        ledger
            .mark_projection_dead_letter(
                recoverable,
                "Dashboard projection returned HTTP 401 Unauthorized",
            )
            .unwrap();
        ledger
            .mark_projection_dead_letter(conflict, "projection payload conflict")
            .unwrap();

        let changed = ledger
            .requeue_dead_letter_projections_with_error_fragment("HTTP 401 Unauthorized")
            .unwrap();
        assert_eq!(changed, 1);
        assert_eq!(ledger.pending_projections(10).unwrap().len(), 1);
        let summary = ledger.projection_outbox_summary().unwrap();
        assert_eq!(summary.pending, 1);
        assert_eq!(summary.dead_letter, 1);
    }

    #[test]
    fn requeue_without_fragment_covers_every_dead_letter() {
        let ledger = ledger();
        let unauthorized = ledger
            .enqueue_projection(
                "run_projection",
                "run-unauthorized",
                "projection:run-unauthorized",
                &serde_json::json!({"run_id": "run-unauthorized"}),
            )
            .unwrap();
        let contract = ledger
            .enqueue_projection(
                "run_projection",
                "run-contract",
                "projection:run-contract",
                &serde_json::json!({"run_id": "run-contract"}),
            )
            .unwrap();
        let projected = ledger
            .enqueue_projection(
                "run_projection",
                "run-ok",
                "projection:run-ok",
                &serde_json::json!({"run_id": "run-ok"}),
            )
            .unwrap();
        ledger
            .mark_projection_dead_letter(unauthorized, "HTTP 401 Unauthorized")
            .unwrap();
        ledger
            .mark_projection_dead_letter(contract, "invalid json")
            .unwrap();
        ledger.mark_projection_projected(projected).unwrap();

        // 契约类错误以前没有重投入口，正是「全量重投」要覆盖的场景。
        assert_eq!(ledger.requeue_dead_letter_projections(None).unwrap(), 2);
        let summary = ledger.projection_outbox_summary().unwrap();
        assert_eq!(summary.pending, 2);
        assert_eq!(summary.dead_letter, 0);
        assert_eq!(summary.projected, 1);
        // 已成功上报的记录不能被重投逻辑带回来。
        assert_eq!(ledger.pending_projections(10).unwrap().len(), 2);
    }

    #[test]
    fn empty_requeue_fragment_leaves_dead_letters_untouched() {
        let ledger = ledger();
        let dead = ledger
            .enqueue_projection(
                "run_projection",
                "run-dead",
                "projection:run-dead",
                &serde_json::json!({"run_id": "run-dead"}),
            )
            .unwrap();
        ledger
            .mark_projection_dead_letter(dead, "invalid json")
            .unwrap();
        // 空白片段等于「没有指定范围」：宁可什么都不做，也不要把全部死信一次性重投。
        assert_eq!(
            ledger.requeue_dead_letter_projections(Some("   ")).unwrap(),
            0
        );
        assert_eq!(ledger.projection_outbox_summary().unwrap().dead_letter, 1);
    }

    #[test]
    fn dead_letter_groups_summarize_failures_by_reason() {
        let ledger = ledger();
        for (aggregate, error) in [
            ("run-a", "invalid json"),
            ("run-b", "invalid json"),
            ("run-c", "HTTP 401 Unauthorized"),
        ] {
            let id = ledger
                .enqueue_projection(
                    "run_projection",
                    aggregate,
                    &format!("projection:{aggregate}"),
                    &serde_json::json!({ "run_id": aggregate }),
                )
                .unwrap();
            ledger.mark_projection_dead_letter(id, error).unwrap();
        }

        let groups = ledger.dead_letter_projection_groups(5).unwrap();
        assert_eq!(groups.len(), 2);
        // 占多数的错误排在前面，排障时先看到的就是主要矛盾。
        assert_eq!(groups[0].last_error, "invalid json");
        assert_eq!(groups[0].count, 2);
        assert!(!groups[0].oldest_at.is_empty());
        assert!(groups[0].newest_at >= groups[0].oldest_at);
        assert_eq!(groups[1].last_error, "HTTP 401 Unauthorized");
        assert_eq!(groups[1].count, 1);
    }

    #[test]
    fn projection_summary_reports_pending_retry_and_dead_letter() {
        let ledger = ledger();
        let pending = ledger
            .enqueue_projection(
                "run_projection",
                "run-pending",
                "run:run-pending",
                &json!({"run_id": "run-pending"}),
            )
            .unwrap();
        let retry = ledger
            .enqueue_projection(
                "run_projection",
                "run-retry",
                "run:run-retry",
                &json!({"run_id": "run-retry"}),
            )
            .unwrap();
        let dead = ledger
            .enqueue_projection(
                "run_projection",
                "run-dead",
                "run:run-dead",
                &json!({"run_id": "run-dead"}),
            )
            .unwrap();
        let projected = ledger
            .enqueue_projection(
                "run_projection",
                "run-projected",
                "run:run-projected",
                &json!({"run_id": "run-projected"}),
            )
            .unwrap();
        ledger
            .mark_projection_failed(retry, "dashboard unavailable", "9999999999")
            .unwrap();
        ledger
            .mark_projection_dead_letter(dead, "payload conflict")
            .unwrap();
        ledger.mark_projection_projected(projected).unwrap();

        let summary = ledger.projection_outbox_summary().unwrap();
        assert_eq!(summary.total, 4);
        assert_eq!(summary.pending, 2);
        assert_eq!(summary.retrying, 1);
        assert_eq!(summary.projected, 1);
        assert_eq!(summary.dead_letter, 1);
        assert!(!summary.oldest_pending_at.is_empty());
        assert_eq!(summary.last_error, "payload conflict");
        let _ = pending;
    }

    #[test]
    fn expired_run_lease_recovers_running_step_to_pending() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        ledger.save_run(&run(LocalRunStatus::Running)).unwrap();
        assert!(ledger.acquire_run_lease("run-1", "owner-a", 300).unwrap());
        assert!(!ledger.acquire_run_lease("run-1", "owner-a", 300).unwrap());
        assert!(!ledger.acquire_run_lease("run-1", "owner-b", 300).unwrap());
        assert!(ledger.recover_running_runs(false, 10).unwrap().is_empty());

        let connection = ledger.connection().unwrap();
        connection
            .execute(
                "UPDATE local_run_leases SET expires_at = 0 WHERE run_id = 'run-1'",
                [],
            )
            .unwrap();
        drop(connection);

        let recovered = ledger.recover_running_runs(false, 10).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].status, LocalRunStatus::Queued);
        assert_eq!(recovered[0].steps[0].status, LocalStepStatus::Pending);
        assert!(ledger.list_events("run-1").unwrap().iter().any(|event| {
            event.payload.get("recovered").and_then(Value::as_bool) == Some(true)
        }));
    }

    #[test]
    fn live_lease_owner_is_not_abandoned_after_expiry() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        ledger.save_run(&run(LocalRunStatus::Running)).unwrap();
        let owner = format!("workflow-pid-{}-run-1", std::process::id());
        assert!(ledger.acquire_run_lease("run-1", &owner, 300).unwrap());
        let connection = ledger.connection().unwrap();
        connection
            .execute(
                "UPDATE local_run_leases SET expires_at = 0 WHERE run_id = 'run-1'",
                [],
            )
            .unwrap();
        drop(connection);

        assert!(!ledger
            .acquire_run_lease("run-1", &new_run_lease_owner(), 300)
            .unwrap());
        assert!(ledger.recover_running_runs(false, 10).unwrap().is_empty());
        assert!(ledger.recover_running_runs(true, 10).unwrap().is_empty());
        assert!(ledger
            .abandon_stale_runs("stale", 0, 10)
            .unwrap()
            .is_empty());
        assert_eq!(
            ledger.get_run("run-1").unwrap().unwrap().status,
            LocalRunStatus::Running
        );
        let connection = ledger.connection().unwrap();
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM local_run_leases WHERE run_id = 'run-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn an_expired_claim_can_be_replaced_but_its_owner_cannot_renew_or_release_the_replacement() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        ledger.save_run(&run(LocalRunStatus::Running)).unwrap();
        assert!(ledger
            .acquire_run_lease("run-1", "expired-worker", 300)
            .unwrap());
        ledger
            .connection()
            .unwrap()
            .execute(
                "UPDATE local_run_leases SET expires_at = 0 WHERE run_id = 'run-1'",
                [],
            )
            .unwrap();
        let owner = new_run_lease_owner();
        assert!(ledger.acquire_run_lease("run-1", &owner, 300).unwrap());
        assert!(!ledger
            .renew_run_lease("run-1", "expired-worker", 300)
            .unwrap());
        ledger.release_run_lease("run-1", "expired-worker").unwrap();
        assert!(!ledger
            .acquire_run_lease("run-1", &new_run_lease_owner(), 300)
            .unwrap());
        assert!(ledger.renew_run_lease("run-1", &owner, 300).unwrap());
    }

    #[test]
    fn sqlite_schema_contains_core_ledger_tables() {
        let ledger = ledger();
        let connection = ledger.connection().unwrap();
        for table in [
            "local_schema_migrations",
            "local_interactions",
            "local_runs",
            "managed_sessions",
            "managed_session_events",
            "local_run_leases",
            "runtime_events",
            "runtime_sequence_allocations",
            "projection_outbox",
        ] {
            let exists: bool = connection
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM sqlite_master
                        WHERE type = 'table' AND name = ?1
                     )",
                    params![table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "missing table {table}");
        }
    }

    #[test]
    fn managed_identity_survives_history_attachment_and_database_reopen() {
        let ledger = ledger();
        let runtime =
            crate::session_service::runtime::control::SessionRuntimeReference::new_managed(
                "personal.codex",
                "native-1",
                None,
                None,
            )
            .unwrap();
        let created = ledger.register_session_binding(&runtime).unwrap();
        let history = crate::session_history::SessionSummary::new(
            crate::session_history::SessionSource::Codex,
            "native-1".into(),
            "C:/projects/demo".into(),
            "Demo".into(),
            None,
            Some(2),
            crate::session_history::SessionCapabilities::default(),
            Some(crate::session_history::WorkspaceAssociation {
                project_id: "project-1".into(),
                project_name: "Demo".into(),
                binding_path: "C:/projects/demo".into(),
            }),
        )
        .unwrap();
        let attached = created.attach_history(&history).unwrap();
        let persisted = ledger.register_session_binding(&attached).unwrap();
        assert_eq!(persisted.session_id, created.session_id);
        assert_eq!(
            persisted.history_session_id.as_deref(),
            Some("codex:native-1")
        );
        assert_eq!(persisted.project_id.as_deref(), Some("project-1"));

        let imported =
            crate::session_service::runtime::control::SessionRuntimeReference::from_history(
                &history,
                "personal.codex",
            )
            .unwrap();
        let deduplicated = ledger.register_session_binding(&imported).unwrap();
        assert_eq!(deduplicated.session_id, created.session_id);

        let reopened = LocalRunLedger::new(ledger.path().to_path_buf());
        assert_eq!(
            reopened.get_session_binding(&created.session_id).unwrap(),
            Some(persisted)
        );
    }

    #[test]
    fn persistence_rejects_ephemeral_runtime_addresses() {
        let ledger = ledger();
        let ephemeral =
            crate::session_service::runtime::control::SessionRuntimeReference::for_runtime(
                "personal.codex",
                "native-ephemeral",
            )
            .unwrap();
        assert_eq!(
            ledger
                .register_session_binding(&ephemeral)
                .unwrap_err()
                .to_string(),
            "SESSION_BINDING_MANAGED_ID_REQUIRED"
        );
    }

    #[test]
    fn managed_session_bindings_are_paginated_with_a_stable_order() {
        let ledger = ledger();
        for native_id in ["native-a", "native-b", "native-c"] {
            let reference =
                crate::session_service::runtime::control::SessionRuntimeReference::new_managed(
                    "himind.builtin",
                    native_id,
                    Some("C:/projects/demo".into()),
                    Some("demo".into()),
                )
                .unwrap();
            ledger.register_session_binding(&reference).unwrap();
        }
        let (page, total) = ledger.list_session_bindings(2, 0).unwrap();
        assert_eq!(total, 3);
        assert_eq!(page.len(), 2);
        let (last, total) = ledger.list_session_bindings(2, 2).unwrap();
        assert_eq!(total, 3);
        assert_eq!(last.len(), 1);
        assert_ne!(page[0].session_id, last[0].session_id);
        assert!(ledger.list_session_bindings(0, 0).is_err());
        assert!(ledger.list_session_bindings(1, 1_000_001).is_err());
    }

    #[test]
    fn provider_namespaces_are_distinct_and_alias_conflicts_are_rejected() {
        use crate::session_service::runtime::control::SessionRuntimeReference;

        let ledger = ledger();
        let dsh =
            SessionRuntimeReference::new_managed("himind.builtin", "shared", None, None).unwrap();
        let codex =
            SessionRuntimeReference::new_managed("personal.codex", "shared", None, None).unwrap();
        let dsh = ledger.register_session_binding(&dsh).unwrap();
        let mut codex = codex;
        codex.history_session_id = Some("codex:shared".into());
        let codex = ledger.register_session_binding(&codex).unwrap();
        assert_ne!(dsh.session_id, codex.session_id);

        let mut conflicting = dsh;
        conflicting.history_session_id = Some("codex:shared".into());
        assert_eq!(
            ledger
                .register_session_binding(&conflicting)
                .unwrap_err()
                .to_string(),
            "SESSION_BINDING_ALIAS_CONFLICT"
        );
    }

    #[test]
    fn concurrent_registration_of_the_same_native_session_returns_one_identity() {
        use crate::session_service::runtime::control::SessionRuntimeReference;

        let ledger = ledger();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let workers = (0..8)
            .map(|_| {
                let ledger = ledger.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let reference = SessionRuntimeReference::new_managed(
                        "personal.codex",
                        "concurrent-native",
                        None,
                        None,
                    )
                    .unwrap();
                    barrier.wait();
                    let resolved = ledger.register_session_binding(&reference).unwrap();
                    resolved.validate().unwrap();
                    resolved.session_id
                })
            })
            .collect::<Vec<_>>();
        let identities = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(identities.len(), 1);
    }

    #[test]
    fn schema_backfill_runs_once_and_normal_opens_do_not_need_a_write_lock() {
        let ledger = ledger();
        ledger.record_interaction(&interaction()).unwrap();
        ledger.save_run(&run(LocalRunStatus::Running)).unwrap();
        ledger.append_event(&event("event-1", 0)).unwrap();

        let connection = ledger.connection().unwrap();
        connection
            .execute(
                "INSERT OR IGNORE INTO local_schema_migrations(version) VALUES (1)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "DELETE FROM runtime_sequence_allocations WHERE run_id = 'run-1'",
                [],
            )
            .unwrap();
        connection
            .execute(
                "DELETE FROM local_schema_migrations WHERE version = ?1",
                params![SCHEMA_VERSION],
            )
            .unwrap();
        drop(connection);

        let connection = ledger.connection().unwrap();
        // 模拟旧库首次升级：普通打开会跳过迁移写锁，迁移由首次初始化显式完成。
        initialize_schema(&connection).unwrap();
        let next_sequence: i64 = connection
            .query_row(
                "SELECT next_sequence FROM runtime_sequence_allocations WHERE run_id = 'run-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(next_sequence, 1);
        let migration_versions: Vec<i64> = connection
            .prepare("SELECT version FROM local_schema_migrations ORDER BY version")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(migration_versions, vec![1, SCHEMA_VERSION]);
        assert_eq!(
            ledger.get_run("run-1").unwrap().unwrap().status,
            LocalRunStatus::Running
        );
        drop(connection);

        let connection = ledger.connection().unwrap();
        connection
            .execute(
                "DELETE FROM runtime_sequence_allocations WHERE run_id = 'run-1'",
                [],
            )
            .unwrap();
        drop(connection);

        let mut blocker = Connection::open(ledger.path()).unwrap();
        blocker.busy_timeout(Duration::from_secs(1)).unwrap();
        let transaction = blocker
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let best_effort = LocalRunLedger::new_best_effort(ledger.path().to_path_buf());
        let started = Instant::now();
        let reopened = best_effort.connection();
        let elapsed = started.elapsed();

        assert!(
            reopened.is_ok(),
            "schema initialization waited on a write lock: {reopened:?}"
        );
        assert!(elapsed < Duration::from_secs(1), "waited {elapsed:?}");
        let connection = reopened.unwrap();
        let allocation_exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_sequence_allocations WHERE run_id = 'run-1')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            !allocation_exists,
            "schema v2 unexpectedly reran its backfill"
        );
        drop(connection);
        drop(transaction);
    }
}
