//! Small launch/contract differences for the existing managed ACP owner.
//! OpenCode v2.4.0 (MIT) references and actual lifecycle receipts are recorded
//! in the native-executor long task R193/R198. No transport or ledger lives here.
use super::{deepseek_harness, resolve_executable, AcpProfile};
use serde_json::{json, Value};
use std::{path::Path, path::PathBuf, process::Command};

pub(crate) mod binding;
pub(crate) mod workbuddy;

pub(crate) use deepseek_harness::ExecutionAccess;
pub(crate) const OPENCODE_PROVIDER: &str = "acp.opencode";
pub(crate) const WORKBUDDY_PROVIDER: &str = "acp.workbuddy";
pub(crate) const ANTIGRAVITY_PROVIDER: &str = "acp.antigravity";

pub(crate) fn supports_opencode_access_change(version: &str) -> bool {
    super::opencode_session::supports_access_change(version)
}

/// The protocol adapter and the selected configuration instance are distinct.
/// Only OpenCode currently supports multiple managed ACP launch profiles.
pub(crate) fn selected_instance(
    backend: Backend,
    selected: Option<&str>,
) -> Result<String, String> {
    let instance = selected.unwrap_or(backend.provider());
    if backend != Backend::OpenCode {
        return if instance == backend.provider() {
            Ok(instance.into())
        } else {
            Err("SESSION_EXECUTOR_INSTANCE_UNSUPPORTED".into())
        };
    }
    let valid = instance.strip_prefix("acp.").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 64
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    });
    if !valid {
        return Err("SESSION_EXECUTOR_INSTANCE_INVALID".into());
    }
    Ok(instance.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Harness,
    OpenCode,
    WorkBuddy,
    Antigravity,
}

impl Backend {
    pub(crate) fn for_provider(provider: &str) -> Option<Self> {
        match provider {
            deepseek_harness::PROVIDER => Some(Self::Harness),
            OPENCODE_PROVIDER => Some(Self::OpenCode),
            WORKBUDDY_PROVIDER => Some(Self::WorkBuddy),
            ANTIGRAVITY_PROVIDER => Some(Self::Antigravity),
            _ => None,
        }
    }

    pub(crate) fn provider(self) -> &'static str {
        match self {
            Self::Harness => deepseek_harness::PROVIDER,
            Self::OpenCode => OPENCODE_PROVIDER,
            Self::WorkBuddy => WORKBUDDY_PROVIDER,
            Self::Antigravity => ANTIGRAVITY_PROVIDER,
        }
    }

    pub(crate) fn namespace(self) -> &'static str {
        match self {
            Self::Harness => "deepseek",
            Self::OpenCode => "opencode",
            Self::WorkBuddy => "workbuddy",
            Self::Antigravity => "antigravity",
        }
    }

    pub(crate) fn error(self, error: String) -> String {
        if self == Self::OpenCode {
            if let Some(suffix) = error.strip_prefix("DEEPSEEK_HARNESS_") {
                return format!("OPENCODE_{suffix}");
            }
        }
        if self == Self::WorkBuddy {
            if let Some(suffix) = error.strip_prefix("DEEPSEEK_HARNESS_") {
                return format!("WORKBUDDY_{suffix}");
            }
        }
        if self == Self::Antigravity {
            if let Some(suffix) = error.strip_prefix("DEEPSEEK_HARNESS_") {
                return format!("ANTIGRAVITY_{suffix}");
            }
        }
        error
    }

    pub(crate) fn access(self, value: Option<&str>) -> Result<ExecutionAccess, String> {
        let access = ExecutionAccess::parse(value).map_err(|error| self.error(error))?;
        if self == Self::OpenCode && access == ExecutionAccess::WorkspaceWrite {
            // File globs and cwd cannot confine arbitrary native shell commands.
            return Err("OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE".into());
        }
        if self == Self::WorkBuddy && access == ExecutionAccess::WorkspaceWrite {
            return Err("WORKBUDDY_WORKSPACE_SANDBOX_UNAVAILABLE".into());
        }
        if self == Self::Antigravity && access == ExecutionAccess::WorkspaceWrite {
            return Err("ANTIGRAVITY_WORKSPACE_SANDBOX_UNAVAILABLE".into());
        }
        Ok(access)
    }

    pub(crate) fn handshake_matches(self, reply: &Value) -> bool {
        let name = match self {
            Self::Harness => "deepseek-harness-acp",
            Self::OpenCode => "OpenCode",
            Self::WorkBuddy => {
                return reply["protocolVersion"] == 1
                    && reply["agentCapabilities"]["loadSession"] == true
            }
            Self::Antigravity => "Antigravity ACP Server",
        };
        reply["protocolVersion"] == 1
            && reply["agentInfo"]["name"] == name
            && reply["agentCapabilities"]["sessionCapabilities"]["resume"].is_object()
            && reply["agentCapabilities"]["sessionCapabilities"]["close"].is_object()
    }

    pub(crate) fn close_after_create(self) -> bool {
        // OpenCode explicitly discards sessions that were created but never
        // prompted when close is sent by their creating ACP service instance.
        self == Self::Harness
    }

    pub(crate) fn model_parts(self, value: &str) -> Option<[String; 2]> {
        let route = match self {
            Self::Harness => {
                let route: Vec<String> = serde_json::from_str(value).ok()?;
                <[String; 2]>::try_from(route).ok()?
            }
            Self::OpenCode => {
                let (provider, model) = value.split_once('/')?;
                [provider.to_owned(), model.to_owned()]
            }
            Self::WorkBuddy | Self::Antigravity => return None,
        };
        route
            .iter()
            .all(|part| {
                !part.is_empty() && part.len() <= 256 && !part.chars().any(char::is_control)
            })
            .then_some(route)
    }

    pub(crate) fn permission_outcome(
        self,
        access: ExecutionAccess,
        active_session: Option<&str>,
        params: &Value,
    ) -> Value {
        if matches!(self, Self::OpenCode | Self::Antigravity)
            && access == ExecutionAccess::FullAccess
            && active_session.is_some()
            && params["sessionId"].as_str() == active_session
        {
            if let Some(option) = params["options"].as_array().and_then(|options| {
                options.iter().find(|option| {
                    option["kind"] == "allow_once"
                        && option["optionId"].as_str().is_some_and(|id| {
                            !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
                        })
                })
            }) {
                return json!({"outcome":"selected","optionId":option["optionId"]});
            }
        }
        json!({"outcome":"cancelled"})
    }
}

/// Only a directory candidate; discovery still resolves and validates the exact
/// executable before any selected instance is used. This does not prove readiness.
pub(crate) fn opencode_profile_candidate(executable: &Path, args: &[String]) -> bool {
    args == ["acp"]
        && executable
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                ["opencode", "opencode-cli"]
                    .iter()
                    .any(|allowed| name.eq_ignore_ascii_case(allowed))
            })
}

/// Google documents the CLI's ACP entry point as `agy acp` and identifies its
/// server during ACP initialize. Keep discovery bound to that executable/arg pair.
pub(crate) fn antigravity_profile_candidate(executable: &Path, args: &[String]) -> bool {
    if args.first().map(String::as_str) != Some("acp")
        || !executable
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("agy"))
    {
        return false;
    }
    // These public CLI flags permit a separate configuration without changing
    // HOME or borrowing another client's identity. No auto-approve flag.
    let mut remaining = args[1..].iter();
    while let Some(flag) = remaining.next() {
        match flag.as_str() {
            "--disable-telemetry" => {}
            "--gemini-dir" | "--app-data-dir" => {
                let Some(path) = remaining.next().filter(|path| {
                    !path.is_empty()
                        && !path.starts_with('-')
                        && !path.chars().any(char::is_control)
                }) else {
                    return false;
                };
                if flag == "--gemini-dir" && !Path::new(path).is_absolute() {
                    return false;
                }
                if flag == "--app-data-dir"
                    && !Path::new(path)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

#[derive(Clone)]
pub(crate) struct Installation(Installed);

#[derive(Clone)]
enum Installed {
    Harness(deepseek_harness::Installation),
    WorkBuddy(workbuddy::Installation),
    Antigravity {
        instance_id: String,
        executable: PathBuf,
        profile: AcpProfile,
    },
    OpenCode {
        instance_id: String,
        executable: PathBuf,
        profile: AcpProfile,
        desktop_fallback: bool,
    },
    #[cfg(test)]
    ProtocolFixture {
        backend: Backend,
        instance_id: String,
        executable: PathBuf,
        args: Vec<String>,
    },
}

impl Installation {
    #[cfg(test)]
    pub(crate) fn protocol_fixture(
        backend: Backend,
        executable: PathBuf,
        args: Vec<String>,
    ) -> Self {
        Self(Installed::ProtocolFixture {
            backend,
            instance_id: backend.provider().into(),
            executable,
            args,
        })
    }

    pub(crate) fn discover(backend: Backend) -> Result<Self, String> {
        Self::discover_instance(backend, None)
    }

    pub(crate) fn discover_instance(
        backend: Backend,
        selected: Option<&str>,
    ) -> Result<Self, String> {
        let instance_id = selected_instance(backend, selected)?;
        match backend {
            Backend::Harness => deepseek_harness::Installation::discover()
                .map(|installation| Self(Installed::Harness(installation))),
            Backend::WorkBuddy => workbuddy::resolve_candidate()
                .map(|installation| Self(Installed::WorkBuddy(installation))),
            Backend::Antigravity => {
                let profile = super::antigravity_native_profile(&instance_id)?;
                Self::resolve_antigravity(instance_id, profile)
            }
            Backend::OpenCode => {
                let profile = super::opencode_native_profile(&instance_id)?;
                Self::resolve_opencode(instance_id, profile)
            }
        }
    }

    pub(super) fn resolve_opencode(
        instance_id: String,
        profile: AcpProfile,
    ) -> Result<Self, String> {
        let configured = if Path::new(&profile.executable).is_absolute() {
            resolve_executable(&profile.executable).ok()
        } else if Path::new(&profile.executable).components().count() == 1 {
            crate::runtime::process::resolve_local_executable(&profile.executable)
        } else {
            None
        };
        #[cfg(windows)]
        let discovered = if configured.is_none()
            && instance_id == OPENCODE_PROVIDER
            && profile.source == "agent"
            && opencode_profile_candidate(Path::new(&profile.executable), &profile.args)
            && follows_desktop_updates(&profile)
        {
            super::resolve_opencode_desktop_cli(Path::new(&profile.executable))
        } else {
            None
        };
        #[cfg(not(windows))]
        let discovered = None;
        let desktop_fallback = discovered.is_some();
        let executable = configured
            .or(discovered)
            .ok_or("OPENCODE_RUNTIME_UNAVAILABLE")?;
        if !opencode_profile_candidate(&executable, &profile.args)
            || (cfg!(windows) && executable.extension().and_then(|ext| ext.to_str()) != Some("exe"))
        {
            return Err("OPENCODE_NATIVE_EXECUTABLE_REQUIRED".into());
        }
        Ok(Self(Installed::OpenCode {
            instance_id,
            executable,
            profile,
            desktop_fallback,
        }))
    }

    pub(super) fn resolve_antigravity(
        instance_id: String,
        profile: AcpProfile,
    ) -> Result<Self, String> {
        let executable = if Path::new(&profile.executable).is_absolute() {
            resolve_executable(&profile.executable).ok()
        } else if Path::new(&profile.executable).components().count() == 1 {
            crate::runtime::process::resolve_local_executable(&profile.executable)
        } else {
            None
        }
        .ok_or("ANTIGRAVITY_RUNTIME_UNAVAILABLE")?;
        if !antigravity_profile_candidate(&executable, &profile.args)
            || (cfg!(windows) && executable.extension().and_then(|ext| ext.to_str()) != Some("exe"))
        {
            return Err("ANTIGRAVITY_PROFILE_INVALID".into());
        }
        Ok(Self(Installed::Antigravity {
            instance_id,
            executable,
            profile,
        }))
    }

    pub(super) fn staging_workbuddy(installation: workbuddy::Installation) -> Self {
        Self(Installed::WorkBuddy(installation))
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self(Installed::Harness(deepseek_harness::Installation::fixture()))
    }

    #[cfg(test)]
    pub(crate) fn opencode_fixture() -> Self {
        Self(Installed::OpenCode {
            instance_id: OPENCODE_PROVIDER.into(),
            executable: PathBuf::from("unused-opencode-fixture"),
            desktop_fallback: false,
            profile: AcpProfile {
                executable: String::new(),
                args: vec!["acp".into()],
                env: Default::default(),
                version: String::new(),
                permission_policy: String::new(),
                source: String::new(),
            },
        })
    }

    pub(crate) fn backend(&self) -> Backend {
        match &self.0 {
            Installed::Harness(_) => Backend::Harness,
            Installed::OpenCode { .. } => Backend::OpenCode,
            Installed::WorkBuddy(_) => Backend::WorkBuddy,
            Installed::Antigravity { .. } => Backend::Antigravity,
            #[cfg(test)]
            Installed::ProtocolFixture { backend, .. } => *backend,
        }
    }

    pub(crate) fn uses_desktop_fallback(&self) -> bool {
        matches!(
            &self.0,
            Installed::OpenCode {
                desktop_fallback: true,
                ..
            }
        )
    }

    pub(crate) fn resolved_opencode_executable(&self) -> Option<&Path> {
        match &self.0 {
            Installed::OpenCode { executable, .. } => Some(executable),
            _ => None,
        }
    }

    pub(crate) fn resolved_antigravity_executable(&self) -> Option<&Path> {
        match &self.0 {
            Installed::Antigravity { executable, .. } => Some(executable),
            _ => None,
        }
    }

    pub(crate) fn workflow_profile(&self) -> Result<AcpProfile, String> {
        match &self.0 {
            Installed::OpenCode {
                executable,
                profile,
                ..
            } => {
                let mut frozen = profile.clone();
                frozen.executable = executable.to_string_lossy().into_owned();
                Ok(frozen)
            }
            Installed::Antigravity {
                executable,
                profile,
                ..
            } => {
                let mut frozen = profile.clone();
                frozen.executable = executable.to_string_lossy().into_owned();
                Ok(frozen)
            }
            _ => Err("WORKFLOW_EXECUTOR_INSTANCE_UNSUPPORTED".into()),
        }
    }

    pub(crate) fn instance_id(&self) -> &str {
        match &self.0 {
            Installed::Harness(_) => deepseek_harness::PROVIDER,
            Installed::WorkBuddy(_) => WORKBUDDY_PROVIDER,
            Installed::OpenCode { instance_id, .. } => instance_id,
            Installed::Antigravity { instance_id, .. } => instance_id,
            #[cfg(test)]
            Installed::ProtocolFixture { instance_id, .. } => instance_id,
        }
    }

    pub(crate) fn current(&self) -> Result<Self, String> {
        match &self.0 {
            // Read the same selected profile again. A removed, disabled or
            // changed profile never falls back to another configured program.
            Installed::OpenCode { instance_id, .. } => {
                Self::discover_instance(Backend::OpenCode, Some(instance_id))
            }
            Installed::WorkBuddy(_) => Self::discover(Backend::WorkBuddy),
            Installed::Antigravity { instance_id, .. } => {
                Self::discover_instance(Backend::Antigravity, Some(instance_id))
            }
            _ => Ok(self.clone()),
        }
    }

    pub(crate) fn launch_candidates(&self, expected: Option<&Path>) -> Vec<Self> {
        #[cfg(windows)]
        if let Installed::OpenCode {
            instance_id,
            profile,
            ..
        } = &self.0
        {
            if instance_id == OPENCODE_PROVIDER
                && profile.source == "agent"
                && follows_desktop_updates(profile)
            {
                let anchor = Path::new(&profile.executable);
                let mut candidates = super::opencode_desktop_cli_candidates(anchor);
                let configured = resolve_executable(&profile.executable)
                    .ok()
                    .and_then(|file| file.canonicalize().ok());
                if let Some(configured) = configured.as_ref() {
                    candidates.retain(|file| file != configured);
                    candidates.insert(0, configured.clone());
                }
                if let Some(expected) = expected {
                    candidates.retain(|file| file == expected);
                }
                if !candidates.is_empty() {
                    return candidates
                        .into_iter()
                        .map(|candidate| {
                            Self(Installed::OpenCode {
                                instance_id: instance_id.clone(),
                                desktop_fallback: configured.as_ref() != Some(&candidate),
                                executable: candidate,
                                profile: profile.clone(),
                            })
                        })
                        .collect();
                }
            }
        }
        let _ = expected;
        vec![self.clone()]
    }

    pub(crate) fn allows_desktop_migration(&self, previous: &Path, next: &Path) -> bool {
        #[cfg(windows)]
        if let Installed::OpenCode {
            instance_id,
            profile,
            ..
        } = &self.0
        {
            if instance_id == OPENCODE_PROVIDER
                && profile.source == "agent"
                && follows_desktop_updates(profile)
            {
                let anchor = Path::new(&profile.executable);
                let same_channel = |left: &semver::Version, right: &semver::Version| {
                    left.pre.as_str().split('.').next() == right.pre.as_str().split('.').next()
                };
                return super::opencode_desktop_cli_source(anchor).is_some_and(
                    |(root, channel)| {
                        super::opencode_desktop_cli_source(previous).is_some_and(
                            |(old_root, old)| old_root == root && same_channel(&channel, &old),
                        ) && super::opencode_desktop_cli_source(next).is_some_and(
                            |(new_root, new)| new_root == root && same_channel(&channel, &new),
                        )
                    },
                );
            }
        }
        let _ = (previous, next);
        false
    }

    #[cfg(test)]
    pub(crate) fn with_fixture_instance(mut self, instance: &str) -> Self {
        let instance = selected_instance(self.backend(), Some(instance)).unwrap();
        match &mut self.0 {
            Installed::ProtocolFixture { instance_id, .. } => *instance_id = instance,
            _ => panic!("Only synthetic protocol fixtures may override their test instance"),
        }
        self
    }

    pub(crate) fn acp_command_with_access(
        &self,
        workspace: &Path,
        access: ExecutionAccess,
    ) -> Result<Command, String> {
        match &self.0 {
            Installed::Harness(installation) => {
                installation.acp_command_with_access(workspace, access)
            }
            Installed::WorkBuddy(installation) => {
                Backend::WorkBuddy.access(Some(access.as_str()))?;
                Ok(installation.command(workspace))
            }
            Installed::Antigravity {
                executable,
                profile,
                ..
            } => {
                Backend::Antigravity.access(Some(access.as_str()))?;
                let mut command = Command::new(executable);
                command.args(&profile.args).current_dir(workspace);
                crate::runtime::process::remove_himind_secret_environment(&mut command);
                command.envs(&profile.env);
                crate::runtime::process::configure_hidden_process(&mut command);
                Ok(command)
            }
            Installed::OpenCode {
                executable,
                profile,
                ..
            } => {
                Backend::OpenCode.access(Some(access.as_str()))?;
                let mut profile = profile.clone();
                let prompt = profile.permission_policy.trim() == "prompt";
                apply_opencode_profile_access_with_prompt(&mut profile, access, prompt)?;
                let mut command = Command::new(executable);
                command.args(&profile.args).current_dir(workspace);
                crate::runtime::process::remove_himind_secret_environment(&mut command);
                command.envs(&profile.env);
                crate::runtime::process::configure_hidden_process(&mut command);
                Ok(command)
            }
            #[cfg(test)]
            Installed::ProtocolFixture {
                executable, args, ..
            } => {
                let mut command = Command::new(executable);
                command.args(args).current_dir(workspace);
                crate::runtime::process::remove_himind_secret_environment(&mut command);
                crate::runtime::process::configure_hidden_process(&mut command);
                Ok(command)
            }
        }
    }

    pub(crate) fn require_native_account_config(&self) -> Result<(), String> {
        if matches!(&self.0, Installed::WorkBuddy(installation) if !installation.config().is_dir())
        {
            return Err("WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE".into());
        }
        Ok(())
    }

    pub(super) fn prompts_for_permissions(&self) -> bool {
        matches!(&self.0, Installed::OpenCode { profile, .. } if profile.permission_policy.trim() == "prompt")
    }
}

#[cfg(windows)]
fn follows_desktop_updates(profile: &AcpProfile) -> bool {
    crate::store::acp_profiles::list().is_ok_and(|profiles| {
        profiles.into_iter().any(|current| {
            current.provider_id == OPENCODE_PROVIDER
                && current.enabled
                && current.executable == profile.executable
                && current.args == profile.args
                && current.env == profile.env
                && current.version == profile.version
                && current.permission_policy == profile.permission_policy
                && current.follow_desktop_updates != Some(false)
        })
    })
}

/// Shared native agent-mode contract; permission policy remains independent.
pub(crate) fn opencode_build_mode(config: &Value) -> Result<bool, String> {
    let options = config["configOptions"]
        .as_array()
        .ok_or("OPENCODE_NATIVE_MODE_UNAVAILABLE")?;
    let mut modes = options.iter().filter(|option| option["id"] == "mode");
    let mode = modes.next().ok_or("OPENCODE_NATIVE_MODE_UNAVAILABLE")?;
    if modes.next().is_some() {
        return Err("OPENCODE_NATIVE_MODE_UNAVAILABLE".into());
    }
    if mode["currentValue"] == "build" {
        return Ok(true);
    }
    if mode["options"].as_array().is_some_and(|options| {
        options
            .iter()
            .filter(|option| option["value"] == "build")
            .count()
            == 1
    }) {
        Ok(false)
    } else {
        Err("OPENCODE_NATIVE_MODE_UNAVAILABLE".into())
    }
}

/// Shared by managed sessions and Workflow ACP. Only the launch-local copy is
/// changed; profile files and the parent process environment are never written.
pub(super) fn apply_opencode_profile_access(
    profile: &mut AcpProfile,
    access: ExecutionAccess,
) -> Result<(), String> {
    apply_opencode_profile_access_with_prompt(profile, access, false)
}

fn apply_opencode_profile_access_with_prompt(
    profile: &mut AcpProfile,
    access: ExecutionAccess,
    prompt: bool,
) -> Result<(), String> {
    // Command environment keys are case-insensitive on Windows. Workflow ACP
    // also trims profile keys at launch. Reject ambiguous aliases and replace
    // the single effective key, so env iteration can never widen the overlay.
    let is_config_key = |key: &str| key.trim().eq_ignore_ascii_case("OPENCODE_CONFIG_CONTENT");
    let mut configured = profile.env.iter().filter(|(key, _)| is_config_key(key));
    let inherited = configured.next().map(|(_, value)| value.clone());
    if configured.next().is_some() {
        return Err("OPENCODE_PROFILE_INVALID".into());
    }
    let inherited = inherited.or_else(|| std::env::var("OPENCODE_CONFIG_CONTENT").ok());
    let overlay = permission_overlay(inherited.as_deref(), access, prompt)?;
    profile.env.retain(|key, _| !is_config_key(key));
    profile
        .env
        .insert("OPENCODE_CONFIG_CONTENT".into(), overlay);
    Ok(())
}

fn permission_overlay(
    content: Option<&str>,
    access: ExecutionAccess,
    prompt: bool,
) -> Result<String, String> {
    Backend::OpenCode.access(Some(access.as_str()))?;
    let mut config = match content.filter(|value| !value.trim().is_empty()) {
        Some(value) if value.len() <= 1024 * 1024 => {
            serde_json::from_str::<Value>(value).map_err(|_| "OPENCODE_PROFILE_INVALID")?
        }
        Some(_) => return Err("OPENCODE_PROFILE_INVALID".into()),
        None => json!({}),
    };
    let object = config.as_object_mut().ok_or("OPENCODE_PROFILE_INVALID")?;
    object.insert(
        "permissions".into(),
        match access {
            ExecutionAccess::ReadOnly => json!([
                {"action":"*","resource":"*","effect":"deny"},
                {"action":"read","resource":"*","effect":"allow"}
            ]),
            ExecutionAccess::FullAccess => {
                json!([{"action":"*","resource":"*","effect":if prompt { "ask" } else { "allow" }}])
            }
            ExecutionAccess::WorkspaceWrite => unreachable!("workspace access was rejected above"),
        },
    );
    serde_json::to_string(&config).map_err(|_| "OPENCODE_PROFILE_INVALID".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_build_mode_contract_rejects_missing_or_ambiguous_mode() {
        let build = json!({"id":"mode","currentValue":"build"});
        let plan = json!({"id":"mode","currentValue":"plan","options":[{"value":"plan"},{"value":"build"}]});
        assert!(opencode_build_mode(&json!({"configOptions":[build.clone()]})).unwrap());
        assert!(!opencode_build_mode(&json!({"configOptions":[plan.clone()]})).unwrap());
        for config in [
            Value::Null,
            json!({"configOptions":[]}),
            json!({"configOptions":[build.clone(),build]}),
            json!({"configOptions":[{"id":"mode","currentValue":"plan","options":[{"value":"build"},{"value":"build"}]}]}),
            json!({"configOptions":[{"id":"mode","currentValue":"plan"}]}),
        ] {
            assert_eq!(
                opencode_build_mode(&config).unwrap_err(),
                "OPENCODE_NATIVE_MODE_UNAVAILABLE"
            );
        }
    }

    #[test]
    fn modes_and_empty_session_policy_never_silently_promote_or_discard() {
        assert_eq!(
            Backend::OpenCode.access(None).unwrap(),
            ExecutionAccess::ReadOnly
        );
        assert!(Backend::Harness.access(Some("workspace_write")).is_ok());
        assert_eq!(
            Backend::OpenCode
                .access(Some("workspace_write"))
                .unwrap_err(),
            "OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"
        );
        assert_eq!(
            Backend::OpenCode
                .access(Some("danger-full-access"))
                .unwrap_err(),
            "OPENCODE_EXECUTION_ACCESS_UNAVAILABLE"
        );
        assert!(!Backend::OpenCode.close_after_create());
        assert!(Backend::Harness.close_after_create());
        assert!(!Backend::Antigravity.close_after_create());
        assert!(Backend::Antigravity.access(Some("full_access")).is_ok());
        assert_eq!(
            Backend::Antigravity
                .access(Some("workspace_write"))
                .unwrap_err(),
            "ANTIGRAVITY_WORKSPACE_SANDBOX_UNAVAILABLE"
        );
    }

    #[test]
    fn antigravity_is_bound_to_the_official_cli_identity_and_permission_prompt() {
        let mut reply = json!({
            "protocolVersion":1,
            "agentInfo":{"name":"Antigravity ACP Server","version":"1.5.20"},
            "agentCapabilities":{"sessionCapabilities":{"resume":{},"close":{}}}
        });
        assert_eq!(
            Backend::for_provider(ANTIGRAVITY_PROVIDER),
            Some(Backend::Antigravity)
        );
        assert_eq!(
            selected_instance(Backend::Antigravity, None).unwrap(),
            ANTIGRAVITY_PROVIDER
        );
        assert!(Backend::Antigravity.handshake_matches(&reply));
        reply["agentInfo"]["name"] = json!("unrelated ACP server");
        assert!(!Backend::Antigravity.handshake_matches(&reply));

        let request = json!({
            "sessionId":"native-session",
            "options":[{"kind":"allow_once","optionId":"allow-once"}]
        });
        assert_eq!(
            Backend::Antigravity.permission_outcome(
                ExecutionAccess::FullAccess,
                Some("native-session"),
                &request
            ),
            json!({"outcome":"selected","optionId":"allow-once"})
        );
        assert_eq!(
            Backend::Antigravity.permission_outcome(
                ExecutionAccess::FullAccess,
                Some("different-session"),
                &request
            ),
            json!({"outcome":"cancelled"})
        );
        assert_eq!(Backend::Antigravity.model_parts("gemini-3-pro"), None);
        assert!(antigravity_profile_candidate(
            Path::new("C:/tools/agy.exe"),
            &["acp".into()]
        ));
        assert!(!antigravity_profile_candidate(
            Path::new("C:/tools/agy.exe"),
            &["acp".into(), "--dangerously-skip-permissions".into()]
        ));
        assert!(!antigravity_profile_candidate(
            Path::new("C:/tools/other.exe"),
            &["acp".into()]
        ));
        assert!(antigravity_profile_candidate(
            Path::new("agy.exe"),
            &[
                "acp".into(),
                "--gemini-dir".into(),
                std::env::temp_dir().to_string_lossy().into_owned(),
                "--app-data-dir".into(),
                "antigravity-test".into(),
                "--disable-telemetry".into(),
            ]
        ));
        for extra in [
            vec!["--gemini-dir", "relative"],
            vec!["--app-data-dir", "../escape"],
            vec!["--override_user_agent_name", "Zed"],
        ] {
            let mut args = vec!["acp".to_owned()];
            args.extend(extra.into_iter().map(str::to_owned));
            assert!(!antigravity_profile_candidate(Path::new("agy.exe"), &args));
        }
        for (access, session) in [
            (ExecutionAccess::ReadOnly, Some("native-session")),
            (ExecutionAccess::FullAccess, None),
        ] {
            assert_eq!(
                Backend::Antigravity.permission_outcome(access, session, &request),
                json!({"outcome":"cancelled"})
            );
        }
    }

    #[test]
    fn handshake_and_model_encodings_are_backend_specific() {
        let mut reply = json!({"protocolVersion":1,"agentInfo":{"name":"OpenCode"},"agentCapabilities":{"sessionCapabilities":{"resume":{},"close":{}}}});
        assert!(Backend::OpenCode.handshake_matches(&reply));
        assert!(!Backend::Harness.handshake_matches(&reply));
        reply["agentInfo"]["name"] = json!("deepseek-harness-acp");
        assert!(Backend::Harness.handshake_matches(&reply));
        reply["agentCapabilities"]["sessionCapabilities"]["resume"] = Value::Null;
        assert!(!Backend::Harness.handshake_matches(&reply));
        assert_eq!(
            Backend::OpenCode.model_parts("himind/deepseek-xlcx/deepseek-v4.1"),
            Some(["himind".into(), "deepseek-xlcx/deepseek-v4.1".into()])
        );
        assert_eq!(
            Backend::Harness.model_parts(r#"["route","model"]"#),
            Some(["route".into(), "model".into()])
        );
        assert_eq!(
            Backend::Harness.model_parts(r#"["路由 名称","模型 名称"]"#),
            Some(["路由 名称".into(), "模型 名称".into()])
        );
        assert!(Backend::Harness.model_parts("himind/model").is_none());
        assert!(Backend::OpenCode
            .model_parts(r#"["route","model"]"#)
            .is_none());
    }

    #[test]
    fn process_overlay_preserves_integrations_and_changes_only_native_permissions() {
        let original = json!({"provider":{"test":{"name":"preserve"}},"plugins":["kept"],"mcp":{"test":{"enabled":true}},"permissions":[{"action":"*","resource":"*","effect":"allow"}]});
        let readonly: Value = serde_json::from_str(
            &permission_overlay(
                Some(&original.to_string()),
                ExecutionAccess::ReadOnly,
                false,
            )
            .unwrap(),
        )
        .unwrap();
        for key in ["provider", "plugins", "mcp"] {
            assert_eq!(readonly[key], original[key]);
        }
        assert_eq!(
            readonly["permissions"],
            json!([{"action":"*","resource":"*","effect":"deny"},{"action":"read","resource":"*","effect":"allow"}])
        );
        let full: Value = serde_json::from_str(
            &permission_overlay(
                Some(&original.to_string()),
                ExecutionAccess::FullAccess,
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(full, original);
        for value in ["{broken", "[]", "null"] {
            assert_eq!(
                permission_overlay(Some(value), ExecutionAccess::ReadOnly, false).unwrap_err(),
                "OPENCODE_PROFILE_INVALID"
            );
        }
        assert!(permission_overlay(None, ExecutionAccess::WorkspaceWrite, false).is_err());
        let asked: Value = serde_json::from_str(
            &permission_overlay(None, ExecutionAccess::FullAccess, true).unwrap(),
        )
        .unwrap();
        assert_eq!(asked["permissions"][0]["effect"], "ask");
    }

    #[test]
    fn full_access_native_asks_require_the_exact_active_session_and_allow_once_option() {
        let request = json!({"sessionId":"native-a","options":[{"kind":"allow_always","optionId":"persistent"},{"kind":"allow_once","optionId":"once"}]});
        assert_eq!(
            Backend::OpenCode.permission_outcome(
                ExecutionAccess::FullAccess,
                Some("native-a"),
                &request
            ),
            json!({"outcome":"selected","optionId":"once"})
        );
        for (backend, access, session) in [
            (
                Backend::Harness,
                ExecutionAccess::FullAccess,
                Some("native-a"),
            ),
            (
                Backend::OpenCode,
                ExecutionAccess::ReadOnly,
                Some("native-a"),
            ),
            (
                Backend::OpenCode,
                ExecutionAccess::FullAccess,
                Some("native-b"),
            ),
            (Backend::OpenCode, ExecutionAccess::FullAccess, None),
        ] {
            assert_eq!(
                backend.permission_outcome(access, session, &request),
                json!({"outcome":"cancelled"})
            );
        }
        assert_eq!(Backend::OpenCode.permission_outcome(ExecutionAccess::FullAccess,Some("native-a"),&json!({"sessionId":"native-a","options":[{"kind":"allow_always","optionId":"persistent"}]})),json!({"outcome":"cancelled"}));
    }
}
