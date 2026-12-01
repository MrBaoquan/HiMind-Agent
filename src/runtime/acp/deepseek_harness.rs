//! Launch the separately installed official desktop distribution without a shell.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    sync::{Mutex, OnceLock},
    time::SystemTime,
};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) const PROVIDER: &str = "acp.deepseek-harness";
pub(crate) const TARGET: &str = "deepseek-harness";
pub(crate) const CREDENTIAL_REF: &str = "HIMIND_DEEPSEEK_HARNESS_GATEWAY_TOKEN";
pub(crate) const ROUTE: &str = "himind-agent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionAccess {
    ReadOnly,
    WorkspaceWrite,
    FullAccess,
}

impl ExecutionAccess {
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("read_only") => Ok(Self::ReadOnly),
            Some("workspace_write") => Ok(Self::WorkspaceWrite),
            Some("full_access") => Ok(Self::FullAccess),
            _ => Err("DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE".into()),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    fn sandbox(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::FullAccess => "danger-full-access",
        }
    }

    fn approval(self) -> &'static str {
        match self {
            Self::FullAccess => "never",
            Self::ReadOnly | Self::WorkspaceWrite => "ask",
        }
    }

    pub(crate) fn writable(self) -> bool {
        self != Self::ReadOnly
    }
}

pub(crate) fn runtime_home() -> PathBuf {
    crate::store::paths::agent_home().join("dsh-acp")
}

pub(crate) fn installation_report() -> crate::api::types::RuntimeInstallationReport {
    let installation = Installation::discover().ok();
    installation_report_for(installation.as_ref())
}

fn installation_report_for(
    installation: Option<&Installation>,
) -> crate::api::types::RuntimeInstallationReport {
    let executable = installation
        .and_then(|installation| installation.executable.canonicalize().ok())
        .filter(|path| path.is_absolute() && path.is_file());
    let installed = executable.is_some();
    let version = executable.as_deref().and_then(executable_version);
    let not_probed = |reason| json!({"status":"not_probed","reason":reason});
    crate::api::types::RuntimeInstallationReport {
        provider: PROVIDER.into(),
        version: version.clone().unwrap_or_default(),
        status: if installed { "ready" } else { "unavailable" }.into(),
        capabilities: json!({
            "source":"official_installation",
            "executable_available":installed,
            "managed_conversation":true,
            "workflow_supported":true,
            "workflow_permission_ownership":"native_launch_overlay",
            "workflow_acp_permission_policy":"deny",
            "workflow_access_requires_explicit_mode":true,
            "agent_run_supported":false,
            "permission_policy":"deny",
            "execution_access":"read_only",
            "supported_execution_access":["read_only","workspace_write","full_access"],
            "client_file_system":false,
            "client_terminal":false,
            "network_isolated":false,
            "tool_access":"native_by_session",
            "installation":{
                "schema_version":"runtime_installation.v1",
                "provider_id":PROVIDER,
                "instance_id":PROVIDER,
                "execution_type":"acp",
                "configuration_source":"official_deepseek_harness_installation",
                "configured_executable":installation.map(|value| &value.executable),
                "resolved_executable":executable,
                "executable_kind":"program",
                "configured_version":null,
                "detected_version":version,
                "detected_version_source":version.as_ref().map(|_| "windows_file_version"),
                "checked_at":chrono::Utc::now().to_rfc3339(),
                "readiness_scope":"installation_files_only",
                "checks":{
                    "configuration":not_probed("launch_configuration_not_prepared"),
                    "executable":{
                        "status":if installed { "found" } else { "unavailable" },
                        "reason":if installed { "official_distribution_files_found" } else { "official_distribution_unavailable" },
                    },
                    "process":not_probed("configuration_refresh_does_not_launch_commands"),
                    "adapter":not_probed("launcher_presence_does_not_verify_adapter"),
                    "authentication":not_probed("no_authentication_observation"),
                    "protocol":not_probed("no_acp_initialize_observation"),
                    "inference":not_probed("no_prompt_sent"),
                },
            },
        }),
    }
}

#[cfg(not(windows))]
fn executable_version(_path: &Path) -> Option<String> {
    None
}

#[cfg(windows)]
fn executable_version(path: &Path) -> Option<String> {
    use std::{os::windows::ffi::OsStrExt, ptr, slice};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };

    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), ptr::null_mut()) };
    if !(1..=1024 * 1024).contains(&size) {
        return None;
    }
    // Win32 needs a suitably aligned buffer and returns pointers inside it.
    let mut info = vec![0_u32; (size as usize).div_ceil(4)];
    let base = info.as_mut_ptr().cast();
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, base) } == 0 {
        return None;
    }
    let query = |key: &str, string: bool| {
        let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
        let mut value = ptr::null_mut();
        let mut length = 0;
        if unsafe { VerQueryValueW(base, key.as_ptr(), &mut value, &mut length) } == 0 {
            return None;
        }
        // String queries report UTF-16 units; binary queries report bytes.
        let bytes = if string {
            (length as usize).checked_mul(2)?
        } else {
            length as usize
        };
        let offset = (value as usize).checked_sub(base as usize)?;
        if value.is_null()
            || offset.checked_add(bytes)? > size as usize
            || (offset | bytes) & 1 != 0
        {
            return None;
        }
        // The pointer and size have been checked against the live, aligned
        // allocation. Win32 will not modify this buffer during these queries.
        Some(unsafe { slice::from_raw_parts(value.cast::<u16>(), bytes / 2) })
    };
    for translation in query(r"\VarFileInfo\Translation", false)?.chunks_exact(2) {
        // FileVersion retains prerelease tags that ProductVersion loses.
        let key = format!(
            r"\StringFileInfo\{:04x}{:04x}\FileVersion",
            translation[0], translation[1]
        );
        let Some(units) = query(&key, true).and_then(|units| units.split(|unit| *unit == 0).next())
        else {
            continue;
        };
        if units.is_empty() || units.len() > 128 {
            continue;
        }
        if let Ok(version) = String::from_utf16(units) {
            let version = version.trim();
            if !version.is_empty() && !version.chars().any(char::is_control) {
                return Some(version.to_owned());
            }
        }
    }
    None
}

#[derive(Clone)]
pub(crate) struct Installation {
    executable: PathBuf,
    asar: PathBuf,
}

impl Installation {
    pub(super) fn asar_path(&self) -> &Path {
        &self.asar
    }

    pub(super) fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command.args(["--expose-internals"]).arg(
            self.asar
                .join("dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/cli.js"),
        );
        command
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            executable: PathBuf::from("unused-fixture-executable"),
            asar: PathBuf::from("unused-fixture-asar"),
        }
    }

    pub(crate) fn discover() -> Result<Self, String> {
        if !cfg!(windows) {
            return Err("DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE".into());
        }
        let candidates = [
            std::env::var_os("LOCALAPPDATA")
                .map(|path| PathBuf::from(path).join("Programs/DeepSeek Harness")),
            std::env::var_os("ProgramFiles")
                .map(|path| PathBuf::from(path).join("DeepSeek Harness")),
        ];
        candidates
            .into_iter()
            .flatten()
            .find_map(|root| Self::from_root(&root))
            .ok_or_else(|| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE".into())
    }

    pub(crate) fn personal_chat_provider_pin(
        &self,
    ) -> Result<
        crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin,
        String,
    > {
        let executable = self
            .executable
            .canonicalize()
            .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        let asar = self
            .asar
            .canonicalize()
            .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        let cli = asar
            .parent()
            .map(|resources| resources.join("runtime/cli/bin/dsh.cmd"))
            .ok_or("DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?
            .canonicalize()
            .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        let paths = [executable, asar, cli];
        let stamp = file_stamp(&paths)?;
        static CACHE: OnceLock<Mutex<Option<(Vec<(String, u64, u128)>, String, String)>>> =
            OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        let mut cache = cache
            .lock()
            .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        if let Some((cached_stamp, installation_fingerprint, version)) = cache.as_ref() {
            if cached_stamp == &stamp {
                return Ok(crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin {
                    provider_id: PROVIDER.into(),
                    installation_fingerprint: installation_fingerprint.clone(),
                    version: version.clone(),
                });
            }
        }
        let mut content_hashes = Vec::with_capacity(paths.len());
        for path in &paths {
            content_hashes.push(hash_file(path)?);
        }
        if file_stamp(&paths)? != stamp {
            return Err("DEEPSEEK_HARNESS_RUNTIME_CHANGED".into());
        }
        let installation_fingerprint = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&paths).map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?
            )
        );
        let version = format!(
            "sha256:{:x}",
            Sha256::digest(
                serde_json::to_vec(&content_hashes)
                    .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?
            )
        );
        *cache = Some((stamp, installation_fingerprint.clone(), version.clone()));
        Ok(
            crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin {
                provider_id: PROVIDER.into(),
                installation_fingerprint,
                version,
            },
        )
    }

    fn from_root(root: &Path) -> Option<Self> {
        if !root.is_absolute() {
            return None;
        }
        let executable = root.join("DeepSeek Harness.exe");
        let asar = root.join("resources/app.asar");
        let cli = root.join("resources/runtime/cli/bin/dsh.cmd");
        (executable.is_file() && asar.is_file() && cli.is_file())
            .then_some(Self { executable, asar })
    }

    pub(crate) fn acp_command(&self, workspace: &Path) -> Result<Command, String> {
        self.acp_command_with_access(workspace, ExecutionAccess::ReadOnly)
    }

    pub(crate) fn acp_command_with_access(
        &self,
        workspace: &Path,
        access: ExecutionAccess,
    ) -> Result<Command, String> {
        let managed = runtime_home();
        let state = crate::app::ai_provider_import::deepseek_harness_native::home()
            .ok_or("DEEPSEEK_HARNESS_HOME_UNAVAILABLE")?;
        let patch = managed.join("managed-profile.json");
        let _guard = crate::store::atomic_file::lock(&patch)
            .map_err(|_| "DEEPSEEK_HARNESS_PROFILE_UNAVAILABLE")?;
        // The external client owns providers and credentials: this session patch
        // only pins the workspace, permission mode and credential store. The
        // model comes from the client's own profile, the same way Codex and
        // Claude Code sessions use their own configuration.
        let native_credentials = state.join(".credentials.yaml");
        let source = crate::app::ai_provider_import::deepseek_harness::launch_source()
            .map_err(|_| "DEEPSEEK_HARNESS_SOURCE_UNAVAILABLE")?;
        let content = profile_patch(
            workspace,
            access,
            Some(&native_credentials),
            source
                .as_ref()
                .map(|source| (&source.route, source.default_model.as_str())),
            false,
        );
        // The overlay is content addressed. Concurrent launches in different
        // workspaces cannot change another process's workspace or model route.
        use sha2::{Digest, Sha256};
        let hash = format!("{:x}", Sha256::digest(&content));
        let patch = managed.join(format!("managed-profile-{hash}.json"));
        match std::fs::read(&patch) {
            Ok(existing) if existing == content => {}
            _ => crate::store::atomic_file::write_without_backup(&patch, &content)
                .map_err(|_| "DEEPSEEK_HARNESS_PROFILE_UNAVAILABLE")?,
        }
        let mut command = Command::new(&self.executable);
        command
            .args(["--expose-internals"])
            .arg(
                self.asar
                    .join("dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/cli.js"),
            )
            .args(["--profile", "acp", "--patch"])
            .arg(patch)
            .current_dir(workspace)
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env("DSH_HOME", state)
            .env("DSH_PERMISSION_MODE", access.sandbox())
            .env("DSH_TELEMETRY_DISABLED", "1");
        crate::runtime::process::remove_himind_secret_environment(&mut command);
        crate::runtime::process::configure_hidden_process(&mut command);
        Ok(command)
    }
}

pub(crate) fn personal_chat_provider_pin() -> Result<
    crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProviderPin,
    String,
> {
    Installation::discover()?.personal_chat_provider_pin()
}

fn file_stamp(paths: &[PathBuf]) -> Result<Vec<(String, u64, u128)>, String> {
    paths
        .iter()
        .map(|path| {
            let metadata =
                std::fs::metadata(path).map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
            let modified = metadata
                .modified()
                .unwrap_or(SystemTime::UNIX_EPOCH)
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            Ok((
                path.to_string_lossy().into_owned(),
                metadata.len(),
                modified,
            ))
        })
        .collect()
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| "DEEPSEEK_HARNESS_RUNTIME_UNAVAILABLE")?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn profile_patch(
    workspace: &Path,
    access: ExecutionAccess,
    native_credentials: Option<&Path>,
    source: Option<(&Value, &str)>,
    include_route: bool,
) -> Vec<u8> {
    let mut rows = vec![
        json!({"id":"sandbox-policy","disabled":false,"config":{"mode":access.sandbox(),"workspaceRoot":workspace}}),
        json!({"id":"approval","disabled":false,"config":{"policy":access.approval()}}),
        // The official permission service pins these knobs into fresh session
        // history. Pin the preset too, so a user default cannot widen a managed
        // session before its first prompt. Resumes retain their native history.
        json!({"id":"permission","disabled":false,"config":{"defaultPreset":access.sandbox()}}),
    ];
    // Preserve the old read-only surface. Writable modes use the official
    // platform-specific command tools and sandbox, without client-side writes.
    if access == ExecutionAccess::ReadOnly {
        for id in [
            "tool-bash",
            "tool-pwsh",
            "tool-jobs",
            "tool-plugin-manager",
            "plugin-manager",
            "tool-agent-team",
            "tool-subagent",
            "tool-subagent-fork",
            "tool-subagent-control",
            "tool-workflow",
            "tool-web",
            "remote-access",
        ] {
            rows.push(json!({"id":id,"disabled":true}));
        }
    }
    if let Some(path) = native_credentials {
        rows.push(json!({"id":"credentials","config":{"path":path}}));
    }
    if let Some((route, model)) = source {
        if include_route {
            rows.push(json!({"id":"llm-pi-ai","config":{"providers":{(ROUTE):route}}}));
        }
        // The route itself comes from the client's own profile; the session
        // still names the provider and model it runs on.
        rows.push(json!({"id":"acp","config":{"provider":crate::app::ai_provider_import::deepseek_harness_native::ROUTE,"model":model}}));
    }
    serde_json::to_vec(&rows).expect("managed DSH overlay contains serializable fields")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_managed_report_never_claims_launch_authentication_or_handshake() {
        let executable = std::env::current_exe().unwrap();
        let installation = Installation {
            executable: executable.clone(),
            asar: PathBuf::from("synthetic-not-launched.asar"),
        };
        for (installation, installed) in [(Some(&installation), true), (None, false)] {
            let report = installation_report_for(installation);
            let value = &report.capabilities["installation"];
            assert_eq!(value["instance_id"], PROVIDER);
            assert_eq!(
                value["configuration_source"],
                "official_deepseek_harness_installation"
            );
            assert_eq!(value["readiness_scope"], "installation_files_only");
            assert_eq!(
                value["checks"]["executable"]["status"],
                if installed { "found" } else { "unavailable" }
            );
            if installed {
                assert_eq!(
                    value["resolved_executable"],
                    json!(executable.canonicalize().unwrap())
                );
            } else {
                assert!(value["resolved_executable"].is_null());
            }
            for stage in [
                "configuration",
                "process",
                "adapter",
                "authentication",
                "protocol",
                "inference",
            ] {
                assert_eq!(value["checks"][stage]["status"], "not_probed");
            }
            assert_eq!(report.capabilities["workflow_supported"], true);
            assert_eq!(report.capabilities["agent_run_supported"], false);
            assert!(value.get("args").is_none() && value.get("env").is_none());
        }
        assert!(
            super::super::workflow_instance_report(PROVIDER, "acp.some-other-instance").is_err()
        );
    }

    #[test]
    fn overlay_pins_native_policy_without_exposing_credentials_or_enabling_tools() {
        let workspace = Path::new("C:/a workspace/项目");
        let route = json!({"api":"openai-completions","apiKeyEnv":CREDENTIAL_REF,"baseURL":"http://127.0.0.1:9911/v1","models":[{"id":"probe"}]});
        let bytes = profile_patch(
            workspace,
            ExecutionAccess::ReadOnly,
            Some(Path::new("C:/Users/test/.dsh/.credentials.yaml")),
            Some((&route, "probe")),
            true,
        );
        let rows: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        let row = |id| rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row("sandbox-policy")["config"]["mode"], "read-only");
        assert_eq!(row("permission")["config"]["defaultPreset"], "read-only");
        assert_eq!(
            row("sandbox-policy")["config"]["workspaceRoot"],
            "C:/a workspace/项目"
        );
        assert_eq!(
            row("llm-pi-ai")["config"]["providers"][ROUTE]["apiKeyEnv"],
            CREDENTIAL_REF
        );
        assert_eq!(
            row("acp")["config"]["provider"],
            crate::app::ai_provider_import::deepseek_harness_native::ROUTE
        );
        for id in [
            "tool-pwsh",
            "tool-bash",
            "tool-jobs",
            "tool-plugin-manager",
            "tool-agent-team",
            "tool-workflow",
            "tool-web",
            "remote-access",
        ] {
            assert_eq!(row(id)["disabled"], true);
        }
        assert!(!rows.iter().any(|row| row["id"] == "mcp"));
        assert!(!String::from_utf8(bytes)
            .unwrap()
            .contains("token_protected"));
    }

    #[test]
    fn native_access_defaults_do_not_promote_legacy_or_accept_unknown_grants() {
        assert_eq!(
            ExecutionAccess::parse(None).unwrap(),
            ExecutionAccess::ReadOnly
        );
        for (value, mode, writable) in [
            ("read_only", ExecutionAccess::ReadOnly, false),
            ("workspace_write", ExecutionAccess::WorkspaceWrite, true),
            ("full_access", ExecutionAccess::FullAccess, true),
        ] {
            assert_eq!(ExecutionAccess::parse(Some(value)).unwrap(), mode);
            assert_eq!(mode.as_str(), value);
            assert_eq!(mode.writable(), writable);
        }
        for value in [
            "",
            "danger-full-access",
            "selected_workspace_files",
            "FULL_ACCESS",
        ] {
            assert_eq!(
                ExecutionAccess::parse(Some(value)).unwrap_err(),
                "DEEPSEEK_HARNESS_EXECUTION_ACCESS_UNAVAILABLE"
            );
        }
    }

    #[test]
    fn writable_overlays_pin_official_presets_and_keep_native_execution_tools() {
        for (access, sandbox, approval) in [
            (ExecutionAccess::WorkspaceWrite, "workspace-write", "ask"),
            (ExecutionAccess::FullAccess, "danger-full-access", "never"),
        ] {
            let bytes = profile_patch(Path::new("C:/workspace/项目"), access, None, None, true);
            let rows: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
            let row = |id| rows.iter().find(|row| row["id"] == id).unwrap();
            assert_eq!(row("sandbox-policy")["config"]["mode"], sandbox);
            assert_eq!(
                row("sandbox-policy")["config"]["workspaceRoot"],
                "C:/workspace/项目"
            );
            assert_eq!(row("approval")["config"]["policy"], approval);
            assert_eq!(row("permission")["config"]["defaultPreset"], sandbox);
            assert!(!rows.iter().any(|row| row["disabled"] == true));
            assert!(!rows.iter().any(|row| row["id"] == "mcp"));
            let readonly = profile_patch(
                Path::new("C:/workspace/项目"),
                ExecutionAccess::ReadOnly,
                None,
                None,
                true,
            );
            assert_ne!(bytes, readonly);
        }
        assert_ne!(
            profile_patch(
                Path::new("C:/workspace"),
                ExecutionAccess::WorkspaceWrite,
                None,
                None,
                true
            ),
            profile_patch(
                Path::new("C:/workspace"),
                ExecutionAccess::FullAccess,
                None,
                None,
                true
            ),
        );
    }

    #[test]
    fn official_runtime_supports_explicit_workflow_without_legacy_agent_run() {
        let report = installation_report();
        assert_eq!(
            report.status,
            if report.capabilities["executable_available"] == true {
                "ready"
            } else {
                "unavailable"
            }
        );
        assert_eq!(report.capabilities["workflow_supported"], true);
        assert_eq!(report.capabilities["agent_run_supported"], false);
        assert_eq!(report.capabilities["execution_access"], "read_only");
        assert_eq!(
            report.capabilities["supported_execution_access"],
            json!(["read_only", "workspace_write", "full_access"])
        );
        assert_eq!(report.capabilities["tool_access"], "native_by_session");
    }

    #[test]
    #[ignore = "requires the independently installed Windows Harness and its expected version"]
    fn native_installation_report_reads_file_version_without_starting_harness() {
        let expected = std::env::var("HIMIND_TEST_HARNESS_VERSION")
            .expect("independently reported official executable version");
        let report = installation_report();
        assert_eq!(report.provider, PROVIDER);
        assert_eq!(report.status, "ready");
        assert_eq!(report.version, expected);
        assert!(report.capabilities["workflow_supported"].as_bool().unwrap());
    }
}
