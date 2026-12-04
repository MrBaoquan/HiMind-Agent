//! Executor provenance on the existing managed-session ledger.
//! This private additive table deliberately leaves legacy sessions unbound.
//! Reading history never probes a program, repairs a row, or grants access.
use super::*;
use serde_json::json;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum BindingSchema {
    #[serde(rename = "session_executor.v1")]
    V1,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExecutionType {
    Cli,
    Acp,
    AppServer,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExecutableHashScope {
    // node/npx/CLI launchers do not prove the identity of every loaded script.
    LauncherFileOnly,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutorInstance {
    pub provider_id: String,
    pub instance_id: String,
    pub execution_type: ExecutionType,
    pub configuration_source: String,
    // Hash configuration without persisting argument/environment plaintext.
    pub configuration_sha256: String,
    pub executable: PathBuf,
    pub executable_sha256: String,
    pub executable_hash_scope: ExecutableHashScope,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VersionSource {
    AcpInitialize,
    CliVersion,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutorVersion {
    pub configured: Option<String>,
    pub reported_name: Option<String>,
    pub reported_version: Option<String>,
    pub source: Option<VersionSource>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionExecutorBinding {
    pub schema_version: BindingSchema,
    pub instance: ExecutorInstance,
    pub version: ExecutorVersion,
    pub observed_at: String,
}

impl SessionExecutorBinding {
    pub(crate) fn validate(&self, provider: &str) -> Result<(), String> {
        let instance = &self.instance;
        let text = |value: &str, max: usize| {
            !value.is_empty()
                && value.trim() == value
                && value.len() <= max
                && !value.chars().any(char::is_control)
        };
        let hash = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        };
        if instance.provider_id != provider
            || !text(provider, 128)
            || !provider
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || !text(&instance.instance_id, 128)
            || !text(&instance.configuration_source, 4096)
            || !hash(&instance.configuration_sha256)
            || !hash(&instance.executable_sha256)
            || !instance.executable.is_absolute()
            || !instance
                .executable
                .to_str()
                .is_some_and(|path| text(path, 32768))
            || instance.executable.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::CurDir | std::path::Component::ParentDir
                )
            })
            || !text(&self.observed_at, 64)
            || chrono::DateTime::parse_from_rfc3339(&self.observed_at).is_err()
        {
            return Err("SESSION_EXECUTOR_BINDING_INVALID".into());
        }
        for value in [
            &self.version.configured,
            &self.version.reported_name,
            &self.version.reported_version,
        ]
        .into_iter()
        .flatten()
        {
            if !text(value, 512) {
                return Err("SESSION_EXECUTOR_BINDING_INVALID".into());
            }
        }
        let reported =
            self.version.reported_name.is_some() || self.version.reported_version.is_some();
        if reported != self.version.source.is_some()
            || matches!(self.version.source, Some(VersionSource::AcpInitialize))
                && instance.execution_type != ExecutionType::Acp
            || matches!(self.version.source, Some(VersionSource::CliVersion))
                && instance.execution_type == ExecutionType::Acp
        {
            return Err("SESSION_EXECUTOR_BINDING_INVALID".into());
        }
        Ok(())
    }

    /// Repeated observation may have a new timestamp, but must not substitute
    /// configuration, launcher contents/path, or the peer's reported identity.
    /// This compares observations; it is not an atomic executable-file lock.
    pub(crate) fn ensure_matches(&self, current: &Self) -> Result<(), String> {
        self.validate(&self.instance.provider_id)?;
        current.validate(&self.instance.provider_id)?;
        if self.instance != current.instance || !self.matches_version(&current.version) {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }
        Ok(())
    }

    fn matches_version(&self, current: &ExecutorVersion) -> bool {
        if self.version == *current {
            return true;
        }
        if self.instance.provider_id != "personal.codex"
            || self.instance.execution_type != ExecutionType::AppServer
            || self.instance.configuration_source != "managed_codex_app_server"
            || self.version.source != Some(VersionSource::CliVersion)
            || self.version.source != current.source
            || self.version.configured != current.configured
            || self.version.reported_version != current.reported_version
        {
            return false;
        }

        // Codex appends initialize.clientInfo to its user agent. Keep the
        // observed string and ignore only our client version when comparing.
        let previous_peer = codex_peer_name(self.version.reported_name.as_deref());
        previous_peer.is_some()
            && previous_peer == codex_peer_name(current.reported_name.as_deref())
    }
}

fn codex_peer_name(user_agent: Option<&str>) -> Option<&str> {
    let (peer, client_version) = user_agent?
        .strip_suffix(')')?
        .rsplit_once(" (himind-agent; ")?;
    if peer.is_empty() || semver::Version::parse(client_version).is_err() {
        return None;
    }
    Some(peer)
}

pub(super) fn read(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<SessionExecutorBinding>, Box<dyn Error>> {
    let value: Option<(String, String)> = connection
        .query_row(
            "SELECT e.binding_json,s.runtime_provider FROM managed_session_executors e
             JOIN managed_sessions s ON s.session_id=e.session_id WHERE e.session_id=?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    value
        .map(|(json, provider)| {
            let binding: SessionExecutorBinding =
                serde_json::from_str(&json).map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
            binding.validate(&provider)?;
            Ok(binding)
        })
        .transpose()
}

impl LocalRunLedger {
    pub(crate) fn session_executor_binding(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionExecutorBinding>, Box<dyn Error>> {
        read(&self.connection()?, session_id)
    }

    /// Runtime adapters call this before resuming/launching. Missing legacy
    /// provenance is a distinct fact, never a request to rediscover and bind.
    pub(crate) fn verify_session_executor(
        &self,
        session_id: &str,
        current: &SessionExecutorBinding,
    ) -> Result<SessionExecutorBinding, Box<dyn Error>> {
        let stored = self
            .session_executor_binding(session_id)?
            .ok_or("SESSION_EXECUTOR_UNBOUND")?;
        stored.ensure_matches(current)?;
        Ok(stored)
    }

    pub(crate) fn migrate_opencode_executor(
        &self,
        session: &crate::session_service::runtime::control::SessionRuntimeReference,
        expected: &SessionExecutorBinding,
        next: &SessionExecutorBinding,
        access: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        use crate::runtime::acp::managed::OPENCODE_PROVIDER;
        use crate::session_service::runtime::events::SessionRuntimeEvent;

        expected.validate(OPENCODE_PROVIDER)?;
        next.validate(OPENCODE_PROVIDER)?;
        let old = &expected.instance;
        let new = &next.instance;
        if session.runtime_provider != OPENCODE_PROVIDER
            || old.instance_id != new.instance_id
            || old.configuration_source != new.configuration_source
            || old.configuration_sha256 != new.configuration_sha256
            || old.executable == new.executable
            || expected.version.configured != next.version.configured
            || next.version.source != Some(VersionSource::AcpInitialize)
            || next.version.reported_name.as_deref() != Some("OpenCode")
            || next.version.reported_version.is_none()
        {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }

        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = &session.session_id;
        let identity: (String, String, Option<String>, Option<String>) = tx.query_row(
            "SELECT s.runtime_provider,s.provider_session_id,s.workspace_ref,
                    COALESCE(p.execution_access,a.execution_access)
             FROM managed_sessions s LEFT JOIN managed_session_execution_access a ON a.session_id=s.session_id
             LEFT JOIN managed_session_next_access p ON p.session_id=s.session_id
             WHERE s.session_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        if identity.0 != session.runtime_provider
            || identity.1 != session.provider_session_id
            || identity.2 != session.workspace_ref
            || identity.3.as_deref() != access
            || read(&tx, id)?.as_ref() != Some(expected)
        {
            return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
        }
        require_migration_idle(&tx, id)?;
        tx.execute(
            "UPDATE managed_session_executors SET binding_json=?2 WHERE session_id=?1",
            params![id, serde_json::to_string(next)?],
        )?;
        let event = SessionRuntimeEvent {
            runtime_provider: session.runtime_provider.clone(),
            provider_session_id: session.provider_session_id.clone(),
            provider_event_id: format!("host:executor-migration:{:032x}", rand::random::<u128>()),
            provider_sequence: None,
            turn_id: None,
            event_type: "host.executor.migrated".into(),
            occurred_at_ms: None,
            payload: json!({"previous":expected,"current":next,"execution_access":access.unwrap_or("read_only")}),
        };
        Self::append_session_event_in(&tx, &event)?.ok_or("SESSION_NOT_FOUND")?;
        tx.commit()?;
        crate::session_service::changes::notify(id);
        if let Ok(Some(root)) = self.session_segment_root(id) {
            crate::session_service::changes::notify(&root);
        }
        Ok(())
    }

    pub(crate) fn require_idle_executor_migration(
        &self,
        session_id: &str,
    ) -> Result<(), Box<dyn Error>> {
        let mut connection = self.connection()?;
        let tx = connection.transaction()?;
        require_migration_idle(&tx, session_id)
    }

    pub(crate) fn update_codex_native_access(
        &self,
        session_id: &str,
        access: &str,
    ) -> Result<(), Box<dyn Error>> {
        self.update_native_access(session_id, access, None)
    }

    pub(crate) fn update_opencode_native_access(
        &self,
        session_id: &str,
        previous: &str,
        access: &str,
        expected: &SessionExecutorBinding,
        next: &SessionExecutorBinding,
    ) -> Result<(), Box<dyn Error>> {
        self.update_native_access(session_id, access, Some((previous, expected, next)))
    }

    fn update_native_access(
        &self,
        session_id: &str,
        access: &str,
        opencode: Option<(&str, &SessionExecutorBinding, &SessionExecutorBinding)>,
    ) -> Result<(), Box<dyn Error>> {
        let native = |mode: &str| matches!(mode, "read_only" | "workspace_write" | "full_access");
        if !native(access) {
            return Err("SESSION_EXECUTION_ACCESS_UNSUPPORTED".into());
        }
        let mut connection = self.connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (provider, previous): (String, Option<String>) = tx.query_row(
            "SELECT s.runtime_provider, COALESCE(p.execution_access,a.execution_access)
             FROM managed_sessions s
             LEFT JOIN managed_session_execution_access a ON a.session_id=s.session_id
             LEFT JOIN managed_session_next_access p ON p.session_id=s.session_id
             WHERE s.session_id=?1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let stored = read(&tx, session_id)?.ok_or("SESSION_EXECUTOR_UNBOUND")?;
        let previous = match opencode {
            Some((approved, expected, next)) => {
                let opencode = crate::runtime::acp::managed::OPENCODE_PROVIDER;
                let previous = previous.as_deref().unwrap_or("read_only");
                let mut same_installation = next.clone();
                same_installation.instance.configuration_sha256 =
                    expected.instance.configuration_sha256.clone();
                if provider != opencode
                    || stored != *expected
                    || previous != approved
                    || access == "workspace_write"
                    || previous == "workspace_write"
                {
                    return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
                }
                next.validate(opencode)?;
                expected.ensure_matches(&same_installation)?;
                previous.to_owned()
            }
            None if provider == crate::runtime::PROVIDER_CODEX => previous
                .filter(|mode| native(mode))
                .ok_or("SESSION_EXECUTION_ACCESS_UNSUPPORTED")?,
            None => return Err("SESSION_EXECUTION_ACCESS_UNSUPPORTED".into()),
        };
        require_migration_idle(&tx, session_id)?;
        let queued: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id=?1 AND state='queued')",
            [session_id], |row| row.get(0),
        )?;
        if queued {
            return Err("SESSION_SWITCH_DRAIN_QUEUE".into());
        }
        if previous != access {
            if let Some((_, _, next)) = opencode {
                tx.execute(
                    "UPDATE managed_session_executors SET binding_json=?2 WHERE session_id=?1",
                    params![session_id, serde_json::to_string(next)?],
                )?;
            }
            tx.execute(
                "INSERT INTO managed_session_access_changes(session_id,previous_access,execution_access,changed_at)
                 VALUES(?1,?2,?3,?4)",
                params![session_id, previous, access, chrono::Utc::now().to_rfc3339()],
            )?;
            tx.execute(
                "INSERT INTO managed_session_next_access(session_id,execution_access) VALUES(?1,?2)
                 ON CONFLICT(session_id) DO UPDATE SET execution_access=excluded.execution_access",
                params![session_id, access],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn record_managed_turn_access(
        &self,
        session_id: &str,
        provider_request_id: &str,
        access: &str,
    ) -> Result<(), Box<dyn Error>> {
        let connection = self.connection()?;
        connection.execute(
            "INSERT INTO managed_session_turn_access(session_id,provider_request_id,execution_access)
             VALUES(?1,?2,?3) ON CONFLICT(session_id,provider_request_id) DO NOTHING",
            params![session_id, provider_request_id, access],
        )?;
        let observed: String = connection.query_row(
            "SELECT execution_access FROM managed_session_turn_access
             WHERE session_id=?1 AND provider_request_id=?2",
            params![session_id, provider_request_id],
            |row| row.get(0),
        )?;
        if observed != access {
            return Err("SESSION_TURN_ACCESS_CONFLICT".into());
        }
        Ok(())
    }
}

fn require_migration_idle(connection: &Connection, id: &str) -> Result<(), Box<dyn Error>> {
    let state = session_window::turn_state(connection, id, session_window::head(connection, id)?)?;
    let unresolved: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_session_inbox WHERE session_id=?1 AND state IN
                       ('dispatching','accepted','running','delivery_unknown'))
             OR EXISTS(SELECT 1 FROM managed_session_inbox_control WHERE session_id=?1 AND
                       (active_turn_id IS NOT NULL OR paused_reason IN ('delivery_unknown','outcome_unknown')))
             OR EXISTS(SELECT 1 FROM managed_session_requests WHERE state IN ('prepared','dispatching','indeterminate')
                       AND COALESCE(json_extract(payload_json,'$.session_id'),
                                    json_extract(payload_json,'$.session.session_id'))=?1)",
        [id],
        |row| row.get(0),
    )?;
    if state["active_turn"] != "" || state["outcome_detail"] == "unknown" || unresolved {
        return Err("SESSION_DELIVERY_RECONCILE_REQUIRED".into());
    }
    Ok(())
}
