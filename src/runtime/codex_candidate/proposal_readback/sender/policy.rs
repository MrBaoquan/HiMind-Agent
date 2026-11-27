//! Read and fingerprint the policy advertised by the process that owns the turn.
use super::{AttestedLaunch, CodexProcess};
use crate::runtime::codex_candidate::{
    DISABLED_TOOL_SETTINGS, OPTIONAL_DISABLED, REQUIRED_DISABLED,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub(super) const CONFIG_REJECTED: &str = "CODEX_PROPOSAL_EFFECTIVE_CONFIG_REJECTED";
pub(super) const SKILL_DENIAL_SETTINGS: &[&str] = &[
    "skills.include_instructions",
    "skills.bundled.enabled",
    "cloud.skills.enabled",
    "features.executor_capability_discovery_v2",
    "features.skill_search",
    "features.skip_host_skill_discovery",
];

pub(super) fn verify_skill_probe(
    probe: &crate::runtime::codex_candidate::ProbedConfig,
) -> Result<(), &'static str> {
    if probe.skills.as_ref().and_then(|v| v.include_instructions) != Some(false)
        || probe
            .skills
            .as_ref()
            .and_then(|v| v.bundled.as_ref())
            .and_then(|v| v.enabled)
            != Some(false)
        || probe
            .cloud
            .as_ref()
            .and_then(|v| v.skills.as_ref())
            .and_then(|v| v.enabled)
            != Some(false)
        || SKILL_DENIAL_SETTINGS.iter().any(|key| {
            probe
                .origins
                .get(*key)
                .is_none_or(|v| v.name.kind != "sessionFlags")
        })
        || [
            "executor_capability_discovery_v2",
            "skill_search",
            "skip_host_skill_discovery",
        ]
        .iter()
        .any(|key| probe.features.get(*key).and_then(Value::as_bool) != Some(false))
    {
        return Err(CONFIG_REJECTED);
    }
    Ok(())
}
pub(super) const PROVIDER_OVERRIDES: &[&str] = &[
    "request_max_retries=0",
    "stream_max_retries=0",
    "supports_websockets=false",
    "supports_standalone_web_search=false",
];

pub(super) struct CommandPolicy {
    catalog: PathBuf,
    catalog_sha256: String,
    qualification: Option<super::qualification::Verified>,
    #[cfg(windows)]
    native_source: Option<super::host::NativeProvenance>,
    #[cfg(windows)]
    _native_guards: Vec<std::fs::File>,
    // Held through the same ProposalThread lifetime. Native reads and host
    // rechecks cannot observe different bytes via a replace/restore race.
    #[cfg(windows)]
    _catalog_guards: Vec<std::fs::File>,
}

impl CommandPolicy {
    pub(super) fn capture(command: &Command, model: &str) -> Result<Self, &'static str> {
        let args = command.get_args().collect::<Vec<_>>();
        if args.iter().any(|arg| {
            arg.to_str().is_none_or(|arg| {
                (arg.starts_with("--config") && arg != "--config")
                    || (arg.starts_with("-c") && arg != "-c")
            })
        }) {
            return Err(CONFIG_REJECTED);
        }
        let mut overrides = BTreeMap::new();
        for pair in args
            .windows(2)
            .filter(|p| p[0] == "-c" || p[0] == "--config")
        {
            let (key, value) = pair[1]
                .to_str()
                .and_then(|v| v.split_once('='))
                .ok_or(CONFIG_REJECTED)?;
            // The native CLI splits override paths on dots without parsing
            // quoted segments. Only a root inline TOML value preserves a
            // literal provider ID while overlaying these fixed denials.
            if key.trim() == "model_providers" {
                if !fixed_provider_overrides(value.trim())
                    || overrides.insert("model_providers", value.trim()).is_some()
                {
                    return Err(CONFIG_REJECTED);
                }
                continue;
            }
            if key.trim().starts_with("model_providers.") {
                return Err(CONFIG_REJECTED);
            }
            if key
                .trim()
                .bytes()
                .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'_' | b'-'))
                || (matches!(key.trim(), "tools" | "agents")
                    || key.trim().starts_with("tools.")
                    || key.trim().starts_with("agents."))
                    && !DISABLED_TOOL_SETTINGS.contains(&key.trim())
            {
                return Err(CONFIG_REJECTED);
            }
            if !DISABLED_TOOL_SETTINGS.contains(&key.trim())
                && !SKILL_DENIAL_SETTINGS.contains(&key.trim())
                && key.trim() != "model_catalog_json"
            {
                continue;
            }
            if overrides.insert(key.trim(), value.trim()).is_some() {
                return Err(CONFIG_REJECTED);
            }
        }
        if DISABLED_TOOL_SETTINGS
            .iter()
            .chain(SKILL_DENIAL_SETTINGS)
            .any(|key| overrides.get(key) != Some(&"false"))
        {
            return Err(CONFIG_REJECTED);
        }
        let catalog: String =
            serde_json::from_str(overrides.get("model_catalog_json").ok_or(CONFIG_REJECTED)?)
                .map_err(|_| CONFIG_REJECTED)?;
        let catalog = PathBuf::from(catalog);
        if !catalog.is_absolute() {
            return Err(CONFIG_REJECTED);
        }
        #[cfg(windows)]
        let catalog_guards = pin_catalog(&catalog).ok_or(CONFIG_REJECTED)?;
        let catalog_sha256 = catalog_hash(&catalog, model).ok_or(CONFIG_REJECTED)?;
        Ok(Self {
            catalog,
            catalog_sha256,
            qualification: None,
            #[cfg(windows)]
            native_source: None,
            #[cfg(windows)]
            _native_guards: Vec::new(),
            #[cfg(windows)]
            _catalog_guards: catalog_guards,
        })
    }

    /// Only the native probe can create this source. Re-pin its exact files
    /// before accepting a command; arbitrary model JSON cannot self-attest.
    #[cfg(windows)]
    pub(super) fn capture_native(
        command: &Command,
        model: &str,
        source: &super::host::NativeCatalog<'_>,
        qualification: &super::qualification::Verified,
    ) -> Result<Self, &'static str> {
        let native_guards = source.pin_command(command, model)?;
        if command
            .get_envs()
            .find(|(key, _)| *key == "CODEX_EXEC_SERVER_URL")
            .and_then(|(_, value)| value)
            .and_then(|value| value.to_str())
            != Some("none")
        {
            return Err(CONFIG_REJECTED);
        }
        let mut policy = Self::capture(command, model)?;
        if policy.catalog_sha256 != source.catalog_sha256() {
            return Err(CONFIG_REJECTED);
        }
        let provenance = serde_json::to_value(source.provenance()).map_err(|_| CONFIG_REJECTED)?;
        if !qualification.matches_source(
            source.version(),
            provenance["executable_sha256"]
                .as_str()
                .ok_or(CONFIG_REJECTED)?,
        ) {
            return Err(CONFIG_REJECTED);
        }
        policy.native_source = Some(source.provenance());
        policy.qualification = Some(qualification.clone());
        policy._native_guards = native_guards;
        Ok(policy)
    }

    pub(super) fn qualification(&self) -> Option<&super::qualification::Verified> {
        self.qualification.as_ref()
    }

    #[cfg(test)]
    pub(super) fn with_test_qualification(
        mut self,
        qualification: super::qualification::Verified,
    ) -> Self {
        self.qualification = Some(qualification);
        self
    }
}

fn fixed_provider_overrides(raw: &str) -> bool {
    if raw.len() > 2048 {
        return false;
    }
    let Ok(value) = raw.parse::<toml_edit::Value>() else {
        return false;
    };
    let Some(providers) = value
        .as_inline_table()
        .filter(|table| table.len() == 1 && !table.is_dotted())
    else {
        return false;
    };
    let Some((provider, settings)) = providers.iter().next() else {
        return false;
    };
    if !crate::runtime::codex_candidate::safe_provider_id(provider) {
        return false;
    }
    let Some(settings) = settings
        .as_inline_table()
        .filter(|table| table.len() == PROVIDER_OVERRIDES.len() && !table.is_dotted())
    else {
        return false;
    };
    PROVIDER_OVERRIDES.iter().all(|entry| {
        let Some((key, expected)) = entry.split_once('=') else {
            return false;
        };
        match expected {
            "0" => settings.get(key).and_then(toml_edit::Value::as_integer) == Some(0),
            "false" => settings.get(key).and_then(toml_edit::Value::as_bool) == Some(false),
            _ => false,
        }
    })
}

#[cfg(windows)]
pub(super) fn pin_catalog(path: &Path) -> Option<Vec<std::fs::File>> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    };
    // Restrict this host policy resource to literal local-disk paths. Reject
    // network/device roots and parent traversal before opening any handle.
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) || path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    let mut guards = Vec::new();
    let parent = path.parent()?;
    for directory in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(directory)
            .ok()?;
        let metadata = handle.metadata().ok()?;
        if !metadata.is_dir() || crate::runtime::codex_candidate::is_link(&metadata) {
            return None;
        }
        guards.push(handle);
    }
    let handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let metadata = handle.metadata().ok()?;
    if !metadata.is_file() || crate::runtime::codex_candidate::is_link(&metadata) {
        return None;
    }
    guards.push(handle);
    Some(guards)
}

fn catalog_hash(path: &Path, model: &str) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > 2 * 1024 * 1024 {
        return None;
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    super::catalog::validate(&bytes, model).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn read(
    process: &CodexProcess,
    launch: &AttestedLaunch<'_>,
    command: &CommandPolicy,
    timeout: Duration,
) -> Result<String, &'static str> {
    let response = process
        .rpc
        .call_with_timeout(
            "config/read",
            json!({"cwd":launch.workspace,"includeLayers":false}),
            timeout,
        )
        .map_err(|_| CONFIG_REJECTED)?;
    let origins = response["origins"].as_object().ok_or(CONFIG_REJECTED)?;
    if let Some(qualification) = command.qualification() {
        qualification.verify_origins(&response["origins"])?;
    }
    if origins.is_empty()
        || origins
            .values()
            .any(|origin| origin["name"]["type"] == "project")
        || DISABLED_TOOL_SETTINGS
            .iter()
            .chain(SKILL_DENIAL_SETTINGS)
            .any(|key| {
                origins
                    .get(*key)
                    .and_then(|v| v.pointer("/name/type"))
                    .and_then(Value::as_str)
                    != Some("sessionFlags")
            })
    {
        return Err(CONFIG_REJECTED);
    }
    fingerprint(&response["config"], launch, command).ok_or(CONFIG_REJECTED)
}

pub(super) fn fingerprint(
    config: &Value,
    launch: &AttestedLaunch<'_>,
    command: &CommandPolicy,
) -> Option<String> {
    let features = config["features"].as_object()?;
    let servers = config["mcp_servers"].as_object()?;
    let providers = config["model_providers"].as_object()?;
    let provider = providers.get(launch.native_provider)?;
    let workspace_write = &config["sandbox_workspace_write"];
    let shell = &config["shell_environment_policy"];
    if config["model"].as_str() != Some(launch.model)
        || config["model_provider"].as_str() != Some(launch.native_provider)
        || config["approval_policy"] != "never"
        || config["sandbox_mode"] != "read-only"
        || config["web_search"] != "disabled"
        || config["project_doc_max_bytes"].as_u64() != Some(0)
        || config["notify"].as_array().is_none_or(|v| !v.is_empty())
        || config["agents"]["enabled"].as_bool() != Some(false)
        || config["allow_login_shell"].as_bool() != Some(false)
        || config["projects"].get(launch.workspace)?["trust_level"] != "untrusted"
        || workspace_write["network_access"].as_bool() != Some(false)
        || workspace_write["exclude_tmpdir_env_var"].as_bool() != Some(true)
        || workspace_write["exclude_slash_tmp"].as_bool() != Some(true)
        || workspace_write["writable_roots"]
            .as_array()
            .is_none_or(|v| !v.is_empty())
        || servers
            .values()
            .any(|server| server["enabled"].as_bool() != Some(false))
        || REQUIRED_DISABLED
            .iter()
            .any(|key| features.get(*key).and_then(Value::as_bool) != Some(false))
        || OPTIONAL_DISABLED
            .iter()
            .filter(|key| **key != "code_mode_host")
            .any(|key| {
                features
                    .get(*key)
                    .is_some_and(|value| value.as_bool() != Some(false))
            })
        || features.get("code_mode_host").and_then(Value::as_bool) != Some(true)
        || features
            .get("skip_host_skill_discovery")
            .and_then(Value::as_bool)
            != Some(false)
        || SKILL_DENIAL_SETTINGS.iter().any(|key| {
            config
                .pointer(&format!("/{}", key.replace('.', "/")))
                .and_then(Value::as_bool)
                != Some(false)
        })
        || features.get("shell_tool").and_then(Value::as_bool) != Some(false)
        || features.get("unified_exec").and_then(Value::as_bool) != Some(true)
        || provider["wire_api"] != "responses"
        || provider["request_max_retries"].as_u64() != Some(0)
        || provider["stream_max_retries"].as_u64() != Some(0)
        || provider["supports_websockets"].as_bool() != Some(false)
        || provider["supports_standalone_web_search"].as_bool() != Some(false)
        || shell["inherit"] != "core"
        || shell["ignore_default_excludes"].as_bool() != Some(false)
        || shell["experimental_use_profile"].as_bool() != Some(false)
        || ["set", "exclude", "include_only", "filters"]
            .iter()
            .any(|key| shell.get(*key).is_some_and(|value| !value.is_null()))
        || config["model_catalog_json"].as_str().map(Path::new) != Some(command.catalog.as_path())
        || catalog_hash(&command.catalog, launch.model).as_deref() != Some(&command.catalog_sha256)
    {
        return None;
    }
    #[cfg(windows)]
    if config["windows"]["sandbox"] != "unelevated" {
        return None;
    }
    let endpoint = url::Url::parse(provider["base_url"].as_str()?).ok()?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || (endpoint.scheme() == "http"
            && !endpoint.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }))
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return None;
    }
    // The config reply can contain credentials. Hash the explicit policy and
    // public routing metadata only; do not log or persist the full reply.
    let features: BTreeMap<_, _> = features.iter().collect();
    let mut disabled_servers = servers.keys().collect::<Vec<_>>();
    disabled_servers.sort_unstable();
    #[allow(unused_mut)]
    let mut identity = json!({
        "contract":"codex_proposal_readonly_policy.v3",
        "wire_profile":"codex_proposal_empty_environments.v1",
        "workspace":launch.workspace,
        "model":launch.model,
        "provider":launch.native_provider,
        "endpoint":endpoint.as_str(),
        "features":features,
        "disabled_servers":disabled_servers,
        "catalog_path":command.catalog,
        "catalog_sha256":command.catalog_sha256,
        "shell":shell,
        "skills":config["skills"],
        "cloud_skills":config["cloud"]["skills"],
    });
    if let Some(qualification) = command.qualification() {
        identity["config_qualification"] = serde_json::to_value(qualification.identity()).ok()?;
    }
    #[cfg(windows)]
    if let Some(source) = &command.native_source {
        identity["native_source"] = serde_json::to_value(source).ok()?;
    }
    let bytes = serde_json::to_vec(&identity).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}
