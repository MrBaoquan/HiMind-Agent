//! Observation of the existing CLI, never an authentication or inference probe.
use super::{wire, Access, PROVIDER};
use crate::runtime::acp::Executable;
use crate::store::local_runs::session_executor::{
    BindingSchema, ExecutableHashScope, ExecutionType, ExecutorInstance, ExecutorVersion,
    SessionExecutorBinding, VersionSource,
};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) struct Launch {
    executable: Executable,
    pub binding: SessionExecutorBinding,
}

impl Launch {
    pub(super) fn capture(
        path: &Path,
        workspace: &Path,
        access: Access,
        expected: Option<&SessionExecutorBinding>,
    ) -> Result<Self, String> {
        if let Some(expected) = expected {
            expected.validate(PROVIDER)?;
        }
        let executable =
            Executable::capture(path.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID")?)
                .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_UNAVAILABLE")?;
        // Bind the original static CLI policy, without per-turn UUID/resume,
        // temporary file-grant bridge, write-lease material or inherited secrets.
        // User/project/local settings remain native; their contents are not read
        // here, so this is not a complete snapshot of the native installation.
        let template = wire::command(
            executable.path(),
            workspace,
            "00000000-0000-4000-8000-000000000000",
            false,
            None,
            access,
        );
        let args = template
            .get_args()
            .map(|arg| arg.to_str().ok_or("SESSION_EXECUTOR_BINDING_INVALID"))
            .collect::<Result<Vec<_>, _>>()?;
        let source = "managed_claude_native_cli";
        let configuration_sha256 = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(source, args, workspace))
                    .map_err(|_| "SESSION_EXECUTOR_BINDING_INVALID")?
            )
        );
        let instance = ExecutorInstance {
            provider_id: PROVIDER.into(),
            instance_id: PROVIDER.into(),
            execution_type: ExecutionType::Cli,
            configuration_source: source.into(),
            configuration_sha256,
            executable: executable.path().to_path_buf(),
            executable_sha256: executable.sha256().into(),
            executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
        };
        if let Some(expected) = expected {
            if expected.instance != instance {
                return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
            }
        }
        let reported =
            crate::runtime::process::verify_command(executable.path().as_os_str(), &["--version"])
                .map_err(|_| "CLAUDE_RUNTIME_UNAVAILABLE")?;
        executable
            .validate()
            .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_CHANGED")?;
        let version = reported
            .trim()
            .strip_suffix(" (Claude Code)")
            .filter(|value| !value.is_empty())
            .ok_or("CLAUDE_RUNTIME_UNAVAILABLE")?;
        let binding = SessionExecutorBinding {
            schema_version: BindingSchema::V1,
            instance,
            version: ExecutorVersion {
                configured: None,
                reported_name: Some("Claude Code".into()),
                reported_version: Some(version.into()),
                source: Some(VersionSource::CliVersion),
            },
            observed_at: chrono::Utc::now().to_rfc3339(),
        };
        binding.validate(PROVIDER)?;
        if let Some(expected) = expected {
            expected.ensure_matches(&binding)?;
        }
        Ok(Self {
            executable,
            binding,
        })
    }

    pub(super) fn path(&self) -> &Path {
        self.executable.path()
    }

    pub(super) fn validate_file(&self) -> Result<(), String> {
        self.executable
            .validate()
            .map_err(|_| "SESSION_EXECUTOR_EXECUTABLE_CHANGED".into())
    }
}
