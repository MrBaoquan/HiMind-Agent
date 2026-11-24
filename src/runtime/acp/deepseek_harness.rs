//! Launch the separately installed official desktop distribution without a shell.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

pub(crate) const PROVIDER: &str = "acp.deepseek-harness";
pub(crate) const TARGET: &str = "deepseek-harness";
pub(crate) const CREDENTIAL_REF: &str = "HIMIND_DEEPSEEK_HARNESS_GATEWAY_TOKEN";
pub(crate) const ROUTE: &str = "himind-agent";

pub(crate) fn runtime_home() -> PathBuf {
    crate::store::paths::agent_home().join("deepseek-harness")
}

pub(crate) fn installation_report() -> crate::api::types::RuntimeInstallationReport {
    let installed = Installation::discover().is_ok();
    crate::api::types::RuntimeInstallationReport {
        provider: PROVIDER.into(),
        version: String::new(),
        status: if installed {
            "conversation_only"
        } else {
            "unavailable"
        }
        .into(),
        capabilities: json!({
            "source":"official_installation",
            "executable_available":installed,
            "managed_conversation":true,
            "workflow_supported":false,
            "agent_run_supported":false,
            "permission_policy":"deny",
            "execution_access":"read_only",
            "client_file_system":false,
            "client_terminal":false,
            "network_isolated":false,
            "tool_access":"read_only"
        }),
    }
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
        let managed = runtime_home();
        let state = managed.join("runtime");
        let patch = managed.join("managed-profile.json");
        let _guard = crate::store::atomic_file::lock(&patch)
            .map_err(|_| "DEEPSEEK_HARNESS_PROFILE_UNAVAILABLE")?;
        let source = crate::app::ai_provider_import::deepseek_harness::launch_source()
            .map_err(|_| "DEEPSEEK_HARNESS_SOURCE_UNAVAILABLE")?;
        let native_credentials = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join(".dsh/.credentials.yaml"));
        let content = profile_patch(
            workspace,
            native_credentials.as_deref(),
            source
                .as_ref()
                .map(|source| (&source.route, source.default_model.as_str())),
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
        let mut command = self.command();
        command
            .args(["--profile", "acp", "--patch"])
            .arg(patch)
            .current_dir(workspace)
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env("DSH_HOME", state)
            .env("DSH_PERMISSION_MODE", "read-only")
            .env("DSH_TELEMETRY_DISABLED", "1");
        command.env_remove(CREDENTIAL_REF);
        if let Some(source) = source {
            command.env(CREDENTIAL_REF, source.token);
        }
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
    native_credentials: Option<&Path>,
    source: Option<(&Value, &str)>,
) -> Vec<u8> {
    let mut rows = vec![
        json!({"id":"sandbox-policy","disabled":false,"config":{"mode":"read-only","workspaceRoot":workspace}}),
        json!({"id":"approval","disabled":false,"config":{"policy":"ask"}}),
    ];
    // Keep native project reads and remove execution surfaces that can escape
    // filesystem restrictions or export the scoped gateway credential.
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
    if let Some(path) = native_credentials {
        rows.push(json!({"id":"credentials","config":{"path":path}}));
    }
    if let Some((route, model)) = source {
        rows.push(json!({"id":"llm-pi-ai","config":{"providers":{(ROUTE):route}}}));
        rows.push(json!({"id":"acp","config":{"provider":ROUTE,"model":model}}));
    }
    serde_json::to_vec(&rows).expect("managed DSH overlay contains serializable fields")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_pins_native_policy_without_exposing_credentials_or_enabling_tools() {
        let workspace = Path::new("C:/a workspace/项目");
        let route = json!({"api":"openai-completions","apiKeyEnv":CREDENTIAL_REF,"baseURL":"http://127.0.0.1:9911/v1","models":[{"id":"probe"}]});
        let bytes = profile_patch(
            workspace,
            Some(Path::new("C:/Users/test/.dsh/.credentials.yaml")),
            Some((&route, "probe")),
        );
        let rows: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        let row = |id| rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row("sandbox-policy")["config"]["mode"], "read-only");
        assert_eq!(
            row("sandbox-policy")["config"]["workspaceRoot"],
            "C:/a workspace/项目"
        );
        assert_eq!(
            row("llm-pi-ai")["config"]["providers"][ROUTE]["apiKeyEnv"],
            CREDENTIAL_REF
        );
        assert_eq!(row("acp")["config"]["provider"], ROUTE);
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
    fn official_runtime_is_not_a_workflow_candidate() {
        let report = installation_report();
        assert_ne!(report.status, "ready");
        assert_eq!(report.capabilities["workflow_supported"], false);
        assert_eq!(report.capabilities["agent_run_supported"], false);
        assert_eq!(report.capabilities["execution_access"], "read_only");
    }
}
