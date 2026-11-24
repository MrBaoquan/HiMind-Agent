//! Restricted Codex execution for a scheduler-authorized, host-owned candidate.
//!
//! Admission and authorization belong to Mission. This module accepts no grant
//! supplied by an LLM and never creates a candidate or writes back to its source.
//! `read-only` is an OS write policy, not a read-path allowlist. Network denial
//! applies to sandboxed commands; the native model service still needs network.

use crate::runtime::{codex, codex_transport, owned_tree::OwnedTree, process};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONFIG_FRAME: u64 = 1024 * 1024;
const REQUIRED_DISABLED: &[&str] = &[
    "apps",
    "plugins",
    "hooks",
    "multi_agent",
    "multi_agent_v2",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "computer_use",
    "in_app_browser",
    "in_app_chat",
    "image_generation",
    "goals",
    "memories",
    "skill_search",
    "skill_mcp_dependency_install",
    "workspace_dependencies",
];
const OPTIONAL_DISABLED: &[&str] = &[
    "remote_plugin",
    "plugin_sharing",
    "agent_message_board",
    "agent_message_board_mcp",
    "in_app_local_automation",
    "in_app_dictation",
    "in_app_voice",
    "code_mode",
    "code_mode_host",
    "code_mode_only",
    "code_mode_prewarm",
    "mcp_connection_sharing",
    "remote_control",
    "request_permissions_tool",
    "standalone_web_search",
    "web_search_cached",
    "web_search_request",
    "skill_env_var_dependency_prompt",
    "external_agent_memory_import",
    "guardian_native_multi_agent_history",
    "wake_on_agent_messages",
    "send_async_message",
    "send_message_to_user_async",
    "runtime_agent_instances",
    "subagent_thread_environments",
    "network_proxy",
];

/// Only call after the host has verified the persisted scheduler binding. The
/// model, timeout and roots must come from that binding, not workflow arguments.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute(
    candidate_root: &str,
    source_root: &str,
    prompt: &str,
    model: &str,
    timeout_seconds: u64,
    read_only: bool,
    is_canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    run_identity: &str,
    output_schema: Option<&Value>,
) -> Result<codex_transport::CodexOutcome, Box<dyn Error>> {
    if timeout_seconds == 0
        || model.trim().is_empty()
        || model != model.trim()
        || model.len() > 256
        || model.chars().any(char::is_control)
        || run_identity.trim().is_empty()
    {
        return Err("CODEX_CANDIDATE_INVALID_BINDING".into());
    }
    let candidate = validate_roots(Path::new(candidate_root), Path::new(source_root))?;
    let started = Instant::now();
    let deadline = Duration::from_secs(timeout_seconds);
    // The shared transport accepts a legacy host timeout environment override.
    // This independent supervisor deadline can only shorten that value.
    let cancel = || -> Result<bool, Box<dyn Error>> {
        if is_canceled()? {
            return Ok(true);
        }
        if started.elapsed() >= deadline {
            return Err("CODEX_CANDIDATE_DEADLINE_EXCEEDED".into());
        }
        Ok(false)
    };
    let (executable, version) = codex::resolve_codex_executable_with_cancel(&cancel)?;
    let help = process::verify_command_with_cancel(
        &executable,
        &["exec", "--help"],
        PROBE_TIMEOUT,
        &cancel,
    )?;
    let inventory = process::verify_command_with_cancel(
        &executable,
        &["features", "list"],
        PROBE_TIMEOUT,
        &cancel,
    )?;
    let disabled = validate_capabilities(&help, &inventory)?;
    let mut overrides = policy_overrides(&candidate, model, read_only, &disabled)?;
    // Keep the native client's provider/auth ownership. Pin only its projected
    // provider ID; no provider definition or credential is copied. Empty TOML
    // tables merge with lower layers, so enumerate IDs without starting a
    // thread or MCP inventory, then explicitly disable inherited servers.
    let initial = probe_config(&executable, &candidate, &overrides, &cancel)?;
    let provider = pin_native_provider(&initial, &mut overrides)?;
    disable_mcp_servers(&initial, &mut overrides)?;
    let effective = probe_config(&executable, &candidate, &overrides, &cancel)?;
    verify_effective_policy(&effective, &disabled, read_only, model, &provider)?;
    if cancel()? {
        return Err("CODEX_CANDIDATE_CANCELED".into());
    }

    let result_path = process::safe_temp_path(
        &format!("candidate-codex-{:016x}", rand::random::<u64>()),
        "result.txt",
    )?;
    let schema_path = result_path.with_extension("schema.json");
    let _files = TempFiles([result_path.clone(), schema_path.clone()]);
    if let Some(schema) = output_schema {
        crate::store::atomic_file::atomic_write(&schema_path, &serde_json::to_vec(schema)?)?;
    }
    let mut command = execution_command(&executable, &candidate, &overrides, &result_path);
    if output_schema.is_some() {
        command.arg("--output-schema").arg(&schema_path);
    }
    command
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    codex_transport::execute(
        &mut command,
        prompt,
        &result_path,
        timeout_seconds,
        &cancel,
        Duration::from_secs(15),
        run_identity,
        "",
    )
    .map(|mut outcome| {
        outcome.version = version.trim().to_owned();
        outcome
    })
    .map_err(|error| {
        // Preserve usage and receipts while accurately identifying this
        // fixed-model candidate entry, including cancellation/failure paths.
        if let Ok(mut failure) =
            error.downcast::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>()
        {
            let provenance = failure.provenance.get_or_insert_with(|| json!({}));
            provenance["model_source"] = json!("scheduler_authorization_binding");
            provenance["model_provider"] = json!(provider);
            provenance["provider_source"] = json!("native_config_projection");
            provenance["execution_profile"] = json!("codex_candidate.v1");
            failure as Box<dyn Error>
        } else {
            "CODEX_CANDIDATE_EXECUTION_FAILED".into()
        }
    })
}

struct TempFiles([PathBuf; 2]);
impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            process::remove_file_if_present(path);
        }
    }
}

fn validate_roots(candidate: &Path, source: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if !candidate.is_absolute() || !source.is_absolute() {
        return Err("CODEX_CANDIDATE_ROOT_NOT_ABSOLUTE".into());
    }
    let candidate =
        std::fs::canonicalize(candidate).map_err(|_| "CODEX_CANDIDATE_ROOT_UNAVAILABLE")?;
    let source = std::fs::canonicalize(source).map_err(|_| "CODEX_CANDIDATE_SOURCE_UNAVAILABLE")?;
    if !candidate.is_dir()
        || !source.is_dir()
        || candidate.parent().is_none()
        || source.parent().is_none()
        || paths_overlap(&candidate, &source)
    {
        return Err("CODEX_CANDIDATE_ROOTS_NOT_INDEPENDENT".into());
    }
    // A linked worktree shares its original Git metadata. A candidate must have
    // an independent repository and may not resolve objects through alternates.
    let git = candidate.join(".git");
    let metadata =
        std::fs::symlink_metadata(&git).map_err(|_| "CODEX_CANDIDATE_GIT_UNAVAILABLE")?;
    if !metadata.is_dir()
        || is_link(&metadata)
        || !git.join("HEAD").is_file()
        || !git.join("objects").is_dir()
    {
        return Err("CODEX_CANDIDATE_GIT_NOT_INDEPENDENT".into());
    }
    for path in [
        "commondir",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        if git.join(path).exists() {
            return Err("CODEX_CANDIDATE_GIT_NOT_INDEPENDENT".into());
        }
    }
    for (index, entry) in walkdir::WalkDir::new(&git)
        .follow_links(false)
        .into_iter()
        .enumerate()
    {
        if index > 100_000 {
            return Err("CODEX_CANDIDATE_GIT_METADATA_LIMIT".into());
        }
        let entry = entry.map_err(|_| "CODEX_CANDIDATE_GIT_UNAVAILABLE")?;
        let metadata = std::fs::symlink_metadata(entry.path())
            .map_err(|_| "CODEX_CANDIDATE_GIT_UNAVAILABLE")?;
        if is_link(&metadata) {
            return Err("CODEX_CANDIDATE_GIT_NOT_INDEPENDENT".into());
        }
    }
    Ok(candidate)
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    let (left, right) = (
        PathBuf::from(left.to_string_lossy().to_lowercase()),
        PathBuf::from(right.to_string_lossy().to_lowercase()),
    );
    left.starts_with(&right) || right.starts_with(&left)
}

fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn validate_capabilities(help: &str, inventory: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    for flag in [
        "--ignore-rules",
        "--ephemeral",
        "--strict-config",
        "--json",
        "--output-schema",
        "--skip-git-repo-check",
        "--sandbox",
        "--model",
    ] {
        if !help.split_whitespace().any(|word| word == flag) {
            return Err("CODEX_CANDIDATE_REQUIRED_CLI_CAPABILITY_MISSING".into());
        }
    }
    let features: BTreeSet<&str> = inventory
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    for feature in REQUIRED_DISABLED.iter().copied().chain([
        "skip_host_skill_discovery",
        "shell_tool",
        "unified_exec",
    ]) {
        if !features.contains(feature) {
            return Err("CODEX_CANDIDATE_REQUIRED_FEATURE_MISSING".into());
        }
    }
    Ok(REQUIRED_DISABLED
        .iter()
        .copied()
        .chain(
            OPTIONAL_DISABLED
                .iter()
                .copied()
                .filter(|feature| features.contains(feature)),
        )
        .map(str::to_owned)
        .collect())
}

fn policy_overrides(
    candidate: &Path,
    model: &str,
    read_only: bool,
    disabled: &BTreeSet<String>,
) -> Result<Vec<String>, Box<dyn Error>> {
    let candidate = candidate.to_str().ok_or("CODEX_CANDIDATE_ROOT_NOT_UTF8")?;
    if candidate.len() > 1024 {
        return Err("CODEX_CANDIDATE_ROOT_TOO_LONG".into());
    }
    let quote = |value: &str| serde_json::to_string(value).expect("string serialization");
    let mut overrides = vec![
        format!("model={}", quote(model)),
        "approval_policy=\"never\"".into(),
        format!(
            "sandbox_mode=\"{}\"",
            if read_only {
                "read-only"
            } else {
                "workspace-write"
            }
        ),
        "sandbox_workspace_write.network_access=false".into(),
        "sandbox_workspace_write.writable_roots=[]".into(),
        "sandbox_workspace_write.exclude_tmpdir_env_var=true".into(),
        "sandbox_workspace_write.exclude_slash_tmp=true".into(),
        "apps._default.enabled=false".into(),
        "plugins._default.enabled=false".into(),
        "web_search=\"disabled\"".into(),
        "notify=[]".into(),
        "features.skip_host_skill_discovery=true".into(),
        "features.shell_tool=true".into(),
        "features.unified_exec=true".into(),
        "project_doc_max_bytes=0".into(),
        "allow_login_shell=false".into(),
        "shell_environment_policy.inherit=\"core\"".into(),
        "shell_environment_policy.ignore_default_excludes=false".into(),
        // One inline table avoids splitting paths containing periods into keys.
        format!(
            "projects={{{}={{trust_level=\"untrusted\"}}}}",
            quote(candidate)
        ),
    ];
    #[cfg(windows)]
    overrides.push("windows.sandbox=\"unelevated\"".into());
    overrides.extend(
        disabled
            .iter()
            .map(|feature| format!("features.{feature}=false")),
    );
    Ok(overrides)
}

fn policy_command(executable: &OsStr, candidate: &Path, overrides: &[String]) -> Command {
    let mut command = Command::new(executable);
    for value in overrides {
        command.arg("-c").arg(value);
    }
    command.current_dir(candidate);
    #[cfg(windows)]
    command
        .env_remove("CODEX_WINDOWS_REGISTERED_CORE")
        .env_remove("CODEX_WINDOWS_SANDBOX_PACKAGE_FAMILY");
    process::remove_himind_secret_environment(&mut command);
    process::configure_hidden_process(&mut command);
    command
}

fn execution_command(
    executable: &OsStr,
    candidate: &Path,
    overrides: &[String],
    result_path: &Path,
) -> Command {
    let mut command = policy_command(executable, candidate, overrides);
    // These are the same native config layers as the policy probe. Ignoring
    // user config here would discard the pinned custom provider's definition
    // and silently change the actual route. Rules/skills remain disabled.
    // The provider definition remains user-managed; the ID is not a frozen
    // endpoint/auth snapshot, nor is config/read + exec an atomic operation.
    command
        .args([
            "exec",
            "--ignore-rules",
            "--ephemeral",
            "--strict-config",
            "--json",
            "--color",
            "never",
            "--skip-git-repo-check",
            "-o",
        ])
        .arg(result_path);
    command
}

fn pin_native_provider(
    config: &EffectiveConfig,
    overrides: &mut Vec<String>,
) -> Result<String, Box<dyn Error>> {
    let provider = config
        .model_provider
        .as_deref()
        .filter(|id| safe_provider_id(id))
        .ok_or("CODEX_CANDIDATE_NATIVE_PROVIDER_UNAVAILABLE")?;
    overrides.push(format!(
        "model_provider={}",
        serde_json::to_string(provider)?
    ));
    Ok(provider.to_owned())
}

fn safe_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn safe_mcp_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn disable_mcp_servers(
    config: &EffectiveConfig,
    overrides: &mut Vec<String>,
) -> Result<(), Box<dyn Error>> {
    for (id, server) in &config.mcp_servers {
        if !safe_mcp_id(id) {
            return Err("CODEX_CANDIDATE_UNSAFE_MCP_ID".into());
        }
        overrides.push(format!("mcp_servers.{id}.enabled=false"));
        // Also pin an inert transport of the same kind. No user command, URL,
        // environment or credential is copied into command-line overrides.
        match (server.command.is_some(), server.url.is_some()) {
            (true, false) => {
                overrides.push(format!("mcp_servers.{id}.command=\"himind-disabled-mcp\""))
            }
            (false, true) => overrides.push(format!(
                "mcp_servers.{id}.url=\"http://127.0.0.1:0/himind-disabled-mcp\""
            )),
            _ => return Err("CODEX_CANDIDATE_MCP_TRANSPORT_UNKNOWN".into()),
        }
    }
    Ok(())
}

// Deserialize only the policy projection. Server commands, env, headers,
// provider definitions, tokens, and arbitrary diagnostics are skipped by serde.
#[derive(Default, Deserialize)]
struct EffectiveConfig {
    #[serde(default)]
    mcp_servers: BTreeMap<String, ServerPolicy>,
    #[serde(default)]
    features: BTreeMap<String, Value>,
    model: Option<String>,
    model_provider: Option<String>,
    approval_policy: Option<String>,
    sandbox_mode: Option<String>,
    sandbox_workspace_write: Option<WorkspaceWritePolicy>,
    web_search: Option<String>,
    notify: Option<Vec<String>>,
    apps: Option<DefaultPolicies>,
    plugins: Option<DefaultPolicies>,
    windows: Option<WindowsPolicy>,
}
#[derive(Deserialize)]
struct ServerPolicy {
    enabled: Option<bool>,
    command: Option<serde::de::IgnoredAny>,
    url: Option<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct WorkspaceWritePolicy {
    network_access: bool,
    writable_roots: Vec<String>,
    exclude_tmpdir_env_var: bool,
    exclude_slash_tmp: bool,
}
#[derive(Deserialize)]
struct DefaultPolicies {
    #[serde(rename = "_default")]
    default: Option<ServerPolicy>,
}
#[derive(Deserialize)]
struct WindowsPolicy {
    sandbox: Option<String>,
}
#[derive(Default)]
struct ProbeState {
    initialized: bool,
    config: Option<EffectiveConfig>,
    failed: bool,
    frames: usize,
}
#[derive(Deserialize)]
struct ProbeFrame {
    id: Option<u64>,
    result: Option<ProbeResult>,
    error: Option<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct ProbeResult {
    config: Option<EffectiveConfig>,
}

fn probe_config(
    executable: &OsStr,
    candidate: &Path,
    overrides: &[String],
    cancel: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<EffectiveConfig, Box<dyn Error>> {
    if cancel()? {
        return Err("CODEX_CANDIDATE_CANCELED".into());
    }
    let mut command = policy_command(executable, candidate, overrides);
    // Audit the native config layers also used by exec. No thread is opened.
    command
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, tree) =
        OwnedTree::spawn(&mut command).map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_LAUNCH_FAILED")?;
    let state = Arc::new(Mutex::new(ProbeState::default()));
    let observed = state.clone();
    let stdout = child.stdout.take().map(|pipe| {
        process::capture_runtime_output_typed(pipe, true, move |reader| {
            let mut bytes = Vec::new();
            reader
                .take(MAX_CONFIG_FRAME + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| process::CaptureIssue::new(process::CaptureFailureKind::SpoolRead))?;
            if bytes.len() as u64 > MAX_CONFIG_FRAME {
                return Err(process::CaptureIssue::new(
                    process::CaptureFailureKind::RecordLimit,
                ));
            }
            let frame: ProbeFrame =
                serde_json::from_slice(&bytes).map_err(process::CaptureIssue::json)?;
            let mut state = observed.lock().map_err(|_| {
                process::CaptureIssue::new(process::CaptureFailureKind::ObserverLock)
            })?;
            state.frames += 1;
            if state.frames > 64 {
                return Err(process::CaptureIssue::new(
                    process::CaptureFailureKind::RecordLimit,
                ));
            }
            if frame.id == Some(1) {
                state.initialized = frame.result.is_some() && frame.error.is_none();
                state.failed |= !state.initialized;
            } else if frame.id == Some(2) {
                state.config = frame.result.and_then(|result| result.config);
                state.failed |= state.config.is_none() || frame.error.is_some();
            }
            Ok(())
        })
    });
    let stderr = child
        .stderr
        .take()
        .map(|pipe| process::capture_runtime_output(pipe, false, |_| true));
    let result = (|| -> Result<EffectiveConfig, Box<dyn Error>> {
        let mut input = child
            .stdin
            .take()
            .ok_or("CODEX_CANDIDATE_CONFIG_PROBE_PIPE_FAILED")?;
        let send =
            |input: &mut std::process::ChildStdin, value: Value| -> Result<(), Box<dyn Error>> {
                let mut bytes = serde_json::to_vec(&value)?;
                bytes.push(b'\n');
                input
                    .write_all(&bytes)
                    .map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_WRITE_FAILED")?;
                input
                    .flush()
                    .map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_WRITE_FAILED")?;
                Ok(())
            };
        send(
            &mut input,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"himind-candidate-policy","version":"1"},"capabilities":{"experimentalApi":true}}}),
        )?;
        let started = Instant::now();
        let mut requested = false;
        loop {
            if cancel()? {
                return Err("CODEX_CANDIDATE_CANCELED".into());
            }
            if started.elapsed() >= PROBE_TIMEOUT {
                return Err("CODEX_CANDIDATE_CONFIG_PROBE_TIMEOUT".into());
            }
            let mut state = state
                .lock()
                .map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_LOCK_FAILED")?;
            if state.failed {
                return Err("CODEX_CANDIDATE_CONFIG_PROBE_REJECTED".into());
            }
            if let Some(config) = state.config.take() {
                return Ok(config);
            }
            let initialized = state.initialized;
            drop(state);
            if initialized && !requested {
                send(
                    &mut input,
                    json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
                )?;
                send(
                    &mut input,
                    json!({"jsonrpc":"2.0","id":2,"method":"config/read","params":{"cwd":candidate,"includeLayers":false}}),
                )?;
                requested = true;
            }
            if child.try_wait()?.is_some()
                || stdout.as_ref().is_none_or(|capture| capture.finished())
            {
                return Err("CODEX_CANDIDATE_CONFIG_PROBE_DISCONNECTED".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })();
    let stopped = if child.try_wait().ok().flatten().is_none() {
        tree.terminate(&mut child)
    } else {
        Ok(())
    };
    drop(tree);
    let drain = Instant::now();
    while (stdout.as_ref().is_some_and(|capture| !capture.finished())
        || stderr.as_ref().is_some_and(|capture| !capture.finished()))
        && drain.elapsed() < Duration::from_millis(500)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    // All output is discarded. Capture errors disclose only fixed metadata.
    let clean = stdout
        .map(|capture| capture.finish().is_ok())
        .unwrap_or(false)
        & stderr
            .map(|capture| capture.finish().is_ok())
            .unwrap_or(false);
    stopped.map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_STOP_FAILED")?;
    if result.is_ok() && !clean {
        return Err("CODEX_CANDIDATE_CONFIG_PROBE_OUTPUT_INVALID".into());
    }
    result
}

fn verify_effective_policy(
    config: &EffectiveConfig,
    disabled: &BTreeSet<String>,
    read_only: bool,
    model: &str,
    provider: &str,
) -> Result<(), Box<dyn Error>> {
    let fail = || -> Box<dyn Error> { "CODEX_CANDIDATE_POLICY_NOT_ENFORCEABLE".into() };
    if config.model.as_deref() != Some(model)
        || !safe_provider_id(provider)
        || config.model_provider.as_deref() != Some(provider)
        || config.approval_policy.as_deref() != Some("never")
        || config.sandbox_mode.as_deref()
            != Some(if read_only {
                "read-only"
            } else {
                "workspace-write"
            })
        || config.web_search.as_deref() != Some("disabled")
        || config.notify.as_ref().is_none_or(|items| !items.is_empty())
        || config
            .mcp_servers
            .iter()
            .any(|(id, server)| !safe_mcp_id(id) || server.enabled != Some(false))
        || disabled
            .iter()
            .any(|feature| config.features.get(feature).and_then(Value::as_bool) != Some(false))
        || ["skip_host_skill_discovery", "shell_tool", "unified_exec"]
            .iter()
            .any(|feature| config.features.get(*feature).and_then(Value::as_bool) != Some(true))
        || config
            .apps
            .as_ref()
            .and_then(|item| item.default.as_ref())
            .and_then(|item| item.enabled)
            != Some(false)
        || config
            .plugins
            .as_ref()
            .and_then(|item| item.default.as_ref())
            .and_then(|item| item.enabled)
            != Some(false)
    {
        return Err(fail());
    }
    let write = config.sandbox_workspace_write.as_ref().ok_or_else(fail)?;
    if write.network_access
        || !write.writable_roots.is_empty()
        || !write.exclude_tmpdir_env_var
        || !write.exclude_slash_tmp
    {
        return Err(fail());
    }
    #[cfg(windows)]
    if config
        .windows
        .as_ref()
        .and_then(|item| item.sandbox.as_deref())
        != Some("unelevated")
    {
        return Err(fail());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capabilities() -> (String, String) {
        ("--ignore-rules --ephemeral --strict-config --json --output-schema --skip-git-repo-check --sandbox --model".into(),
            REQUIRED_DISABLED.iter().copied().chain(["skip_host_skill_discovery", "shell_tool", "unified_exec"]).map(|item| format!("{item} stable true\n")).collect())
    }

    #[test]
    fn missing_native_capabilities_and_unsafe_mcp_ids_fail_closed() {
        let (help, inventory) = capabilities();
        assert!(validate_capabilities(&help, &inventory).is_ok());
        assert!(validate_capabilities(&help.replace("--ignore-rules", ""), &inventory).is_err());
        assert!(
            validate_capabilities(&help, &inventory.replace("multi_agent_v2 stable true", ""))
                .is_err()
        );
        for id in [
            "",
            "nested.id",
            "quote\"",
            "space id",
            "a[b]",
            "中文",
            "a\nb",
        ] {
            assert!(!safe_mcp_id(id));
        }
        assert!(safe_mcp_id("himind-agent_2"));
    }

    #[test]
    fn native_provider_is_pinned_without_copying_its_definition_or_credentials() {
        let native: EffectiveConfig = serde_json::from_value(json!({
            "model_provider":"himind",
            "model_providers":{"himind":{"base_url":"https://private.invalid","experimental_bearer_token":"private-value"}}
        })).unwrap();
        let mut policy = Vec::new();
        assert_eq!(pin_native_provider(&native, &mut policy).unwrap(), "himind");
        assert_eq!(policy, ["model_provider=\"himind\""]);
        for invalid in [
            None,
            Some(""),
            Some("openai\n"),
            Some("a\"b"),
            Some(" space"),
        ] {
            let config: EffectiveConfig =
                serde_json::from_value(json!({"model_provider":invalid})).unwrap();
            assert!(pin_native_provider(&config, &mut Vec::new()).is_err());
        }
        assert!(safe_provider_id("native.route-1"));
    }

    #[test]
    fn disabled_mcp_transports_are_valid_without_copying_user_values() {
        let config: EffectiveConfig = serde_json::from_value(json!({"mcp_servers":{
            "stdio":{"command":"private-command","env":{"TOKEN":"private-value"}},
            "http":{"url":"https://private.example/path","headers":{"TOKEN":"private-value"}}
        }}))
        .unwrap();
        let mut overrides = Vec::new();
        disable_mcp_servers(&config, &mut overrides).unwrap();
        assert!(overrides.contains(&"mcp_servers.stdio.command=\"himind-disabled-mcp\"".to_owned()));
        assert!(overrides.contains(
            &"mcp_servers.http.url=\"http://127.0.0.1:0/himind-disabled-mcp\"".to_owned()
        ));
        assert!(!overrides.iter().any(|item| item.contains("private")));
        let invalid: EffectiveConfig =
            serde_json::from_value(json!({"mcp_servers":{"none":{"enabled":false}}})).unwrap();
        assert!(disable_mcp_servers(&invalid, &mut Vec::new()).is_err());
    }

    #[test]
    fn candidate_policy_preserves_editing_and_has_no_extra_write_roots() {
        let (_, inventory) = capabilities();
        let disabled = validate_capabilities(&capabilities().0, &inventory).unwrap();
        let mut policy = policy_overrides(
            Path::new("C:/candidates/with.period/repo"),
            "gpt-6",
            false,
            &disabled,
        )
        .unwrap();
        assert!(!policy
            .iter()
            .any(|item| item.starts_with("model_provider=")));
        let native: EffectiveConfig =
            serde_json::from_value(json!({"model_provider":"himind"})).unwrap();
        pin_native_provider(&native, &mut policy).unwrap();
        let table = policy
            .iter()
            .find(|value| value.starts_with("projects="))
            .unwrap();
        let parsed = table.parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(
            parsed["projects"]["C:/candidates/with.period/repo"]["trust_level"].as_str(),
            Some("untrusted")
        );
        for required in [
            "features.shell_tool=true",
            "features.unified_exec=true",
            "sandbox_workspace_write.network_access=false",
            "sandbox_workspace_write.writable_roots=[]",
            "approval_policy=\"never\"",
            "notify=[]",
        ] {
            assert!(policy.iter().any(|item| item == required));
        }
        let command = execution_command(
            OsStr::new("codex.exe"),
            Path::new("candidate"),
            &policy,
            Path::new("result.txt"),
        );
        assert!(command
            .get_args()
            .any(|argument| argument == "model_provider=\"himind\""));
        assert!(!command
            .get_args()
            .any(|argument| argument == "--ignore-user-config"));
        for flag in ["--ignore-rules", "--ephemeral", "--strict-config", "--json"] {
            assert!(command.get_args().any(|argument| argument == flag));
        }
        assert!(!command.get_args().any(|argument| argument == "--add-dir"
            || argument == "--dangerously-bypass-approvals-and-sandbox"));
        assert!(!command.get_envs().any(|(key, _)| key == "CODEX_HOME"));
    }

    #[test]
    fn effective_policy_rejects_inherited_mcp_and_relaxed_writes() {
        let disabled: BTreeSet<String> = REQUIRED_DISABLED
            .iter()
            .map(|item| (*item).to_owned())
            .collect();
        let mut features: serde_json::Map<String, Value> = disabled
            .iter()
            .map(|item| (item.clone(), json!(false)))
            .collect();
        for feature in ["skip_host_skill_discovery", "shell_tool", "unified_exec"] {
            features.insert(feature.into(), json!(true));
        }
        let baseline = json!({"features":features,"model":"fixed-model","model_provider":"himind","approval_policy":"never","sandbox_mode":"workspace-write","web_search":"disabled","notify":[],
            "sandbox_workspace_write":{"network_access":false,"writable_roots":[],"exclude_tmpdir_env_var":true,"exclude_slash_tmp":true},
            "apps":{"_default":{"enabled":false}},"plugins":{"_default":{"enabled":false}},"windows":{"sandbox":"unelevated"},
            "mcp_servers":{"safe":{"enabled":false,"env":{"SHOULD_BE_SKIPPED":"secret"}}}});
        let verify = |value: Value| {
            verify_effective_policy(
                &serde_json::from_value::<EffectiveConfig>(value).unwrap(),
                &disabled,
                false,
                "fixed-model",
                "himind",
            )
        };
        assert!(verify(baseline.clone()).is_ok());
        for (pointer, value) in [
            ("/mcp_servers/safe/enabled", json!(true)),
            ("/features/apps", json!(true)),
            ("/sandbox_workspace_write/network_access", json!(true)),
            (
                "/sandbox_workspace_write/writable_roots",
                json!(["C:/source"]),
            ),
            ("/approval_policy", json!("on-request")),
            ("/model", json!("different-model")),
            ("/model_provider", json!("another-provider")),
            ("/model_provider", json!("openai")),
            ("/model_provider", Value::Null),
        ] {
            let mut relaxed = baseline.clone();
            *relaxed.pointer_mut(pointer).unwrap() = value;
            assert!(verify(relaxed).is_err(), "{pointer}");
        }
    }

    #[test]
    fn candidate_roots_reject_overlap_and_linked_git_metadata() {
        let root =
            std::env::temp_dir().join(format!("candidate-roots-{:016x}", rand::random::<u64>()));
        let source = root.join("source");
        let candidate = root.join("candidate");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(candidate.join(".git/objects/info")).unwrap();
        std::fs::write(candidate.join(".git/HEAD"), "ref: refs/heads/candidate\n").unwrap();
        assert!(validate_roots(&candidate, &source).is_ok());
        assert!(validate_roots(&source, &source).is_err());
        assert!(validate_roots(&candidate, &root).is_err());
        std::fs::write(candidate.join(".git/objects/info/alternates"), "external").unwrap();
        assert!(validate_roots(&candidate, &source).is_err());
        std::fs::remove_file(candidate.join(".git/objects/info/alternates")).unwrap();
        std::fs::write(candidate.join(".git/commondir"), "external").unwrap();
        assert!(validate_roots(&candidate, &source).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// This uses the installed native app-server, with no model request. Run
    /// explicitly; normal tests must not depend on personal CLI installation.
    #[test]
    #[ignore = "requires HIMIND_CODEX_CANDIDATE_NATIVE_EXECUTABLE; native config/read only"]
    fn native_candidate_preflight_disables_inherited_servers_without_loading_project_config() {
        let executable = std::env::var_os("HIMIND_CODEX_CANDIDATE_NATIVE_EXECUTABLE")
            .expect("explicit native executable required");
        let root = std::env::temp_dir().join(format!(
            "himind.candidate-live-{:016x}",
            rand::random::<u64>()
        ));
        let candidate = root.join("candidate.with.period");
        let source = root.join("source");
        std::fs::create_dir_all(candidate.join(".git/objects")).unwrap();
        std::fs::create_dir_all(candidate.join(".codex")).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(candidate.join(".git/HEAD"), "ref: refs/heads/candidate\n").unwrap();
        std::fs::write(candidate.join(".codex/config.toml"), "[mcp_servers.himind_candidate_must_stay_untrusted]\ncommand=\"DO_NOT_EXECUTE_HIMIND_TEST\"\n").unwrap();
        let candidate = validate_roots(&candidate, &source).unwrap();
        let help = process::verify_command_with_cancel(
            &executable,
            &["exec", "--help"],
            PROBE_TIMEOUT,
            &|| Ok(false),
        )
        .unwrap();
        let inventory = process::verify_command_with_cancel(
            &executable,
            &["features", "list"],
            PROBE_TIMEOUT,
            &|| Ok(false),
        )
        .unwrap();
        let disabled = validate_capabilities(&help, &inventory).unwrap();
        let mut policy =
            policy_overrides(&candidate, "gpt-5.1-codex-mini", false, &disabled).unwrap();
        let initial = probe_config(&executable, &candidate, &policy, &|| Ok(false)).unwrap();
        assert!(!initial
            .mcp_servers
            .contains_key("himind_candidate_must_stay_untrusted"));
        let provider = pin_native_provider(&initial, &mut policy).unwrap();
        disable_mcp_servers(&initial, &mut policy).unwrap();
        let effective = probe_config(&executable, &candidate, &policy, &|| Ok(false)).unwrap();
        verify_effective_policy(
            &effective,
            &disabled,
            false,
            "gpt-5.1-codex-mini",
            &provider,
        )
        .unwrap();
        println!("native_preflight=true; model_inference=false; provider={provider}; project_config_skipped=true; all_mcp_disabled=true; shell_preserved=true; candidate={}", candidate.display());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Explicit opt-in, real native inference. This only asks for a marker;
    /// candidate/source are synthetic and the OS policy is read-only. Native
    /// auth remains native-owned. Never print config, environment or raw output.
    #[test]
    #[ignore = "requires native executable/model env; real model request, at most 180 seconds"]
    fn native_candidate_inference_preserves_native_provider_and_completes() {
        let executable = std::env::var_os("HIMIND_CODEX_CANDIDATE_NATIVE_EXECUTABLE")
            .expect("explicit native executable required");
        let model = std::env::var("HIMIND_CODEX_CANDIDATE_NATIVE_MODEL")
            .expect("explicit available native model required");
        struct NativeEnv(Option<std::ffi::OsString>);
        impl Drop for NativeEnv {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    std::env::set_var("HIMIND_CODEX_EXECUTABLE", value);
                } else {
                    std::env::remove_var("HIMIND_CODEX_EXECUTABLE");
                }
            }
        }
        let _env = NativeEnv(std::env::var_os("HIMIND_CODEX_EXECUTABLE"));
        std::env::set_var("HIMIND_CODEX_EXECUTABLE", executable);
        struct SyntheticRoot(PathBuf);
        impl Drop for SyntheticRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = SyntheticRoot(std::env::temp_dir().join(format!(
            "himind-candidate-inference-{:016x}",
            rand::random::<u64>()
        )));
        let source = root.0.join("source");
        let candidate = root.0.join("candidate");
        std::fs::create_dir_all(candidate.join(".git/objects")).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(candidate.join(".git/HEAD"), "ref: refs/heads/candidate\n").unwrap();
        std::fs::write(source.join("source-marker.txt"), "source untouched\n").unwrap();
        let started = Instant::now();
        let outcome = execute(
            candidate.to_str().unwrap(), source.to_str().unwrap(),
            "Do not use any tools, read any files, or make any changes. Reply with exactly HIMIND_CODEX_CANDIDATE_NATIVE_OK and nothing else.",
            &model, 180, true, &|| Ok(false),
            &format!("candidate-native-inference-{:016x}", rand::random::<u64>()), None,
        );
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                let failure = error
                    .downcast_ref::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>();
                println!(
                    "native_inference=false; native_failure={}; elapsed_ms={}",
                    failure.is_some(),
                    started.elapsed().as_millis()
                );
                panic!("CODEX_CANDIDATE_NATIVE_INFERENCE_FAILED");
            }
        };
        assert_eq!(outcome.text.trim(), "HIMIND_CODEX_CANDIDATE_NATIVE_OK");
        assert!(!outcome.session_id.is_empty());
        assert!(outcome.usage.is_some(), "native usage observation required");
        assert!(
            outcome.usage_receipt.is_object(),
            "native usage receipt required"
        );
        assert_eq!(
            std::fs::read_to_string(source.join("source-marker.txt")).unwrap(),
            "source untouched\n"
        );
        println!("native_inference=true; terminal=true; marker=true; usage=true; receipt=true; source_untouched=true; elapsed_ms={}", started.elapsed().as_millis());
    }
}
