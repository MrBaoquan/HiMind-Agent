//! Immutable executor provenance on the existing managed-session ledger.
//! This private additive table deliberately leaves legacy sessions unbound.
//! Reading history never probes a program, repairs a row, or grants access.
use super::*;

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
}
