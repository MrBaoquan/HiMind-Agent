//! Launch identity on the original shared app-server, not another owner.
use super::{CodexProcess, PROVIDER};
use crate::runtime::acp::Executable;
use crate::store::local_runs::session_executor::{
    BindingSchema, ExecutableHashScope, ExecutionType, ExecutorInstance, ExecutorVersion,
    SessionExecutorBinding, VersionSource,
};
use sha2::{Digest, Sha256};
use std::process::Command;

pub(super) struct Launch {
    executable: Executable,
    pub binding: SessionExecutorBinding,
    pid: u32,
    observed_at: String,
}

impl Launch {
    pub(super) fn prepare(
        template: &Command,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(Command, Self), String> {
        if let Some(expected) = expected {
            expected.validate(PROVIDER)?;
        }
        let executable = Executable::capture(
            template
                .get_program()
                .to_str()
                .ok_or("SESSION_EXECUTOR_BINDING_INVALID")?,
        )
        .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE")?;
        let args = template
            .get_args()
            .map(|v| v.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID"))
            .collect::<Result<Vec<_>, _>>()?;
        // Explicit static command configuration only. Never enumerate inherited
        // environment or read personal config/auth files; native config remains native.
        let env = template
            .get_envs()
            .map(|(k, v)| {
                Ok((
                    k.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID")?,
                    v.map(|v| v.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID"))
                        .transpose()?,
                ))
            })
            .collect::<Result<Vec<_>, &str>>()?;
        let source = "managed_codex_app_server";
        let instance = ExecutorInstance {
            provider_id: PROVIDER.into(),
            instance_id: PROVIDER.into(),
            execution_type: ExecutionType::AppServer,
            configuration_source: source.into(),
            configuration_sha256: format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(&(source, args, env, template.get_current_dir()))
                        .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?
                )
            ),
            executable: executable.path().into(),
            executable_sha256: executable.sha256().into(),
            executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
        };
        if let Some(expected) = expected {
            if expected.instance != instance {
                return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
            }
        }
        let version_output =
            crate::runtime::process::verify_command(executable.path().as_os_str(), &["--version"])
                .map_err(|_| "CODEX_RUNTIME_UNAVAILABLE")?;
        let version = reported_cli_version(&version_output);
        executable
            .validate()
            .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_CHANGED")?;
        let binding = SessionExecutorBinding {
            schema_version: BindingSchema::V1,
            instance,
            version: ExecutorVersion {
                configured: None,
                reported_name: None,
                reported_version: Some(version),
                source: Some(VersionSource::CliVersion),
            },
            observed_at: chrono::Utc::now().to_rfc3339(),
        };
        binding.validate(PROVIDER)?;
        if let Some(expected) = expected {
            if expected.version.configured != binding.version.configured
                || expected.version.reported_version != binding.version.reported_version
                || expected.version.source != binding.version.source
            {
                return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
            }
        }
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
        let observed_at = binding.observed_at.clone();
        Ok((
            command,
            Self {
                executable,
                binding,
                pid: 0,
                observed_at,
            },
        ))
    }

    pub(super) fn initialized(
        &mut self,
        process: &CodexProcess,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<(), String> {
        self.validate_file()?;
        // Store the actual initialize identity separately from the actual CLI
        // version. Neither successful observation asserts authentication.
        self.binding.version.reported_name = Some(process.initialized_user_agent.clone());
        self.binding.validate(PROVIDER)?;
        if let Some(expected) = expected {
            expected.ensure_matches(&self.binding)?;
        }
        self.pid = process.id();
        self.observed_at = chrono::Utc::now().to_rfc3339();
        Ok(())
    }

    pub(super) fn validate_file(&self) -> Result<(), String> {
        self.executable
            .validate()
            .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_CHANGED".into())
    }

    pub(super) fn annotate(
        &self,
        event: &mut crate::session_service::runtime::events::SessionRuntimeEvent,
    ) {
        if event.event_type == "turn.started" {
            event.payload["executor_binding"] =
                serde_json::to_value(&self.binding).expect("validated executor binding");
            event.payload["executor_launch"] =
                serde_json::json!({"pid":self.pid,"observed_at":self.observed_at});
        }
    }
}

fn reported_cli_version(output: &str) -> String {
    // The shared preflight joins stdout and stderr. Native CLI warnings can
    // contain paths and vary between launches, so keep the CLI version line.
    output
        .lines()
        .find(|line| {
            line.strip_prefix("codex-cli ")
                .is_some_and(|version| semver::Version::parse(version).is_ok())
        })
        .unwrap_or(output)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::reported_cli_version;

    #[test]
    fn codex_launch_version_excludes_stderr_and_keeps_existing_identity() {
        let version = "codex-cli 0.171.0-alpha.13.2";
        let warning = "WARNING: could not create PATH aliases";
        assert_eq!(reported_cli_version(version), version);
        assert_eq!(
            reported_cli_version(&format!("{version}\n{warning}")),
            version
        );
        assert_eq!(reported_cli_version("v22.18.0"), "v22.18.0");
    }
}
