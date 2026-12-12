//! Launch-local identity for the existing managed ACP process, not a new owner.
use super::{Backend, ExecutionAccess, Installation, Installed};
use crate::runtime::acp::{launch::Executable, opencode_session};
use crate::store::local_runs::session_executor::{
    BindingSchema, ExecutableHashScope, ExecutionType, ExecutorInstance, ExecutorVersion,
    SessionExecutorBinding, VersionSource,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::Path, process::Command, time::Instant};

pub(crate) struct Launch {
    pub command: Command,
    prompt_for_permissions: bool,
    executable: Executable,
    content_files: Vec<Executable>,
    pub binding: SessionExecutorBinding,
}

impl Launch {
    pub(crate) fn prepare(
        installation: &Installation,
        workspace: &Path,
        access: ExecutionAccess,
    ) -> Result<Self, String> {
        let template = installation.acp_command_with_access(workspace, access)?;
        let executable = Executable::capture(
            template
                .get_program()
                .to_str()
                .ok_or("SESSION_EXECUTOR_BINDING_INVALID")?,
        )
        .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE")?;
        // Preserve the command's native arguments, explicit environment changes
        // and cwd. Only its program is pinned to the observed canonical file.
        // Stdio and the existing native write-lease overlay are applied later.
        let mut command = Command::new(executable.path());
        command.args(template.get_args());
        if let Some(cwd) = template.get_current_dir() {
            command.current_dir(cwd);
        }
        for (key, value) in template.get_envs() {
            match value {
                Some(value) => {
                    command.env(key, value);
                }
                None => {
                    command.env_remove(key);
                }
            }
        }
        crate::runtime::process::configure_hidden_process(&mut command);
        let content_files = match &installation.0 {
            Installed::WorkBuddy(package) => package.identity_files()?,
            _ => Vec::new(),
        };
        let (source, configured) = match &installation.0 {
            Installed::Harness(_) => ("official_deepseek_harness_installation".to_owned(), None),
            Installed::OpenCode { profile, .. } => (
                if profile.source.is_empty() {
                    "managed_opencode_profile".to_owned()
                } else {
                    profile.source.clone()
                },
                (!profile.version.is_empty()).then(|| profile.version.clone()),
            ),
            Installed::WorkBuddy(_) => (
                "official_workbuddy_code_npm".to_owned(),
                Some(super::workbuddy::VERIFIED_VERSION.to_owned()),
            ),
            Installed::Antigravity { profile, .. } => (
                if profile.source.is_empty() {
                    "local_antigravity_cli".to_owned()
                } else {
                    profile.source.clone()
                },
                (!profile.version.is_empty()).then(|| profile.version.clone()),
            ),
            #[cfg(test)]
            Installed::ProtocolFixture { .. } => ("synthetic_protocol_fixture".to_owned(), None),
        };
        let args: Vec<_> = template
            .get_args()
            .map(|arg| arg.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID"))
            .collect::<Result<_, _>>()?;
        // Harness's bearer comes from the existing protected registered source.
        // Do not inspect or retain its value in installation identity. Its native
        // content-addressed profile path already binds route/model/permissions.
        let env: Vec<_> = template
            .get_envs()
            .filter(|(key, _)| {
                installation.backend() != Backend::Harness
                    || [
                        "ELECTRON_RUN_AS_NODE",
                        "DSH_HOME",
                        "DSH_PERMISSION_MODE",
                        "DSH_TELEMETRY_DISABLED",
                    ]
                    .iter()
                    .any(|allowed| key == allowed)
            })
            .map(|(key, value)| {
                Ok((
                    key.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID")?,
                    value
                        .map(|v| v.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID"))
                        .transpose()?,
                ))
            })
            .collect::<Result<_, &str>>()?;
        let configuration = serde_json::to_vec(&(
            installation.backend().provider(),
            &source,
            &configured,
            args,
            env,
            workspace,
        ))
        .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?;
        let content_identity: Vec<_> = content_files
            .iter()
            .map(|file| (file.path(), file.sha256()))
            .collect();
        let configuration_sha256 = format!(
            "{:x}",
            if content_identity.is_empty() {
                Sha256::digest(&configuration)
            } else {
                Sha256::digest(
                    serde_json::to_vec(&(configuration, content_identity))
                        .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?,
                )
            }
        );
        let binding = SessionExecutorBinding {
            schema_version: BindingSchema::V1,
            instance: ExecutorInstance {
                provider_id: installation.backend().provider().into(),
                instance_id: installation.instance_id().into(),
                execution_type: ExecutionType::Acp,
                configuration_source: source,
                configuration_sha256,
                executable: executable.path().to_path_buf(),
                executable_sha256: executable.sha256().to_owned(),
                executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
            },
            version: ExecutorVersion {
                configured,
                reported_name: None,
                reported_version: None,
                source: None,
            },
            observed_at: chrono::Utc::now().to_rfc3339(),
        };
        binding.validate(installation.backend().provider())?;
        Ok(Self {
            command,
            prompt_for_permissions: installation.prompts_for_permissions(),
            executable,
            content_files,
            binding,
        })
    }

    pub(crate) fn validate_file(&self) -> Result<(), String> {
        self.executable
            .validate()
            .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_CHANGED")?;
        for file in &self.content_files {
            file.validate()
                .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_CHANGED")?;
        }
        Ok(())
    }

    pub(crate) fn bind_opencode_session(
        &self,
        workspace: &Path,
        access: ExecutionAccess,
        existing: Option<&str>,
        deadline: Instant,
    ) -> Result<String, String> {
        self.opencode_session_policy(
            workspace,
            access,
            existing.map_or(
                opencode_session::Session::New("HiMind Session"),
                opencode_session::Session::Existing,
            ),
            deadline,
        )
    }

    pub(crate) fn change_opencode_session_access(
        &self,
        workspace: &Path,
        id: &str,
        previous: ExecutionAccess,
        access: ExecutionAccess,
        deadline: Instant,
    ) -> Result<(), String> {
        self.opencode_session_policy(
            workspace,
            access,
            opencode_session::Session::ChangeAccess { id, previous },
            deadline,
        )
        .map(|_| ())
    }

    pub(crate) fn restore_legacy_opencode_read_only(
        &self,
        workspace: &Path,
        id: &str,
        deadline: Instant,
    ) -> Result<String, String> {
        self.opencode_session_policy(
            workspace,
            ExecutionAccess::ReadOnly,
            opencode_session::Session::RestoreLegacyReadOnly(id),
            deadline,
        )
    }

    fn opencode_session_policy(
        &self,
        workspace: &Path,
        access: ExecutionAccess,
        session: opencode_session::Session<'_>,
        deadline: Instant,
    ) -> Result<String, String> {
        let started = Instant::now();
        let observed_version = self
            .binding
            .version
            .reported_version
            .as_deref()
            .ok_or("OPENCODE_SESSION_POLICY_UNAVAILABLE")?;
        let result = opencode_session::bind_versioned(
            &self.executable,
            &self.command,
            workspace,
            access,
            self.prompt_for_permissions,
            session,
            started,
            deadline.saturating_duration_since(started),
            &mut || Ok(false),
            observed_version,
        );
        result.map_err(|error| {
            match error.to_string().as_str() {
                "OPENCODE_SESSION_ID_INVALID"
                | "OPENCODE_SESSION_NOT_FOUND"
                | "OPENCODE_SESSION_BINDING_UNCONFIRMED" => "OPENCODE_SESSION_BINDING_UNCONFIRMED",
                "OPENCODE_SESSION_ACCESS_UPDATE_UNSUPPORTED" => {
                    "OPENCODE_SESSION_ACCESS_UPDATE_UNSUPPORTED"
                }
                "OPENCODE_SESSION_ACCESS_UPDATE_UNCONFIRMED" => {
                    "OPENCODE_SESSION_ACCESS_UPDATE_UNCONFIRMED"
                }
                "OPENCODE_SESSION_PREPARATION_TIMED_OUT" | "OPENCODE_SERVER_REQUEST_TIMED_OUT" => {
                    "OPENCODE_SESSION_POLICY_TIMED_OUT"
                }
                _ => "OPENCODE_SESSION_POLICY_UNAVAILABLE",
            }
            .into()
        })
    }

    pub(crate) fn verify_before_spawn(
        &self,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(), String> {
        self.validate_file()?;
        if let Some(expected) = expected {
            expected.validate(&self.binding.instance.provider_id)?;
            if expected.instance != self.binding.instance
                || expected.version.configured != self.binding.version.configured
            {
                return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
            }
        }
        Ok(())
    }

    pub(crate) fn initialized(
        &mut self,
        reply: &Value,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(), String> {
        let text = |key: &str| -> Result<Option<String>, String> {
            let Some(value) = reply["agentInfo"].get(key) else {
                return Ok(None);
            };
            let value = value
                .as_str()
                .filter(|value| {
                    !value.is_empty()
                        && value.trim() == *value
                        && value.len() <= 512
                        && !value.chars().any(char::is_control)
                })
                .ok_or("SESSION_EXECUTOR_BINDING_INVALID")?;
            Ok(Some(value.to_owned()))
        };
        self.binding.version.reported_name = text("name")?;
        self.binding.version.reported_version = text("version")?;
        self.binding.version.source = (self.binding.version.reported_name.is_some()
            || self.binding.version.reported_version.is_some())
        .then_some(VersionSource::AcpInitialize);
        self.binding.validate(&self.binding.instance.provider_id)?;
        if let Some(expected) = expected {
            expected.ensure_matches(&self.binding)?;
        }
        Ok(())
    }
}
