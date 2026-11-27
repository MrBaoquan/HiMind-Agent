//! Sealed host preparation and read-only recovery. Stored JSON never supplies
//! a Command or credential/environment snapshot. It is checked against the
//! original reservation and re-attested native source before use.
use super::super::qualification;
use super::super::{AttestedLaunch, ProposalThread};
use super::*;
use crate::mission::RetainedAttemptHistory;
use crate::runtime::codex_candidate as candidate;
use crate::store::local_runs::mission_proposals::MissionProposalReadback;
use crate::workflow::PrivateMissionAttempt;
use serde_json::Value;

const IDENTITY: &str = "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH";
const DESCRIPTOR: &str = "CODEX_PROPOSAL_HOST_DESCRIPTOR_INVALID";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct AttemptIdentity {
    run_id: String,
    step_id: String,
    attempt: u32,
    mission_id: String,
    task_id: String,
    workspace: String,
    workflow_plan_digest: String,
}

impl AttemptIdentity {
    fn observed(attempt: &PrivateMissionAttempt<'_, '_>) -> Result<Self, Box<dyn Error>> {
        let (run_id, step_id, number) = attempt.identity();
        let (mission_id, task_id) = attempt.mission_task();
        let run = attempt.run();
        if run.runtime_provider != "personal.codex" {
            return Err(IDENTITY.into());
        }
        Ok(Self {
            run_id: run_id.into(),
            step_id: step_id.into(),
            attempt: number,
            mission_id: mission_id.into(),
            task_id: task_id.into(),
            workspace: run.workspace_ref.clone(),
            workflow_plan_digest: run
                .execution_plan
                .as_ref()
                .ok_or(IDENTITY)?
                .plan_digest
                .clone(),
        })
    }

    fn retained(attempt: &RetainedAttemptHistory) -> Self {
        let (run_id, step_id, number) = attempt.identity();
        let (mission_id, task_id) = attempt.mission_task();
        Self {
            run_id: run_id.into(),
            step_id: step_id.into(),
            attempt: number,
            mission_id: mission_id.into(),
            task_id: task_id.into(),
            workspace: attempt.workspace().into(),
            workflow_plan_digest: attempt.workflow_plan_digest().into(),
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Server {
    id: String,
    http: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    contract: String,
    attempt: AttemptIdentity,
    instance_id: String,
    model: String,
    provider: String,
    executable: PathBuf,
    native_source: Value,
    config_qualification: qualification::Identity,
    disabled_features: std::collections::BTreeSet<String>,
    disabled_servers: Vec<Server>,
}

pub(in crate::runtime::codex_candidate) struct HostLaunch {
    descriptor: Descriptor,
    directory: crate::mission::NativeAttemptDirectory,
    source: NativeSource,
    qualification: qualification::Verified,
    // Pin the immutable descriptor and projected catalog as well as directory
    // ancestry. A subsequent native command re-pins both source images too.
    _files: Vec<File>,
    first: bool,
    started: std::sync::atomic::AtomicBool,
    descriptor_sha256: String,
}

impl HostLaunch {
    pub(in crate::runtime::codex_candidate) fn prepare_first(
        attempt: &PrivateMissionAttempt<'_, '_>,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        // No discovery, allocation or thread/start may precede observation.
        attempt.require_first()?;
        let identity = AttemptIdentity::observed(attempt)?;
        let model = attempt.model()?;
        if !super::super::bounded_id(model) {
            return Err(IDENTITY.into());
        }
        let source = NativeSource::discover(canceled)?;
        let (source, disabled_features) = source.disabled_features(canceled)?;
        attempt.require_first()?;
        let directory = attempt.directory()?;
        let catalog = source.project(model)?;
        let native_source = serde_json::to_value(catalog.provenance())?;
        write_new(&directory.path().join("models.json"), catalog.bytes())?;
        drop(catalog);
        let base = overrides(
            &identity.workspace,
            model,
            None,
            &[],
            &disabled_features,
            &directory.path().join("models.json"),
        )?;
        // No thread is created by this native config-only probe. Provider
        // definitions/credentials remain native-owned and are never copied.
        let (source, config) =
            source.probe_config(Path::new(&identity.workspace), &base, canceled)?;
        let provider = config
            .model_provider
            .as_deref()
            .filter(|id| candidate::safe_provider_id(id))
            .ok_or(IDENTITY)?
            .to_owned();
        let mut servers = Vec::new();
        for (id, server) in &config.mcp_servers {
            if !candidate::safe_mcp_id(id) || server.command.is_some() == server.url.is_some() {
                return Err(IDENTITY.into());
            }
            servers.push(Server {
                id: id.clone(),
                http: server.url.is_some(),
            });
        }
        if servers.len() > 128 {
            return Err(IDENTITY.into());
        }
        let final_overrides = overrides(
            &identity.workspace,
            model,
            Some(&provider),
            &servers,
            &disabled_features,
            &directory.path().join("models.json"),
        )?;
        let (source, qualification) = qualify_source(
            source,
            Path::new(&identity.workspace),
            &final_overrides,
            Some(config),
            canceled,
        )?;
        let descriptor = Descriptor {
            contract: "codex_proposal_host_launch.v4".into(),
            attempt: identity,
            instance_id: format!("host-{:032x}", rand::random::<u128>()),
            model: model.into(),
            provider,
            executable: source.installation.executable.clone(),
            native_source,
            config_qualification: qualification.identity().clone(),
            disabled_features,
            disabled_servers: servers,
        };
        let descriptor_bytes = serde_json::to_vec(&descriptor)?;
        write_new(&directory.path().join("descriptor.json"), &descriptor_bytes)?;
        let files = pin_files(&directory)?;
        Ok(Self {
            descriptor,
            directory,
            source,
            qualification,
            _files: files,
            first: true,
            started: std::sync::atomic::AtomicBool::new(false),
            descriptor_sha256: digest(&descriptor_bytes),
        })
    }

    pub(in crate::runtime::codex_candidate) fn recover(
        attempt: &PrivateMissionAttempt<'_, '_>,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let receipt = attempt.readback().ok_or(IDENTITY)?;
        let identity = AttemptIdentity::observed(attempt)?;
        let directory = attempt.directory()?; // Existing-only: no create or repair.
        Self::recover_attested(identity, attempt.model()?, receipt, directory, canceled)
    }

    /// Mission supplies a sealed historical snapshot, never an execution owner.
    /// Recovery shares the original descriptor/source/config attestation only;
    /// the returned launch is not first and cannot obtain a send permit.
    pub(in crate::runtime::codex_candidate) fn recover_retained(
        attempt: &RetainedAttemptHistory,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::recover_attested(
            AttemptIdentity::retained(attempt),
            attempt.model(),
            attempt.receipt(),
            attempt.directory()?,
            canceled,
        )
    }

    fn recover_attested(
        identity: AttemptIdentity,
        model: &str,
        receipt: &MissionProposalReadback,
        directory: crate::mission::NativeAttemptDirectory,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let files = pin_files(&directory)?;
        let descriptor_bytes = read_bounded(&directory.path().join("descriptor.json"))?;
        let (descriptor, descriptor_sha256) =
            recovered_descriptor(&identity, model, receipt, &descriptor_bytes)?;
        // Never rediscover a newer installation while recovering old work.
        let source = NativeSource::recover_source(
            &descriptor.executable,
            &descriptor.native_source,
            canceled,
        )?;
        let (source, disabled_features) = source.disabled_features(canceled)?;
        if disabled_features != descriptor.disabled_features {
            crate::approval::append_event_log(
                "warn",
                "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=disabled_features",
            );
            return Err(IDENTITY.into());
        }
        let catalog = source.project(&descriptor.model)?;
        if serde_json::to_value(catalog.provenance())? != descriptor.native_source
            || read_bounded(&directory.path().join("models.json"))? != catalog.bytes()
        {
            crate::approval::append_event_log(
                "warn",
                "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=catalog_projection",
            );
            return Err(IDENTITY.into());
        }
        drop(catalog);
        let final_overrides = overrides(
            &descriptor.attempt.workspace,
            &descriptor.model,
            Some(&descriptor.provider),
            &descriptor.disabled_servers,
            &descriptor.disabled_features,
            &directory.path().join("models.json"),
        )
        .map_err(|error| {
            crate::approval::append_event_log(
                "warn",
                "CODEX_PROPOSAL_HOST_IDENTITY_MISMATCH stage=command_attestation reason=recovery_overrides",
            );
            error
        })?;
        let (source, qualification) = qualify_source(
            source,
            Path::new(&descriptor.attempt.workspace),
            &final_overrides,
            None,
            canceled,
        )?;
        if qualification.identity() != &descriptor.config_qualification {
            qualification
                .identity()
                .log_recovery_mismatch(&descriptor.config_qualification);
            return Err(IDENTITY.into());
        }
        Ok(Self {
            descriptor,
            directory,
            source,
            qualification,
            _files: files,
            first: false,
            started: std::sync::atomic::AtomicBool::new(false),
            descriptor_sha256,
        })
    }

    pub(in crate::runtime::codex_candidate) fn descriptor_sha256(&self) -> &str {
        &self.descriptor_sha256
    }

    pub(in crate::runtime::codex_candidate) fn launch(&self) -> AttestedLaunch<'_> {
        AttestedLaunch {
            workspace: &self.descriptor.attempt.workspace,
            instance_id: &self.descriptor.instance_id,
            native_provider: &self.descriptor.provider,
            model: &self.descriptor.model,
        }
    }

    fn command(&self) -> Result<(Command, policy::CommandPolicy), Box<dyn Error>> {
        let d = &self.descriptor;
        let overrides = overrides(
            &d.attempt.workspace,
            &d.model,
            Some(&d.provider),
            &d.disabled_servers,
            &d.disabled_features,
            &self.directory.path().join("models.json"),
        )
        .map_err(|error| {
            crate::approval::append_event_log(
                "warn",
                "CODEX_PROPOSAL_HOST_DIAGNOSTIC stage=command_attestation reason=command_overrides",
            );
            error
        })?;
        let mut command = candidate::policy_command(
            self.source.installation.executable.as_os_str(),
            Path::new(&d.attempt.workspace),
            &overrides,
        );
        // Disable the legacy environment fallback. The native profile can
        // still load environment definitions; the proposal separately asks
        // for and verifies an empty session environment on its own transport.
        command.env("CODEX_EXEC_SERVER_URL", "none");
        command.args(["app-server", "--stdio"]);
        let projected = self.source.project(&d.model).map_err(|error| {
            crate::approval::append_event_log(
                "warn",
                "CODEX_PROPOSAL_HOST_DIAGNOSTIC stage=command_attestation reason=command_catalog",
            );
            error
        })?;
        let policy = policy::CommandPolicy::capture_native(
            &command,
            &d.model,
            &projected,
            &self.qualification,
        )
        .map_err(|error| {
            crate::approval::append_event_log(
                "warn",
                "CODEX_PROPOSAL_HOST_DIAGNOSTIC stage=command_attestation reason=command_policy",
            );
            error
        })?;
        Ok((command, policy))
    }

    pub(in crate::runtime::codex_candidate) fn start_first<'a>(
        &'a self,
        attempt: &PrivateMissionAttempt<'_, '_>,
        timeout: Duration,
    ) -> Result<ProposalThread<'a>, Box<dyn Error>> {
        if !self.first || AttemptIdentity::observed(attempt)? != self.descriptor.attempt {
            return Err(IDENTITY.into());
        }
        attempt.require_first()?;
        if self.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(IDENTITY.into());
        }
        let (mut command, policy) = self.command()?;
        Ok(ProposalThread::prepare_qualified(
            &mut command,
            self.launch(),
            policy,
            Some(&self.descriptor_sha256),
            timeout,
            &|| attempt.require_first().map_err(|_| IDENTITY),
        )?)
    }

    pub(in crate::runtime::codex_candidate) fn readback<'a>(
        &self,
        receipt: &'a MissionProposalReadback,
        timeout: Duration,
    ) -> Result<super::super::super::History<'a>, String> {
        check_binding(&self.descriptor, receipt).map_err(|_| IDENTITY.to_owned())?;
        if receipt.binding.host_descriptor_sha256.as_deref()
            != Some(self.descriptor_sha256.as_str())
        {
            return Err(IDENTITY.into());
        }
        let (mut command, policy) = self.command().map_err(|_| IDENTITY.to_owned())?;
        let deadline = Instant::now().checked_add(timeout).ok_or(IDENTITY)?;
        let remaining = || {
            deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| "CODEX_PROPOSAL_READBACK_DEADLINE".to_owned())
        };
        let notices = std::sync::Arc::new(qualification::Notices::new(Some(&self.qualification)));
        let observer_notices = std::sync::Arc::clone(&notices);
        let mut process = super::super::CodexProcess::start_strict(
            &mut command,
            std::sync::Arc::new(move |event| readback_notification(&observer_notices, &event)),
            remaining()?,
        )?;
        let config =
            policy::read(&process, &self.launch(), &policy, remaining()?).map_err(str::to_owned)?;
        notices.check().map_err(str::to_owned)?;
        // Fingerprint comes from this same process and includes native source.
        super::super::super::require_instance(receipt, &self.descriptor.instance_id, &config)
            .map_err(str::to_owned)?;
        let history = super::super::super::read_history(
            receipt,
            &self.descriptor.instance_id,
            &config,
            |method, params| process.rpc.call_with_timeout(method, params, remaining()?),
        )?;
        notices.check().map_err(str::to_owned)?;
        if !process.is_alive() {
            return Err("CODEX_PROPOSAL_READBACK_DISCONNECTED".into());
        }
        Ok(history)
    }

    /// Optional usage recovery has no session-resume or mutation authority.
    /// This first performs the same exact descriptor/source/config/history
    /// checks as readback, then reads only its official thread/read path.
    pub(in crate::runtime::codex_candidate) fn readback_with_usage<'a>(
        &self,
        receipt: &'a MissionProposalReadback,
        timeout: Duration,
    ) -> Result<super::super::super::recovered_usage::RecoveredReadback<'a>, String> {
        super::super::super::recovered_usage::recover(self.readback(receipt, timeout)?)
    }
}

/// Reject absent/obsolete/tampered host identity before any native probe. Data
/// from a retained attempt cannot replace or migrate the original descriptor.
fn recovered_descriptor(
    identity: &AttemptIdentity,
    model: &str,
    receipt: &MissionProposalReadback,
    bytes: &[u8],
) -> Result<(Descriptor, String), &'static str> {
    let sha256 = digest(bytes);
    if receipt.binding.host_descriptor_sha256.as_deref() != Some(sha256.as_str()) {
        return Err(IDENTITY);
    }
    let descriptor: Descriptor = serde_json::from_slice(bytes).map_err(|_| DESCRIPTOR)?;
    if descriptor.contract != "codex_proposal_host_launch.v4"
        || descriptor.attempt != *identity
        || descriptor.model != model
    {
        return Err(IDENTITY);
    }
    check_binding(&descriptor, receipt)?;
    Ok((descriptor, sha256))
}

fn readback_notification(notices: &qualification::Notices, event: &Value) -> Result<(), String> {
    if serde_json::to_vec(event)
        .map_err(|_| super::super::EVENT)?
        .len()
        > super::super::MAX_FRAME_BYTES
    {
        return Err(super::super::EVENT.into());
    }
    if notices.observe(event)? {
        Ok(())
    } else {
        // In particular, restored thread/tokenUsage/updated is not accepted.
        // Upstream may attribute a cached counter to a fallback turn.
        Err("CODEX_PROPOSAL_UNEXPECTED_NOTIFICATION".into())
    }
}

#[cfg(test)]
#[test]
fn recovered_readback_does_not_accept_usage_or_unknown_notifications() {
    for method in [
        "thread/tokenUsage/updated",
        "future/event",
        "turn/completed",
    ] {
        let notices = qualification::Notices::new(None);
        assert!(
            readback_notification(&notices, &serde_json::json!({"method":method,"params":{}}))
                .is_err()
        );
    }
    let notices = qualification::Notices::new(None);
    assert!(readback_notification(
        &notices,
        &serde_json::json!({"method":"remoteControl/status/changed","params":{}})
    )
    .is_ok());
}

fn qualify_source(
    source: NativeSource,
    workspace: &Path,
    overrides: &[String],
    first: Option<candidate::ProbedConfig>,
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
) -> Result<(NativeSource, qualification::Verified), Box<dyn Error>> {
    let (source, a) = match first {
        Some(probe) => (source, probe),
        None => source.probe_config(workspace, overrides, canceled)?,
    };
    let (source, b) = source.probe_config(workspace, overrides, canceled)?;
    let (source, c) = source.probe_config(workspace, overrides, canceled)?;
    let qualification = qualification::Verified::attest(
        &[&a, &b, &c],
        &source.version,
        &source.installation.executable_sha256,
    )?;
    Ok((source, qualification))
}

fn check_binding(d: &Descriptor, receipt: &MissionProposalReadback) -> Result<(), &'static str> {
    let b = &receipt.binding;
    let a = &d.attempt;
    if b.provider != "personal.codex"
        || b.run_id != a.run_id
        || b.step_id != a.step_id
        || b.attempt != a.attempt
        || b.mission_id != a.mission_id
        || b.workspace_ref != a.workspace
        || b.workflow_plan_digest != a.workflow_plan_digest
        || b.instance_id != d.instance_id
        || b.model != d.model
        || b.native_provider_id != d.provider
    {
        return Err(IDENTITY);
    }
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_CATALOG as u64 {
        return Err(DESCRIPTOR.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CATALOG as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CATALOG {
        return Err(DESCRIPTOR.into());
    }
    Ok(bytes)
}

fn pin_files(
    directory: &crate::mission::NativeAttemptDirectory,
) -> Result<Vec<File>, Box<dyn Error>> {
    let mut files =
        policy::pin_catalog(&directory.path().join("descriptor.json")).ok_or(DESCRIPTOR)?;
    files.extend(policy::pin_catalog(&directory.path().join("models.json")).ok_or(DESCRIPTOR)?);
    Ok(files)
}

fn overrides(
    workspace: &str,
    model: &str,
    provider: Option<&str>,
    servers: &[Server],
    disabled_features: &std::collections::BTreeSet<String>,
    catalog: &Path,
) -> Result<Vec<String>, Box<dyn Error>> {
    let quote = |s: &str| serde_json::to_string(s).expect("string serialization");
    if !super::super::bounded_id(model)
        || !catalog.is_absolute()
        || workspace.len() > 32768
        || candidate::REQUIRED_DISABLED
            .iter()
            .any(|key| !disabled_features.contains(*key))
        || !disabled_features.contains("executor_capability_discovery_v2")
        || disabled_features.iter().any(|key| {
            !candidate::REQUIRED_DISABLED.contains(&key.as_str())
                && !candidate::OPTIONAL_DISABLED.contains(&key.as_str())
        })
    {
        return Err(IDENTITY.into());
    }
    let mut values = vec![
        format!("model={}", quote(model)),
        "approval_policy=\"never\"".into(),
        "sandbox_mode=\"read-only\"".into(),
        "sandbox_workspace_write.network_access=false".into(),
        "sandbox_workspace_write.writable_roots=[]".into(),
        "sandbox_workspace_write.exclude_tmpdir_env_var=true".into(),
        "sandbox_workspace_write.exclude_slash_tmp=true".into(),
        "apps._default.enabled=false".into(),
        "plugins._default.enabled=false".into(),
        "skills.include_instructions=false".into(),
        "skills.bundled.enabled=false".into(),
        "cloud.skills.enabled=false".into(),
        "web_search=\"disabled\"".into(),
        "notify=[]".into(),
        "project_doc_max_bytes=0".into(),
        "allow_login_shell=false".into(),
        "windows.sandbox=\"unelevated\"".into(),
        "shell_environment_policy.inherit=\"core\"".into(),
        "shell_environment_policy.ignore_default_excludes=false".into(),
        "shell_environment_policy.experimental_use_profile=false".into(),
        format!(
            "projects={{{}={{trust_level=\"untrusted\"}}}}",
            quote(workspace)
        ),
        format!("model_catalog_json={}", serde_json::to_string(catalog)?),
    ];
    values.extend(
        disabled_features
            .iter()
            .filter(|key| key.as_str() != "code_mode_host")
            .map(|key| format!("features.{key}=false")),
    );
    values.extend(
        [
            "features.code_mode_host=true",
            // The native shortcut is conditional on installed extensions and
            // is not a no-skills boundary. Enforce the actual sources instead.
            "features.skip_host_skill_discovery=false",
            "features.shell_tool=false",
            "features.unified_exec=true",
        ]
        .map(str::to_owned),
    );
    values.extend(
        candidate::DISABLED_TOOL_SETTINGS
            .iter()
            .map(|key| format!("{key}=false")),
    );
    if let Some(provider) = provider {
        if !candidate::safe_provider_id(provider) {
            return Err(IDENTITY.into());
        }
        values.push(format!("model_provider={}", quote(provider)));
        values.push(format!(
            "model_providers={{{}={{{}}}}}",
            quote(provider),
            policy::PROVIDER_OVERRIDES.join(",")
        ));
    }
    if servers.len() > 128 {
        return Err(IDENTITY.into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for server in servers {
        if !candidate::safe_mcp_id(&server.id) || !seen.insert(&server.id) {
            return Err(IDENTITY.into());
        }
        values.push(format!("mcp_servers.{}.enabled=false", server.id));
        values.push(if server.http {
            format!(
                "mcp_servers.{}.url=\"http://127.0.0.1:0/himind-disabled-mcp\"",
                server.id
            )
        } else {
            format!("mcp_servers.{}.command=\"himind-disabled-mcp\"", server.id)
        });
    }
    Ok(values)
}

#[cfg(test)]
mod tests;
