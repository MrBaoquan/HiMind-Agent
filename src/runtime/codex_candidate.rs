//! Restricted Codex execution for host-owned scheduled candidates.
//!
//! Admission and authorization belong to Mission. This module accepts no grant
//! supplied by an LLM and never creates a candidate or writes back to its source.
//! `read-only` is an OS write policy, not a read-path allowlist. Network denial
//! applies to sandboxed commands; the native model service still needs network.

use crate::runtime::{codex, codex_transport, owned_tree::OwnedTree, process};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// Private readback contract for a future host-owned proposal adapter. The
// existing candidate route still uses its independent native admission gate.
#[allow(dead_code)]
mod proposal_readback;
#[cfg(all(windows, test))]
pub(crate) use proposal_readback::recovered_usage::test_completed_readback;
#[cfg(windows)]
pub(crate) use proposal_readback::recovered_usage::RecoveredReadback;
#[cfg(windows)]
mod history_observation;
#[cfg(windows)]
mod mission_implementation;
#[cfg(windows)]
pub(crate) use history_observation::{observe_retained_mission_history, NativeHistoryObservation};
#[cfg(windows)]
mod native_terminal;
#[cfg(windows)]
pub(crate) use native_terminal::VerifiedNativeTerminal;
#[cfg(all(windows, test))]
pub(crate) use native_terminal::{test_native_terminal, test_native_terminal_scope};
#[cfg(windows)]
mod readonly_review;
#[cfg(all(windows, test))]
pub(crate) use readonly_review::test_report as test_readonly_review_report;
#[cfg(windows)]
#[allow(dead_code)]
mod sparse_application;
#[cfg(windows)]
pub(crate) use mission_implementation::{
    first as execute_confirmed_mission_implementation,
    readback as readback_confirmed_mission_implementation, ImplementationReadback,
};
#[cfg(windows)]
pub(crate) use readonly_review::{
    first as execute_confirmed_mission_review, readback as readback_confirmed_mission_review,
    ReadonlyReviewReport,
};
#[cfg(windows)]
pub(crate) use sparse_application::VerifiedSparseApplication;
#[allow(dead_code)]
pub(crate) mod sparse_edits;

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONFIG_FRAME: u64 = 1024 * 1024;
const MAX_BUNDLED_CATALOG: u64 = 2 * 1024 * 1024;
const DISABLED_TOOL_SETTINGS: &[&str] = &[
    "agents.enabled",
    "tools.update_plan.enabled",
    "tools.experimental_request_user_input.enabled",
];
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
    "view_image",
    "default_mode_request_user_input",
];
const OPTIONAL_DISABLED: &[&str] = &[
    "executor_capability_discovery_v2",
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
    // Deprecated aliases emit notices even when false. The current native
    // policy is the top-level web_search="disabled", verified after loading.
    "skill_env_var_dependency_prompt",
    "external_agent_memory_import",
    "guardian_native_multi_agent_history",
    "wake_on_agent_messages",
    "send_async_message",
    "send_message_to_user_async",
    "runtime_agent_instances",
    "subagent_thread_environments",
    "network_proxy",
    "current_time_reminder",
    "sleep_tool",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    Preauthorized,
    HumanConfirmed,
}

impl Admission {
    pub(crate) fn model_source(self) -> &'static str {
        match self {
            Self::Preauthorized => "scheduler_authorization_binding",
            Self::HumanConfirmed => "scheduler_human_confirmed_plan",
        }
    }
}

/// The preauthorized planning entry remains source-compatible.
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
    execute_with_admission(
        Admission::Preauthorized,
        candidate_root,
        source_root,
        prompt,
        model,
        timeout_seconds,
        read_only,
        is_canceled,
        run_identity,
        output_schema,
    )
}

/// Only call after checking the host-owned admission for this invocation. The
/// model, timeout and roots must come from the persisted authorization or plan.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_with_admission(
    admission: Admission,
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
    require_compatible_bundled_tool_mode(&executable, model, &cancel)?;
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
    pin_missing_shell_defaults(&initial, &mut overrides)?;
    disable_mcp_servers(&initial, &mut overrides)?;
    let effective = probe_config(&executable, &candidate, &overrides, &cancel)?;
    verify_probe_policy(&effective, &candidate)?;
    verify_effective_policy(
        &effective, &disabled, read_only, model, &provider, &candidate,
    )?;
    // Re-read the exact final overrides, not the discovery policy. Both complete
    // native snapshots must agree before selecting the narrow legacy branch.
    let final_config = probe_config(&executable, &candidate, &overrides, &cancel)?;
    verify_probe_policy(&final_config, &candidate)?;
    verify_effective_policy(
        &final_config,
        &disabled,
        read_only,
        model,
        &provider,
        &candidate,
    )?;
    let binary_sha256 = if [&initial, &effective, &final_config]
        .iter()
        .any(|probe| !probe.warnings.is_empty())
    {
        executable_sha256(&executable)?
    } else {
        String::new()
    };
    let config_mode = select_config_mode(
        &[&initial, &effective, &final_config],
        &version,
        &binary_sha256,
    )?;
    if matches!(config_mode, ConfigMode::LegacyUserKeysVerified { .. })
        && executable_sha256(&executable)? != binary_sha256
    {
        return Err("CODEX_CANDIDATE_NATIVE_BINARY_CHANGED".into());
    }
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
    let mut command = execution_command(
        &executable,
        &candidate,
        &overrides,
        &result_path,
        &config_mode,
    );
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
        outcome.execution_provenance = Some(config_mode.provenance());
        outcome
    })
    .map_err(|error| {
        // Preserve usage and receipts while accurately identifying this
        // fixed-model candidate entry, including cancellation/failure paths.
        if let Ok(mut failure) =
            error.downcast::<crate::runtime::deepseek_harness::WorkflowRuntimeFailure>()
        {
            let provenance = failure.provenance.get_or_insert_with(|| json!({}));
            provenance["model_source"] = json!(admission.model_source());
            provenance["model_provider"] = json!(provider);
            provenance["provider_source"] = json!("native_config_projection");
            provenance["execution_profile"] = json!("codex_candidate.v1");
            provenance["configuration_validation"] = json!(config_mode.label());
            provenance["candidate_policy"] = config_mode.provenance();
            provenance["sandbox_mode"] = json!(if read_only {
                "read-only"
            } else {
                "workspace-write"
            });
            failure as Box<dyn Error>
        } else {
            "CODEX_CANDIDATE_EXECUTION_FAILED".into()
        }
    })
}

#[derive(Deserialize)]
struct BundledCatalog {
    models: Vec<BundledModel>,
}

#[derive(Deserialize)]
struct BundledModel {
    slug: String,
    tool_mode: Option<String>,
}

// Explicitly incompatible native metadata can rule out a route before a
// request. A missing model or mode here cannot prove what the live provider
// will select, so this is only a rejection gate.
fn check_bundled_tool_mode(json: &[u8], model: &str) -> Result<(), &'static str> {
    let catalog: BundledCatalog =
        serde_json::from_slice(json).map_err(|_| "CODEX_CANDIDATE_BUNDLED_MODE_UNAVAILABLE")?;
    let mut matches = catalog.models.iter().filter(|row| row.slug == model);
    if let Some(selected) = matches.next() {
        if matches.next().is_some() {
            return Err("CODEX_CANDIDATE_BUNDLED_MODE_UNAVAILABLE");
        }
        match selected.tool_mode.as_deref() {
            None | Some("direct") => {}
            Some("code_mode_only") => return Err("CODEX_CANDIDATE_MODEL_REQUIRES_CODE_MODE"),
            Some(_) => return Err("CODEX_CANDIDATE_BUNDLED_MODE_UNSUPPORTED"),
        }
    }
    Ok(())
}

fn require_compatible_bundled_tool_mode(
    executable: &OsStr,
    model: &str,
    cancel: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    const UNAVAILABLE: &str = "CODEX_CANDIDATE_BUNDLED_MODE_UNAVAILABLE";
    if cancel()? {
        return Err("CODEX_CANDIDATE_CANCELED".into());
    }
    // --bundled skips refresh. Do not load a replacement catalog, contact a
    // provider, open a conversation, or deliver the Mission prompt here.
    let mut command = process::hidden_command(executable);
    command
        .current_dir(Path::new(executable).parent().ok_or(UNAVAILABLE)?)
        .args(["debug", "models", "--bundled"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::remove_himind_secret_environment(&mut command);
    let (mut child, tree) = OwnedTree::spawn(&mut command).map_err(|_| UNAVAILABLE)?;
    let reader = child.stdout.take().ok_or(UNAVAILABLE)?;
    let model = model.to_owned();
    let payload = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        reader
            .take(MAX_BUNDLED_CATALOG + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() as u64 > MAX_BUNDLED_CATALOG {
            return Err(UNAVAILABLE);
        }
        check_bundled_tool_mode(&bytes, &model)
    });
    let start = Instant::now();
    let ready = loop {
        match cancel() {
            Ok(false) => {}
            Ok(true) => break Err("CODEX_CANDIDATE_CANCELED".into()),
            Err(error) => break Err(error),
        }
        if start.elapsed() >= PROBE_TIMEOUT {
            break Err(UNAVAILABLE.into());
        }
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => break Err(UNAVAILABLE.into()),
            Ok(Some(_)) if payload.is_finished() => match tree.has_active_processes() {
                Ok(false) => break Ok(()),
                Ok(true) => {}
                Err(_) => break Err(UNAVAILABLE.into()),
            },
            Ok(_) => {}
            Err(_) => break Err(UNAVAILABLE.into()),
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Err(error) = ready {
        tree.terminate(&mut child)
            .map_err(|_| "CODEX_CANDIDATE_BUNDLED_PROBE_STOP_FAILED")?;
        return Err(error);
    }
    payload.join().map_err(|_| UNAVAILABLE)??;
    Ok(())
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
    disabled_features(inventory)
}

fn disabled_features(inventory: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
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
        "shell_environment_policy.experimental_use_profile=false".into(),
        // One inline table avoids splitting paths containing periods into keys.
        format!(
            "projects={{{}={{trust_level=\"untrusted\"}}}}",
            quote(candidate)
        ),
    ];
    #[cfg(windows)]
    overrides.push("windows.sandbox=\"unelevated\"".into());
    overrides.extend(
        DISABLED_TOOL_SETTINGS
            .iter()
            .map(|key| format!("{key}=false")),
    );
    overrides.extend(
        disabled
            .iter()
            .map(|feature| format!("features.{feature}=false")),
    );
    Ok(overrides)
}

fn policy_command(executable: &OsStr, candidate: &Path, overrides: &[String]) -> Command {
    let mut command = codex::standalone_command(executable);
    for value in overrides {
        command.arg("-c").arg(value);
    }
    command.current_dir(candidate);
    process::remove_himind_secret_environment(&mut command);
    process::configure_hidden_process(&mut command);
    command
}

fn execution_command(
    executable: &OsStr,
    candidate: &Path,
    overrides: &[String],
    result_path: &Path,
    config_mode: &ConfigMode,
) -> Command {
    let mut command = policy_command(executable, candidate, overrides);
    // These are the same native config layers as the policy probe. Ignoring
    // user config here would discard the pinned custom provider's definition
    // and silently change the actual route. Rules/skills remain disabled.
    // The provider definition remains user-managed; the ID is not a frozen
    // endpoint/auth snapshot, nor is config/read + exec an atomic operation.
    command.arg("exec");
    if matches!(config_mode, ConfigMode::Strict) {
        command.arg("--strict-config");
    }
    command
        .args([
            "--ignore-rules",
            "--ephemeral",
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

/// Materialize native absent/null defaults without copying or widening a
/// user-provided exclusion list. A nonempty injected environment is forbidden.
fn pin_missing_shell_defaults(
    config: &EffectiveConfig,
    overrides: &mut Vec<String>,
) -> Result<(), Box<dyn Error>> {
    let policy = config
        .shell_environment_policy
        .as_ref()
        .ok_or("CODEX_CANDIDATE_POLICY_NOT_ENFORCEABLE")?;
    if policy.set.as_ref().is_some_and(|values| !values.is_empty()) {
        return Err("CODEX_CANDIDATE_POLICY_NOT_ENFORCEABLE".into());
    }
    if policy.set.is_none() {
        overrides.push("shell_environment_policy.set={}".into());
    }
    if policy.exclude.is_none() {
        overrides.push("shell_environment_policy.exclude=[]".into());
    }
    Ok(())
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
    skills: Option<SkillsPolicy>,
    cloud: Option<CloudPolicy>,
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
    project_doc_max_bytes: Option<u64>,
    allow_login_shell: Option<bool>,
    shell_environment_policy: Option<ShellEnvironmentPolicy>,
    #[serde(default)]
    projects: BTreeMap<String, ProjectPolicy>,
}
#[derive(Deserialize)]
struct SkillsPolicy {
    include_instructions: Option<bool>,
    bundled: Option<EnabledPolicy>,
}
#[derive(Deserialize)]
struct CloudPolicy {
    skills: Option<EnabledPolicy>,
}
#[derive(Deserialize)]
struct EnabledPolicy {
    enabled: Option<bool>,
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
#[derive(Deserialize)]
struct ShellEnvironmentPolicy {
    inherit: Option<String>,
    ignore_default_excludes: Option<bool>,
    set: Option<BTreeMap<String, serde::de::IgnoredAny>>,
    exclude: Option<Vec<serde::de::IgnoredAny>>,
    include_only: Option<Vec<serde::de::IgnoredAny>>,
    filters: Option<serde::de::IgnoredAny>,
    experimental_use_profile: Option<bool>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct ProjectPolicy {
    trust_level: Option<String>,
}
#[derive(Deserialize)]
struct ConfigOrigin {
    name: ConfigOriginName,
    version: String,
}
#[derive(Deserialize)]
struct ConfigOriginName {
    #[serde(rename = "type")]
    kind: String,
}
struct ProbedConfig {
    config: EffectiveConfig,
    origins: BTreeMap<String, ConfigOrigin>,
    warnings: Vec<BTreeSet<String>>,
}
impl std::ops::Deref for ProbedConfig {
    type Target = EffectiveConfig;
    fn deref(&self) -> &EffectiveConfig {
        &self.config
    }
}
// Serialized mode records identity; it never grants native configuration eligibility.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "details",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum ConfigMode {
    Strict,
    LegacyUserKeysVerified { user_revision: String },
}
impl ConfigMode {
    fn provenance(&self) -> Value {
        match self {
            Self::Strict => {
                json!({"configuration_validation":self.label(),"compatibility_profile":null})
            }
            Self::LegacyUserKeysVerified { user_revision } => json!({
                "configuration_validation":self.label(),
                "compatibility_profile":"codex_0.167.0_alpha3.2_legacy_user_keys.v1",
                "native_binary_sha256":LEGACY_NATIVE_SHA256,
                "user_config_revision":user_revision,
            }),
        }
    }
    fn label(&self) -> &'static str {
        match self {
            Self::Strict => "native_strict_config",
            Self::LegacyUserKeysVerified { .. } => "legacy_user_keys_verified",
        }
    }
}
const LEGACY_NATIVE_VERSION: &str = "codex-cli 0.167.0-alpha.3.2";
const LEGACY_NATIVE_SHA256: &str =
    "4b3286e35d7fe866c6b0eb3f07d7a4cdb5e96489576170dfd6b3a15aa1c67382";
const LEGACY_WARNING_HEADER: &str = "Codex is ignoring 2 unrecognized configuration settings. Check for typos or deprecated settings.";
const LEGACY_KEYS: [&str; 2] = ["disable_response_storage", "preferred_auth_method"];

fn executable_sha256(executable: &OsStr) -> Result<String, Box<dyn Error>> {
    let mut file = std::fs::File::open(Path::new(executable))
        .map_err(|_| "CODEX_CANDIDATE_NATIVE_BINARY_UNAVAILABLE")?;
    if file
        .metadata()
        .map_err(|_| "CODEX_CANDIDATE_NATIVE_BINARY_UNAVAILABLE")?
        .len()
        > 512 * 1024 * 1024
    {
        return Err("CODEX_CANDIDATE_NATIVE_BINARY_TOO_LARGE".into());
    }
    let mut hash = Sha256::new();
    let mut bytes = [0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut bytes)
            .map_err(|_| "CODEX_CANDIDATE_NATIVE_BINARY_UNAVAILABLE")?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

// This format was observed for the pinned native binary. It is not a general
// warning-text allowlist. Paths/summary text are discarded after parsing.
fn legacy_warning_paths(params: &WarningParams) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let fail = || -> Box<dyn Error> { "CODEX_CANDIDATE_CONFIG_WARNING_UNSUPPORTED".into() };
    if params.details.is_some() || !params.extra.is_empty() {
        return Err(fail());
    }
    let summary = params.summary.as_deref().ok_or_else(fail)?;
    let lines = summary.split('\n').collect::<Vec<_>>();
    if lines.len() != 3 || lines[0] != LEGACY_WARNING_HEADER {
        return Err(fail());
    }
    let mut paths = BTreeSet::new();
    for line in &lines[1..] {
        let entry = line.strip_prefix("  user (").ok_or_else(fail)?;
        let (source, key) = entry.rsplit_once("): `").ok_or_else(fail)?;
        let key = key.strip_suffix("` is ignored.").ok_or_else(fail)?;
        if source.is_empty()
            || source.len() > 1024
            || source
                .chars()
                .any(|value| value.is_control() || value == '`')
            || !LEGACY_KEYS.contains(&key)
            || !paths.insert(key.to_owned())
        {
            return Err(fail());
        }
    }
    if paths.len() != LEGACY_KEYS.len() {
        return Err(fail());
    }
    Ok(paths)
}

fn select_config_mode(
    probes: &[&ProbedConfig],
    version: &str,
    binary_sha256: &str,
) -> Result<ConfigMode, Box<dyn Error>> {
    let fail = || -> Box<dyn Error> { "CODEX_CANDIDATE_CONFIG_COMPATIBILITY_REJECTED".into() };
    if probes.len() < 3
        || probes.iter().enumerate().any(|(index, probe)| {
            probes[..index]
                .iter()
                .any(|prior| std::ptr::eq(*probe, *prior))
        })
    {
        return Err(fail());
    }
    let mode = if probes.iter().all(|probe| probe.warnings.is_empty()) {
        ConfigMode::Strict
    } else {
        if version.trim() != LEGACY_NATIVE_VERSION || binary_sha256 != LEGACY_NATIVE_SHA256 {
            return Err(fail());
        }
        let expected = LEGACY_KEYS
            .iter()
            .map(|key| (*key).to_owned())
            .collect::<BTreeSet<_>>();
        if probes
            .iter()
            .any(|probe| probe.warnings.len() != 1 || probe.warnings[0] != expected)
        {
            return Err(fail());
        }
        let revision = probes[0].origins.get(LEGACY_KEYS[0]).ok_or_else(fail)?;
        ConfigMode::LegacyUserKeysVerified {
            user_revision: revision.version.clone(),
        }
    };
    for probe in probes {
        validate_config_origins(&mode, &probe.origins)?;
    }
    Ok(mode)
}

fn validate_config_origins(
    mode: &ConfigMode,
    origins: &BTreeMap<String, ConfigOrigin>,
) -> Result<(), Box<dyn Error>> {
    let fail = || -> Box<dyn Error> { "CODEX_CANDIDATE_CONFIG_COMPATIBILITY_REJECTED".into() };
    if origins.is_empty() || origins.values().any(|origin| origin.name.kind == "project") {
        return Err(fail());
    }
    if let ConfigMode::LegacyUserKeysVerified { user_revision } = mode {
        let digest = user_revision.strip_prefix("sha256:").ok_or_else(fail)?;
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(fail());
        }
        for key in LEGACY_KEYS {
            let origin = origins.get(key).ok_or_else(fail)?;
            if origin.name.kind != "user" || origin.version != *user_revision {
                return Err(fail());
            }
        }
    }
    Ok(())
}

fn verify_probe_policy(probe: &ProbedConfig, _candidate: &Path) -> Result<(), Box<dyn Error>> {
    if probe.origins.is_empty()
        || probe
            .origins
            .values()
            .any(|origin| origin.name.kind == "project")
    {
        return Err("CODEX_CANDIDATE_PROJECT_CONFIG_NOT_ISOLATED".into());
    }
    // The native tools projection is partial. Verify ownership of the exact
    // overrides instead of treating omitted fields as false.
    if DISABLED_TOOL_SETTINGS.iter().any(|key| {
        probe
            .origins
            .get(*key)
            .is_none_or(|origin| origin.name.kind != "sessionFlags")
    }) {
        return Err("CODEX_CANDIDATE_POLICY_NOT_ENFORCEABLE".into());
    }
    Ok(())
}

#[derive(Default)]
struct ProbeState {
    initialized: bool,
    initialize_requested: bool,
    config_requested: bool,
    initialize_seen: bool,
    config_seen: bool,
    config: Option<EffectiveConfig>,
    origins: Option<BTreeMap<String, ConfigOrigin>>,
    warnings: Vec<BTreeSet<String>>,
    failed: bool,
    frames: usize,
}
#[derive(Deserialize)]
struct ProbeFrame {
    method: Option<String>,
    params: Option<WarningParams>,
    id: Option<u64>,
    #[serde(default)]
    result: ProbeResultField,
    error: Option<serde::de::IgnoredAny>,
}
#[derive(Default)]
struct ProbeResultField {
    present: bool,
    value: Option<ProbeResult>,
}
impl<'de> Deserialize<'de> for ProbeResultField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self {
            present: true,
            value: Option::<ProbeResult>::deserialize(deserializer)?,
        })
    }
}
#[derive(Deserialize)]
struct ProbeResult {
    config: Option<EffectiveConfig>,
    origins: Option<BTreeMap<String, ConfigOrigin>>,
}
#[derive(Deserialize)]
struct WarningParams {
    summary: Option<String>,
    details: Option<serde::de::IgnoredAny>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde::de::IgnoredAny>,
}

const CONFIG_PROBE_STOP_FAILED: &str = "CODEX_CANDIDATE_CONFIG_PROBE_STOP_FAILED";

fn probe_config(
    executable: &OsStr,
    candidate: &Path,
    overrides: &[String],
    cancel: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<ProbedConfig, Box<dyn Error>> {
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
            #[cfg(test)]
            if std::env::var("HIMIND_HOST_PROTOCOL_NATIVE_TEST").as_deref() == Ok("1") {
                eprintln!(
                    "native_config_probe_frame={}",
                    json!({"id":frame.id,"method":frame.method,"has_error":frame.error.is_some(),
                        "warning":frame.params.as_ref().map(|params| json!({
                            "extra_keys":params.extra.keys().collect::<Vec<_>>(),
                            "details_present":params.details.is_some(),
                            "summary_lines":params.summary.as_deref().map(|s|s.lines().count()),
                            "warning_key_names":params.summary.as_deref().map(|s|s.lines().skip(1).filter_map(|line|line.split('`').nth(1)).filter(|key|key.len()<=128 && key.bytes().all(|b|b.is_ascii_alphanumeric() || b"._-".contains(&b))).collect::<Vec<_>>()),
                            "warning_sources":params.summary.as_deref().map(|s|s.lines().skip(1).filter_map(|line|line.trim().split_once(" (").map(|(source,_)|source)).filter(|source|source.bytes().all(|b|b.is_ascii_alphabetic())).collect::<Vec<_>>()),
                            "legacy_header":params.summary.as_deref().and_then(|s|s.lines().next()) == Some(LEGACY_WARNING_HEADER),
                            "legacy_keys":LEGACY_KEYS.iter().filter(|key|params.summary.as_deref().is_some_and(|s|s.contains(**key))).collect::<Vec<_>>(),
                            "recognized_legacy":legacy_warning_paths(params).is_ok()
                        }))})
                );
            }
            let mut state = observed.lock().map_err(|_| {
                process::CaptureIssue::new(process::CaptureFailureKind::ObserverLock)
            })?;
            state.frames += 1;
            if state.frames > 64 {
                return Err(process::CaptureIssue::new(
                    process::CaptureFailureKind::RecordLimit,
                ));
            }
            if let Some(method) = frame.method.as_deref() {
                match method {
                    "configWarning" => {
                        match frame
                            .params
                            .as_ref()
                            .and_then(|params| legacy_warning_paths(params).ok())
                        {
                            Some(paths) if state.warnings.is_empty() => state.warnings.push(paths),
                            _ => state.failed = true,
                        }
                    }
                    // Observed status metadata carries no config diagnostics.
                    "remoteControl/status/changed" => {}
                    _ => state.failed = true,
                }
            }
            state.failed |= frame.error.is_some()
                || (frame.method.is_some() && (frame.id.is_some() || frame.result.present));
            if frame.id == Some(1) {
                state.failed |= state.initialize_seen || !state.initialize_requested;
                state.initialize_seen = true;
                state.initialized = frame.result.value.is_some() && frame.error.is_none();
                state.failed |= !state.initialized;
            } else if frame.id == Some(2) {
                state.failed |= state.config_seen || !state.initialized || !state.config_requested;
                state.config_seen = true;
                if let Some(result) = frame.result.value {
                    state.config = result.config;
                    state.origins = result.origins;
                }
                state.failed |=
                    state.config.is_none() || state.origins.is_none() || frame.error.is_some();
            } else if frame.id.is_some() || frame.method.is_none() {
                state.failed = true;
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
        {
            let mut state = state
                .lock()
                .map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_LOCK_FAILED")?;
            send(
                &mut input,
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"himind-candidate-policy","version":"1"},"capabilities":{"experimentalApi":true}}}),
            )?;
            state.initialize_requested = true;
        }
        let started = Instant::now();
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
            if state.initialized && !state.config_requested {
                send(
                    &mut input,
                    json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
                )?;
                send(
                    &mut input,
                    json!({"jsonrpc":"2.0","id":2,"method":"config/read","params":{"cwd":candidate,"includeLayers":false}}),
                )?;
                state.config_requested = true;
            }
            drop(state);
            if child.try_wait()?.is_some()
                || stdout.as_ref().is_none_or(|capture| capture.finished())
            {
                return Err("CODEX_CANDIDATE_CONFIG_PROBE_DISCONNECTED".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })();
    // Returning from the request closure closes stdin. Require native graceful
    // EOF shutdown before consulting the final warning collection: notifications
    // parsed after id=2 must not be lost. An unprovable boundary rejects the probe.
    let eof_started = Instant::now();
    let mut graceful_exit = false;
    while result.is_ok() && eof_started.elapsed() < Duration::from_secs(2) {
        match child.try_wait() {
            Ok(Some(status)) => match tree.has_active_processes() {
                Ok(false) => {
                    graceful_exit = status.success();
                    break;
                }
                Ok(true) => {}
                Err(_) => break,
            },
            Ok(None) => {}
            Err(_) => break,
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // A reaped root and closed pipes do not prove that its descendants exited.
    // Keep the Job handle until its active count is known to be zero, including
    // after forced termination. Drop's kill-on-close is only a fallback.
    let stopped = (|| -> Result<(), Box<dyn Error>> {
        tree.terminate(&mut child)?;
        let started = Instant::now();
        while tree.has_active_processes()? {
            if started.elapsed() >= Duration::from_secs(2) {
                return Err(CONFIG_PROBE_STOP_FAILED.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    })();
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
    stopped.map_err(|_| CONFIG_PROBE_STOP_FAILED)?;
    if result.is_ok() && (!clean || !graceful_exit) {
        return Err("CODEX_CANDIDATE_CONFIG_PROBE_OUTPUT_INVALID".into());
    }
    let config = result?;
    let mut state = state
        .lock()
        .map_err(|_| "CODEX_CANDIDATE_CONFIG_PROBE_LOCK_FAILED")?;
    if state.failed {
        return Err("CODEX_CANDIDATE_CONFIG_PROBE_REJECTED".into());
    }
    Ok(ProbedConfig {
        config,
        origins: state
            .origins
            .take()
            .ok_or("CODEX_CANDIDATE_CONFIG_ORIGINS_MISSING")?,
        warnings: std::mem::take(&mut state.warnings),
    })
}

fn verify_effective_policy(
    config: &EffectiveConfig,
    disabled: &BTreeSet<String>,
    read_only: bool,
    model: &str,
    provider: &str,
    candidate: &Path,
) -> Result<(), Box<dyn Error>> {
    let fail = || -> Box<dyn Error> { "CODEX_CANDIDATE_POLICY_NOT_ENFORCEABLE".into() };
    if config.project_doc_max_bytes != Some(0)
        || config.allow_login_shell != Some(false)
        || config
            .shell_environment_policy
            .as_ref()
            .and_then(|policy| policy.inherit.as_deref())
            != Some("core")
        || config
            .shell_environment_policy
            .as_ref()
            .and_then(|policy| policy.ignore_default_excludes)
            != Some(false)
        || config
            .shell_environment_policy
            .as_ref()
            .is_none_or(|policy| {
                policy.set.as_ref().is_none_or(|values| !values.is_empty())
                    || policy.exclude.is_none()
                    || policy
                        .include_only
                        .as_ref()
                        .is_some_and(|values| !values.is_empty())
                    || policy.filters.is_some()
                    || policy.experimental_use_profile != Some(false)
                    || !policy.extra.is_empty()
            })
        || config
            .projects
            .get(candidate.to_str().ok_or_else(fail)?)
            .and_then(|policy| policy.trust_level.as_deref())
            != Some("untrusted")
        || config.model.as_deref() != Some(model)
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
    fn bundled_catalog_rejects_known_incompatible_models_without_assuming_live_support() {
        let catalog = br#"{"models":[
            {"slug":"chosen-direct","tool_mode":"direct"},
            {"slug":"legacy"},
            {"slug":"needs-host","tool_mode":"code_mode_only"},
            {"slug":"future","tool_mode":"unknown"},
            {"slug":"duplicate","tool_mode":null},
            {"slug":"duplicate","tool_mode":"direct"}
        ]}"#;
        assert!(check_bundled_tool_mode(catalog, "chosen-direct").is_ok());
        assert!(check_bundled_tool_mode(catalog, "legacy").is_ok());
        assert!(check_bundled_tool_mode(catalog, "not-in-bundle").is_ok());
        for (model, error) in [
            ("needs-host", "CODEX_CANDIDATE_MODEL_REQUIRES_CODE_MODE"),
            ("future", "CODEX_CANDIDATE_BUNDLED_MODE_UNSUPPORTED"),
            ("duplicate", "CODEX_CANDIDATE_BUNDLED_MODE_UNAVAILABLE"),
        ] {
            assert_eq!(check_bundled_tool_mode(catalog, model), Err(error));
        }
        assert!(check_bundled_tool_mode(br#"{"models":"truncated"}"#, "chosen-direct").is_err());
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
    fn shell_defaults_are_materialized_only_when_absent_and_preserve_exclusions() {
        for (shell, expected) in [
            (
                json!({"set":null,"exclude":null}),
                vec![
                    "shell_environment_policy.set={}",
                    "shell_environment_policy.exclude=[]",
                ],
            ),
            (
                json!({}),
                vec![
                    "shell_environment_policy.set={}",
                    "shell_environment_policy.exclude=[]",
                ],
            ),
            (json!({"set":{},"exclude":[]}), vec![]),
            (json!({"set":{},"exclude":["PRIVATE"]}), vec![]),
            (
                json!({"set":null,"exclude":["PRIVATE"]}),
                vec!["shell_environment_policy.set={}"],
            ),
            (
                json!({"set":{},"exclude":null}),
                vec!["shell_environment_policy.exclude=[]"],
            ),
        ] {
            let config: EffectiveConfig =
                serde_json::from_value(json!({"shell_environment_policy":shell})).unwrap();
            let mut overrides = Vec::new();
            pin_missing_shell_defaults(&config, &mut overrides).unwrap();
            assert_eq!(overrides, expected);
        }
        for shell in [
            Value::Null,
            json!({"set":{"PRIVATE":"synthetic-secret"},"exclude":["PRIVATE"]}),
        ] {
            let config: EffectiveConfig =
                serde_json::from_value(json!({"shell_environment_policy":shell})).unwrap();
            let mut overrides = Vec::new();
            assert!(pin_missing_shell_defaults(&config, &mut overrides).is_err());
            assert!(overrides.is_empty());
        }
    }

    #[test]
    fn current_search_policy_avoids_deprecated_aliases_from_native_inventory() {
        let (help, inventory) = capabilities();
        let inventory = format!("{inventory}\nweb_search_cached deprecated false\nweb_search_request deprecated false\n");
        let disabled = validate_capabilities(&help, &inventory).unwrap();
        for key in ["web_search_cached", "web_search_request"] {
            assert!(!disabled.contains(key));
        }
        for read_only in [false, true] {
            let policy = policy_overrides(
                Path::new("C:/candidate"),
                "fixed-model",
                read_only,
                &disabled,
            )
            .unwrap();
            assert!(policy.iter().any(|v| v == "web_search=\"disabled\""));
            assert!(!policy.iter().any(|v| v.starts_with("features.web_search_")));
        }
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
            "features.view_image=false",
            "features.default_mode_request_user_input=false",
            "agents.enabled=false",
            "tools.update_plan.enabled=false",
            "tools.experimental_request_user_input.enabled=false",
            "sandbox_workspace_write.network_access=false",
            "sandbox_workspace_write.writable_roots=[]",
            "approval_policy=\"never\"",
            "notify=[]",
            "shell_environment_policy.experimental_use_profile=false",
        ] {
            assert!(policy.iter().any(|item| item == required));
        }
        let command = execution_command(
            OsStr::new("codex.exe"),
            Path::new("candidate"),
            &policy,
            Path::new("result.txt"),
            &ConfigMode::Strict,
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
            "mcp_servers":{"safe":{"enabled":false,"env":{"SHOULD_BE_SKIPPED":"secret"}}},
            "project_doc_max_bytes":0,"allow_login_shell":false,
            "shell_environment_policy":{"inherit":"core","ignore_default_excludes":false,"set":{},"exclude":[],"include_only":null,"filters":null,"experimental_use_profile":false},
            "projects":{"candidate":{"trust_level":"untrusted"}}});
        let verify = |value: Value| {
            verify_effective_policy(
                &serde_json::from_value::<EffectiveConfig>(value).unwrap(),
                &disabled,
                false,
                "fixed-model",
                "himind",
                Path::new("candidate"),
            )
        };
        assert!(verify(baseline.clone()).is_ok());
        let mut unknown_shell_field = baseline.clone();
        unknown_shell_field["shell_environment_policy"]["future_unsafe_policy"] = json!(true);
        assert!(verify(unknown_shell_field).is_err());
        for (pointer, value) in [
            ("/mcp_servers/safe/enabled", json!(true)),
            ("/features/apps", json!(true)),
            ("/features/view_image", json!(true)),
            ("/features/default_mode_request_user_input", json!(true)),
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
            ("/project_doc_max_bytes", json!(1024)),
            ("/allow_login_shell", json!(true)),
            ("/shell_environment_policy/inherit", json!("all")),
            (
                "/shell_environment_policy/ignore_default_excludes",
                json!(true),
            ),
            ("/shell_environment_policy/set", json!({"PRIVATE":"secret"})),
            ("/shell_environment_policy/set", Value::Null),
            ("/shell_environment_policy/exclude", Value::Null),
            ("/shell_environment_policy/include_only", json!(["PRIVATE"])),
            ("/shell_environment_policy/filters", json!([])),
            (
                "/shell_environment_policy/experimental_use_profile",
                json!(true),
            ),
            (
                "/shell_environment_policy/experimental_use_profile",
                Value::Null,
            ),
            ("/projects/candidate/trust_level", json!("trusted")),
        ] {
            let mut relaxed = baseline.clone();
            *relaxed.pointer_mut(pointer).unwrap() = value;
            assert!(verify(relaxed).is_err(), "{pointer}");
        }
    }

    fn legacy_probe() -> ProbedConfig {
        let params: WarningParams = serde_json::from_value(json!({
            "summary":format!("{LEGACY_WARNING_HEADER}\n  user (C:/private/config.toml): `disable_response_storage` is ignored.\n  user (C:/private/config.toml): `preferred_auth_method` is ignored."),
            "details":null
        })).unwrap();
        let revision = format!("sha256:{}", "a".repeat(64));
        ProbedConfig {
            config: EffectiveConfig::default(),
            warnings: vec![legacy_warning_paths(&params).unwrap()],
            origins: LEGACY_KEYS
                .iter()
                .map(|key| {
                    (
                        (*key).to_owned(),
                        ConfigOrigin {
                            name: ConfigOriginName {
                                kind: "user".into(),
                            },
                            version: revision.clone(),
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn legacy_config_compatibility_is_binary_and_complete_user_revision_bound() {
        let a = legacy_probe();
        let b = legacy_probe();
        let c = legacy_probe();
        let mode =
            select_config_mode(&[&a, &b, &c], LEGACY_NATIVE_VERSION, LEGACY_NATIVE_SHA256).unwrap();
        assert!(matches!(mode, ConfigMode::LegacyUserKeysVerified { .. }));
        let provenance = mode.provenance();
        assert_eq!(
            provenance["configuration_validation"],
            "legacy_user_keys_verified"
        );
        assert_eq!(provenance["native_binary_sha256"], LEGACY_NATIVE_SHA256);
        assert!(provenance["user_config_revision"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"));
        assert!(!serde_json::to_string(&provenance)
            .unwrap()
            .contains("private"));
        assert_eq!(
            ConfigMode::Strict.provenance()["configuration_validation"],
            "native_strict_config"
        );
        for (version, digest) in [
            ("different", LEGACY_NATIVE_SHA256),
            (LEGACY_NATIVE_VERSION, "different"),
        ] {
            assert!(select_config_mode(&[&a, &b, &c], version, digest).is_err());
        }
        for variant in 0..7 {
            let mut altered = legacy_probe();
            match variant {
                0 => altered.warnings.clear(),
                1 => altered
                    .warnings
                    .push(LEGACY_KEYS.iter().map(|key| (*key).to_owned()).collect()),
                2 => {
                    altered.warnings[0].insert("sandbox_mode".into());
                }
                3 => {
                    altered.origins.remove(LEGACY_KEYS[0]);
                }
                4 => {
                    altered.origins.get_mut(LEGACY_KEYS[0]).unwrap().name.kind =
                        "sessionFlags".into()
                }
                5 => {
                    altered.origins.get_mut(LEGACY_KEYS[0]).unwrap().version =
                        format!("sha256:{}", "b".repeat(64))
                }
                _ => {
                    altered.origins.insert(
                        "extra".into(),
                        ConfigOrigin {
                            name: ConfigOriginName {
                                kind: "project".into(),
                            },
                            version: "private".into(),
                        },
                    );
                }
            }
            assert!(
                select_config_mode(
                    &[&a, &b, &altered],
                    LEGACY_NATIVE_VERSION,
                    LEGACY_NATIVE_SHA256
                )
                .is_err(),
                "variant={variant}"
            );
        }
        let mut strict_a = legacy_probe();
        strict_a.warnings.clear();
        let mut strict_b = legacy_probe();
        strict_b.warnings.clear();
        let mut strict_c = legacy_probe();
        strict_c.warnings.clear();
        assert_eq!(
            select_config_mode(&[&strict_a, &strict_b, &strict_c], "other", "other").unwrap(),
            ConfigMode::Strict
        );
        let command = execution_command(
            OsStr::new("codex.exe"),
            Path::new("candidate"),
            &[],
            Path::new("result.txt"),
            &mode,
        );
        assert!(!command.get_args().any(|value| value == "--strict-config"));
        for flag in ["--ignore-rules", "--ephemeral", "--json"] {
            assert!(command.get_args().any(|value| value == flag));
        }
        assert!(!command
            .get_args()
            .any(|value| value == "--ignore-user-config"
                || value == "--dangerously-bypass-approvals-and-sandbox"));
    }

    #[test]
    fn config_mode_requires_three_distinct_probe_observations() {
        for strict in [false, true] {
            let mut a = legacy_probe();
            let mut b = legacy_probe();
            let mut c = legacy_probe();
            if strict {
                a.warnings.clear();
                b.warnings.clear();
                c.warnings.clear();
            }
            for probes in [
                vec![],
                vec![&a],
                vec![&a, &b],
                vec![&a, &a, &a],
                vec![&a, &b, &a],
                vec![&a, &b, &b],
                vec![&a, &b, &c, &a],
            ] {
                assert!(
                    select_config_mode(&probes, LEGACY_NATIVE_VERSION, LEGACY_NATIVE_SHA256)
                        .is_err(),
                    "strict={strict}, probes={}",
                    probes.len()
                );
            }
            assert!(
                select_config_mode(&[&a, &b, &c], LEGACY_NATIVE_VERSION, LEGACY_NATIVE_SHA256)
                    .is_ok()
            );
        }
    }

    #[test]
    fn config_mode_rejects_cross_probe_user_revision_changes() {
        let a = legacy_probe();
        let b = legacy_probe();
        let mut c = legacy_probe();
        for origin in c.origins.values_mut() {
            origin.version = format!("sha256:{}", "b".repeat(64));
        }
        let changed_mode = ConfigMode::LegacyUserKeysVerified {
            user_revision: format!("sha256:{}", "b".repeat(64)),
        };
        assert!(validate_config_origins(&changed_mode, &c.origins).is_ok());
        assert!(
            select_config_mode(&[&a, &b, &c], LEGACY_NATIVE_VERSION, LEGACY_NATIVE_SHA256).is_err()
        );
    }

    #[test]
    fn config_origins_require_complete_matching_user_revision() {
        let mode = ConfigMode::LegacyUserKeysVerified {
            user_revision: format!("sha256:{}", "a".repeat(64)),
        };
        assert!(validate_config_origins(&mode, &legacy_probe().origins).is_ok());
        for key in LEGACY_KEYS {
            let mut missing = legacy_probe();
            missing.origins.remove(key);
            assert!(validate_config_origins(&mode, &missing.origins).is_err());
            for kind in ["sessionFlags", "system", "project", "unknown", "User"] {
                let mut altered = legacy_probe();
                altered.origins.get_mut(key).unwrap().name.kind = kind.into();
                assert!(
                    validate_config_origins(&mode, &altered.origins).is_err(),
                    "key={key}, kind={kind}"
                );
            }
            for revision in [
                format!("sha256:{}", "a".repeat(63)),
                format!("sha256:{}", "a".repeat(65)),
                format!("sha256:{}g", "a".repeat(63)),
                format!("SHA256:{}", "a".repeat(64)),
                format!("sha256:{}", "b".repeat(64)),
            ] {
                let mut altered = legacy_probe();
                altered.origins.get_mut(key).unwrap().version = revision;
                assert!(validate_config_origins(&mode, &altered.origins).is_err());
            }
        }
        for revision in [
            String::new(),
            format!("sha256:{}", "a".repeat(63)),
            format!("sha256:{}", "a".repeat(65)),
            format!("sha256:{}g", "a".repeat(63)),
            format!("SHA256:{}", "a".repeat(64)),
        ] {
            let mut altered = legacy_probe();
            for origin in altered.origins.values_mut() {
                origin.version = revision.clone();
            }
            let invalid_mode = ConfigMode::LegacyUserKeysVerified {
                user_revision: revision,
            };
            assert!(validate_config_origins(&invalid_mode, &altered.origins).is_err());
        }
    }

    #[test]
    fn strict_config_origins_require_nonempty_project_free_sources() {
        let mut a = legacy_probe();
        a.warnings.clear();
        let mut b = legacy_probe();
        b.warnings.clear();
        let mut c = legacy_probe();
        c.warnings.clear();
        assert_eq!(
            select_config_mode(&[&a, &b, &c], "unknown native version", "unknown digest").unwrap(),
            ConfigMode::Strict
        );
        assert!(validate_config_origins(&ConfigMode::Strict, &BTreeMap::new()).is_err());
        c.origins.clear();
        assert!(select_config_mode(&[&a, &b, &c], "unknown", "unknown").is_err());
        c.origins.insert(
            "extra".into(),
            ConfigOrigin {
                name: ConfigOriginName {
                    kind: "project".into(),
                },
                version: "private".into(),
            },
        );
        assert!(validate_config_origins(&ConfigMode::Strict, &c.origins).is_err());
        assert!(select_config_mode(&[&a, &b, &c], "unknown", "unknown").is_err());
        c.origins.get_mut("extra").unwrap().name.kind = "sessionFlags".into();
        assert!(validate_config_origins(&ConfigMode::Strict, &c.origins).is_ok());
        assert_eq!(
            select_config_mode(&[&a, &b, &c], "unknown", "unknown").unwrap(),
            ConfigMode::Strict
        );
    }

    #[test]
    fn config_mode_descriptor_encoding_is_tagged_and_rejects_unknown_fields() {
        let legacy = ConfigMode::LegacyUserKeysVerified {
            user_revision: format!("sha256:{}", "a".repeat(64)),
        };
        for (mode, encoded) in [
            (ConfigMode::Strict, json!({"kind":"strict"})),
            (
                legacy.clone(),
                json!({
                    "kind":"legacy_user_keys_verified",
                    "details":{"user_revision":format!("sha256:{}", "a".repeat(64))}
                }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&mode).unwrap(), encoded);
            assert_eq!(serde_json::from_value::<ConfigMode>(encoded).unwrap(), mode);
        }
        for encoded in [
            json!("strict"),
            json!({}),
            json!({"kind":"unknown"}),
            json!({"kind":"strict","unknown":true}),
            json!({"kind":"strict","user_revision":"private"}),
            json!({"kind":"strict","details":{"user_revision":"private"}}),
            json!({"kind":"legacy_user_keys_verified"}),
            json!({"kind":"legacy_user_keys_verified","details":{"user_revision":"private"},"unknown":true}),
            json!({"kind":"legacy_user_keys_verified","details":{"user_revision":"private","unknown":true}}),
        ] {
            assert!(serde_json::from_value::<ConfigMode>(encoded).is_err());
        }
        let recorded: ConfigMode = serde_json::from_value(json!({
            "kind":"legacy_user_keys_verified",
            "details":{"user_revision":"not-a-digest"}
        }))
        .unwrap();
        assert!(validate_config_origins(&recorded, &legacy_probe().origins).is_err());
    }

    #[test]
    fn legacy_warning_grammar_rejects_unknown_or_incomplete_diagnostics() {
        let valid=format!("{LEGACY_WARNING_HEADER}\n  user (C:/private/config.toml): `disable_response_storage` is ignored.\n  user (C:/private/config.toml): `preferred_auth_method` is ignored.");
        for summary in [
            valid.replace("2 unrecognized", "3 unrecognized"),
            valid.replace("preferred_auth_method", "sandbox_mode"),
            valid.replace("preferred_auth_method", "disable_response_storage"),
            valid.replace("  user (", "  project ("),
            format!("{valid}\n"),
            format!("{valid}\nextra"),
            valid.replace(" is ignored.", " is unknown."),
        ] {
            let params: WarningParams =
                serde_json::from_value(json!({"summary":summary,"details":null})).unwrap();
            let error = legacy_warning_paths(&params).err().unwrap().to_string();
            assert!(!error.contains("private"));
        }
        for extra in [
            json!({"summary":valid,"details":"private"}),
            json!({"summary":valid,"details":null,"unknown":"private"}),
        ] {
            let params: WarningParams = serde_json::from_value(extra).unwrap();
            assert!(legacy_warning_paths(&params).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn candidate_probe_collects_late_warnings_after_config_and_requires_clean_eof() {
        let root = std::env::temp_dir().join(format!(
            "candidate-probe-fixture-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        struct FixtureRoot(PathBuf);
        impl Drop for FixtureRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = FixtureRoot(root.clone());
        let source = root.join("native.rs");
        std::fs::write(&source,r###"
use std::{fs,io::{self,BufRead,Write},time::Duration};
fn main(){
 let args=std::env::args().collect::<Vec<_>>();
 if args.iter().any(|v|v=="--probe-descendant") {
  fs::write("descendant.pid",std::process::id().to_string()).unwrap();
  std::thread::sleep(Duration::from_secs(10));return;
 }
 if args.iter().any(|v|v=="exec"){fs::write("exec.started","unexpected").unwrap();std::process::exit(1);}
 let mode=fs::read_to_string("mode").unwrap();
 if mode=="unsolicited_response" {println!("{}",fs::read_to_string("response.json").unwrap());io::stdout().flush().unwrap();}
 for line in io::stdin().lock().lines(){
  let line=line.unwrap();
  if line.contains("\"id\":1") {println!("{{\"id\":1,\"result\":{{}}}}");io::stdout().flush().unwrap();}
  if line.contains("\"id\":2") {
   println!("{}",fs::read_to_string("response.json").unwrap());io::stdout().flush().unwrap();
   std::thread::sleep(Duration::from_millis(60));
   if mode!="none" {println!("{}",fs::read_to_string("warning.json").unwrap());}
   if mode=="duplicate" {println!("{}",fs::read_to_string("warning.json").unwrap());}
   if mode=="unknown_notification" {println!("{{\"method\":\"futureDiagnostic\",\"params\":{{}}}}");}
   if mode=="duplicate_config" {println!("{}",fs::read_to_string("response.json").unwrap());}
   if mode=="duplicate_initialize" {println!("{{\"id\":1,\"result\":{{}}}}");}
   if mode=="unknown_response" {println!("{{\"id\":99,\"result\":{{}}}}");}
   if mode=="mixed_response" {println!("{{\"id\":2,\"method\":\"remoteControl/status/changed\",\"result\":{{}}}}");}
   if mode=="mixed_notification" {println!("{{\"method\":\"remoteControl/status/changed\",\"result\":{{}}}}");}
   if mode=="mixed_notification_null" {println!("{{\"method\":\"remoteControl/status/changed\",\"result\":null}}");}
   io::stdout().flush().unwrap();
  }
 }
 if mode=="descendant_closed_pipes" {
  use std::process::{Command,Stdio};
  let _child=Command::new(&args[0]).arg("--probe-descendant")
   .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
  let started=std::time::Instant::now();
  while !std::path::Path::new("descendant.pid").exists() {
   assert!(started.elapsed()<Duration::from_secs(2));
   std::thread::sleep(Duration::from_millis(5));
  }
 }
 if mode=="hang" {std::thread::sleep(Duration::from_secs(6));}
}
"###).unwrap();
        let executable = root.join("native.exe");
        let compiler = process::hidden_command("rustc")
            .arg(&source)
            .args(["--edition=2021", "-C", "debuginfo=0", "-o"])
            .arg(&executable)
            .output()
            .unwrap();
        assert!(compiler.status.success(), "probe fixture compile failed");
        let snapshot = legacy_probe();
        let revision = format!("sha256:{}", "a".repeat(64));
        let response = json!({"id":2,"result":{"config":{"model_provider":"himind"},"origins":{
            "disable_response_storage":{"name":{"type":"user","file":"private"},"version":revision},
            "preferred_auth_method":{"name":{"type":"user","file":"private"},"version":revision}
        }}});
        let warning = json!({"method":"configWarning","params":{"summary":format!("{LEGACY_WARNING_HEADER}\n  user (C:/private/config.toml): `disable_response_storage` is ignored.\n  user (C:/private/config.toml): `preferred_auth_method` is ignored."),"details":null}});
        std::fs::write(
            root.join("response.json"),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("warning.json"),
            serde_json::to_vec(&warning).unwrap(),
        )
        .unwrap();
        for mode in [
            "valid",
            "none",
            "duplicate",
            "unknown_notification",
            "hang",
            "missing_origins",
            "duplicate_config",
            "duplicate_initialize",
            "unknown_response",
            "unsolicited_response",
            "mixed_response",
            "mixed_notification",
            "mixed_notification_null",
            "descendant_closed_pipes",
        ] {
            std::fs::write(root.join("mode"), mode).unwrap();
            let mut current = response.clone();
            if mode == "missing_origins" {
                current["result"].as_object_mut().unwrap().remove("origins");
            }
            std::fs::write(
                root.join("response.json"),
                serde_json::to_vec(&current).unwrap(),
            )
            .unwrap();
            let result = probe_config(executable.as_os_str(), &root, &[], &|| Ok(false));
            match mode {
                "valid" => {
                    let result = result.unwrap();
                    assert_eq!(result.warnings, snapshot.warnings);
                    assert_eq!(result.origins.len(), 2);
                }
                "none" => assert!(result.unwrap().warnings.is_empty()),
                "descendant_closed_pipes" => {
                    assert_eq!(
                        result.err().unwrap().to_string(),
                        "CODEX_CANDIDATE_CONFIG_PROBE_OUTPUT_INVALID"
                    );
                    let pid = std::fs::read_to_string(root.join("descendant.pid"))
                        .unwrap()
                        .parse::<u32>()
                        .unwrap();
                    assert!(!crate::mcp_ipc::process_is_alive(pid));
                }
                _ => {
                    let error = result.err().expect("unsafe probe must reject");
                    assert!(!error.to_string().contains("private"));
                }
            }
            assert!(!root.join("exec.started").exists());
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

    #[test]
    fn candidate_config_requires_session_flags_to_own_each_native_tool_override() {
        let mut probe = ProbedConfig {
            config: EffectiveConfig::default(),
            origins: BTreeMap::from([(
                "model".into(),
                ConfigOrigin {
                    name: ConfigOriginName {
                        kind: "user".into(),
                    },
                    version: "revision".into(),
                },
            )]),
            warnings: Vec::new(),
        };
        let candidate = Path::new("candidate");
        assert!(verify_probe_policy(&probe, candidate).is_err());
        for key in DISABLED_TOOL_SETTINGS {
            probe.origins.insert(
                (*key).into(),
                ConfigOrigin {
                    name: ConfigOriginName {
                        kind: "sessionFlags".into(),
                    },
                    version: "revision".into(),
                },
            );
        }
        assert!(verify_probe_policy(&probe, candidate).is_ok());
        for key in DISABLED_TOOL_SETTINGS {
            let origin = probe.origins.get_mut(*key).unwrap();
            origin.name.kind = "user".into();
            assert!(verify_probe_policy(&probe, candidate).is_err(), "{key}");
            probe.origins.get_mut(*key).unwrap().name.kind = "sessionFlags".into();
        }
    }

    #[test]
    #[ignore = "requires exact desktop Codex CLI with gpt-6.1-sol CodeModeOnly bundle"]
    fn native_bundled_catalog_rejects_code_mode_only_without_model_delivery() {
        let executable = std::env::var_os("HIMIND_CODEX_CANDIDATE_NATIVE_EXECUTABLE")
            .expect("explicit native executable required");
        let failure =
            require_compatible_bundled_tool_mode(&executable, "gpt-6.1-sol", &|| Ok(false))
                .unwrap_err();
        assert_eq!(
            failure.to_string(),
            "CODEX_CANDIDATE_MODEL_REQUIRES_CODE_MODE"
        );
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
        pin_missing_shell_defaults(&initial, &mut policy).unwrap();
        disable_mcp_servers(&initial, &mut policy).unwrap();
        let effective = probe_config(&executable, &candidate, &policy, &|| Ok(false)).unwrap();
        verify_probe_policy(&effective, &candidate).unwrap();
        verify_effective_policy(
            &effective,
            &disabled,
            false,
            "gpt-5.1-codex-mini",
            &provider,
            &candidate,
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
                let stderr_class = failure
                    .and_then(|value| value.provenance.as_ref())
                    .and_then(|value| value.get("stderr_class"))
                    .and_then(Value::as_str)
                    .filter(|value| {
                        matches!(
                            *value,
                            "empty"
                                | "not_captured"
                                | "capture_failed"
                                | "configuration"
                                | "cli_arguments"
                                | "sandbox_setup"
                                | "authentication_or_access"
                                | "upstream_service_unavailable"
                                | "upstream_gateway_error"
                                | "rate_limited"
                                | "response_stream"
                                | "connection"
                                | "unclassified"
                        )
                    })
                    .unwrap_or("unavailable");
                let message = error.to_string();
                let safe_codes: &[&str] = &[
                    "CODEX_CANDIDATE_CANCELED",
                    "CODEX_CANDIDATE_BUNDLED_MODE_UNAVAILABLE",
                    "CODEX_CANDIDATE_BUNDLED_MODE_UNSUPPORTED",
                    "CODEX_CANDIDATE_BUNDLED_PROBE_STOP_FAILED",
                    "CODEX_CANDIDATE_MODEL_REQUIRES_CODE_MODE",
                    "CODEX_CANDIDATE_CONFIG_COMPATIBILITY_REJECTED",
                    "CODEX_CANDIDATE_CONFIG_ORIGINS_MISSING",
                    "CODEX_CANDIDATE_CONFIG_PROBE_DISCONNECTED",
                    "CODEX_CANDIDATE_CONFIG_PROBE_LAUNCH_FAILED",
                    "CODEX_CANDIDATE_CONFIG_PROBE_LOCK_FAILED",
                    "CODEX_CANDIDATE_CONFIG_PROBE_OUTPUT_INVALID",
                    "CODEX_CANDIDATE_CONFIG_PROBE_PIPE_FAILED",
                    "CODEX_CANDIDATE_CONFIG_PROBE_REJECTED",
                    "CODEX_CANDIDATE_CONFIG_PROBE_STOP_FAILED",
                    "CODEX_CANDIDATE_CONFIG_PROBE_TIMEOUT",
                    "CODEX_CANDIDATE_CONFIG_PROBE_WRITE_FAILED",
                    "CODEX_CANDIDATE_CONFIG_WARNING_UNSUPPORTED",
                    "CODEX_CANDIDATE_DEADLINE_EXCEEDED",
                    "CODEX_CANDIDATE_EXECUTION_FAILED",
                    "CODEX_CANDIDATE_GIT_METADATA_LIMIT",
                    "CODEX_CANDIDATE_GIT_NOT_INDEPENDENT",
                    "CODEX_CANDIDATE_GIT_UNAVAILABLE",
                    "CODEX_CANDIDATE_INVALID_BINDING",
                    "CODEX_CANDIDATE_MCP_TRANSPORT_UNKNOWN",
                    "CODEX_CANDIDATE_NATIVE_BINARY_CHANGED",
                    "CODEX_CANDIDATE_NATIVE_BINARY_TOO_LARGE",
                    "CODEX_CANDIDATE_NATIVE_BINARY_UNAVAILABLE",
                    "CODEX_CANDIDATE_NATIVE_EXECUTABLE",
                    "CODEX_CANDIDATE_NATIVE_INFERENCE_FAILED",
                    "CODEX_CANDIDATE_NATIVE_MODEL",
                    "CODEX_CANDIDATE_NATIVE_OK",
                    "CODEX_CANDIDATE_NATIVE_PROVIDER_UNAVAILABLE",
                    "CODEX_CANDIDATE_POLICY_NOT_ENFORCEABLE",
                    "CODEX_CANDIDATE_PROJECT_CONFIG_NOT_ISOLATED",
                    "CODEX_CANDIDATE_REQUIRED_CLI_CAPABILITY_MISSING",
                    "CODEX_CANDIDATE_REQUIRED_FEATURE_MISSING",
                    "CODEX_CANDIDATE_ROOTS_NOT_INDEPENDENT",
                    "CODEX_CANDIDATE_ROOT_NOT_ABSOLUTE",
                    "CODEX_CANDIDATE_ROOT_NOT_UTF",
                    "CODEX_CANDIDATE_ROOT_TOO_LONG",
                    "CODEX_CANDIDATE_ROOT_UNAVAILABLE",
                    "CODEX_CANDIDATE_SOURCE_UNAVAILABLE",
                    "CODEX_CANDIDATE_UNSAFE_MCP_ID",
                ];
                let rejection = safe_codes
                    .iter()
                    .copied()
                    .find(|value| *value == message)
                    .unwrap_or("NATIVE_RUNTIME_FAILURE");
                let exit_code = failure
                    .and_then(|value| value.provenance.as_ref())
                    .and_then(|value| value.get("exit_code"))
                    .and_then(Value::as_i64);
                println!(
                    "native_inference=false; native_failure={}; rejection={}; stderr_class={}; exit_code={:?}; elapsed_ms={}",
                    failure.is_some(),rejection,stderr_class,exit_code,
                    started.elapsed().as_millis()
                );
                panic!("CODEX_CANDIDATE_NATIVE_INFERENCE_FAILED");
            }
        };
        assert_eq!(outcome.text.trim(), "HIMIND_CODEX_CANDIDATE_NATIVE_OK");
        let policy = outcome
            .execution_provenance
            .as_ref()
            .expect("native candidate policy receipt required");
        match policy["configuration_validation"].as_str() {
            Some("native_strict_config") => assert!(policy["compatibility_profile"].is_null()),
            Some("legacy_user_keys_verified") => {
                assert_eq!(
                    policy["compatibility_profile"],
                    "codex_0.167.0_alpha3.2_legacy_user_keys.v1"
                );
                assert_eq!(policy["native_binary_sha256"], LEGACY_NATIVE_SHA256);
                assert!(policy["user_config_revision"]
                    .as_str()
                    .unwrap()
                    .starts_with("sha256:"));
            }
            _ => panic!("native candidate policy receipt invalid"),
        }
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
