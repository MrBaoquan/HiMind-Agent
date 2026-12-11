//! Passive installation facts and an explicit initialize-only observation.
//! Configuration refresh does not launch commands. The separate bounded probe
//! does not create sessions, authenticate, prompt or install packages.
use super::{
    profile_for, profile_permission_policy, resolve_executable, AcpAttribution, AcpProcess,
    AcpProfile, AcpSessionPlan, AcpSessionPurpose, AcpTrace, AcpTraceMode, PermissionPolicy,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Explicit action only. Listing settings keeps using the passive report.
/// This observes the configured adapter's initialize response, not a native
/// CLI version, logged-in user, successful model call or future session binding.
pub(crate) fn probe(provider: &str) -> Result<Value, String> {
    let profile = profile_for(provider).map_err(|_| "ACP_PROFILE_UNAVAILABLE")?;
    if provider == super::managed::OPENCODE_PROVIDER {
        if let Ok(installation) =
            super::managed::Installation::discover(super::managed::Backend::OpenCode)
        {
            let resolved = installation.workflow_profile()?;
            let mut report = probe_selected_profile(provider, &resolved)?;
            report["configured_executable"] = json!(profile.executable);
            report["followed_desktop_installation"] = json!(installation.uses_desktop_fallback());
            return Ok(report);
        }
    }
    if provider == super::managed::ANTIGRAVITY_PROVIDER {
        let installation =
            super::managed::Installation::discover(super::managed::Backend::Antigravity)?;
        return probe_selected_profile(provider, &installation.workflow_profile()?);
    }
    probe_selected_profile(provider, &profile)
}

pub(super) fn probe_selected_profile(
    provider: &str,
    profile: &AcpProfile,
) -> Result<Value, String> {
    let workspace = crate::store::paths::agent_home().join("acp/installation-workspace.cache");
    std::fs::create_dir_all(&workspace).map_err(|_| "ACP_PROBE_WORKSPACE_UNAVAILABLE")?;
    Ok(probe_profile(
        provider,
        profile,
        &workspace,
        Duration::from_secs(15),
    ))
}

fn probe_profile(
    provider: &str,
    profile: &AcpProfile,
    workspace: &Path,
    timeout: Duration,
) -> Value {
    let executable = resolve_executable(&profile.executable).ok();
    let valid = profile_permission_policy(profile).is_ok();
    let mut value = report(provider, profile, executable.as_deref(), valid);
    value["readiness_scope"] = json!("initialize_only");
    value["launch"] = Value::Null;
    value["initialization"] = Value::Null;
    value["network_isolated"] = json!(false);
    let skip = |value: &mut Value, reason| {
        value["checks"]["process"] = json!({"status":"not_started","reason":reason});
    };
    if !valid {
        skip(&mut value, "configuration_invalid");
        return value;
    }
    let Some(path) = value["resolved_executable"].as_str().map(PathBuf::from) else {
        skip(&mut value, "executable_not_resolved");
        return value;
    };
    // Freeze the path we just resolved. Do not repeat a PATH search and silently
    // run a different binary if configuration changes during this observation.
    let mut frozen = profile.clone();
    frozen.executable = path.to_string_lossy().into_owned();
    let plan = AcpSessionPlan {
        runtime_instance_id: None,
        workspace: workspace.to_path_buf(),
        prompt: String::new(),
        policy: PermissionPolicy::Deny,
        attribution: AcpAttribution {
            provider: provider.into(),
            run_id: "installation".into(),
        },
        mcp: None,
        requested_model: None,
        native_access: None,
        prepared_opencode_session: None,
        purpose: AcpSessionPurpose::Installation,
        workflow_executor: None,
    };
    let mut process = match AcpProcess::spawn(
        &frozen,
        plan,
        AcpTrace {
            mode: AcpTraceMode::Off,
            path: PathBuf::new(),
        },
    ) {
        Ok(process) => process,
        Err(_) => {
            value["checks"]["process"] = json!({"status":"failed","reason":"process_spawn_failed"});
            return value;
        }
    };
    value["launch"] = process.launch.clone();
    value["checks"]["process"] = json!({"status":"started","reason":"owned_process_spawned"});
    let result = process.drive(timeout, &mut || Ok(false));
    let observation = process
        .shared
        .initialization
        .lock()
        .ok()
        .and_then(|v| v.clone());
    let reason = match &result {
        Ok(_) => "initialize_accepted",
        Err(error) if error.to_string().contains("timed out") => "initialize_timeout",
        Err(_)
            if observation
                .as_ref()
                .is_some_and(|v| v["protocol_version"] != 1) =>
        {
            "unsupported_protocol_version"
        }
        Err(_) => "initialize_failed",
    };
    // Finish the exact owned tree even after timeout/EOF; do not retain a live
    // diagnostic session. Raw stderr and configured args/env stay private.
    value["checks"]["cleanup"] = match process.finish() {
        Ok(_) => json!({"status":"finished","reason":"owned_transport_finished"}),
        Err(_) => json!({"status":"failed","reason":"owned_transport_finish_failed"}),
    };
    value["checks"]["protocol"] = json!({
        "status": if result.is_ok() { "passed" } else { "failed" }, "reason": reason,
    });
    if let Some(observation) = observation {
        let name = observation["agent_name"]
            .as_str()
            .filter(|name| !name.trim().is_empty());
        let version = observation["agent_version"]
            .as_str()
            .filter(|version| !version.trim().is_empty());
        value["checks"]["adapter"] = json!({
            "status": if name.is_some() { "reported" } else { "not_reported" },
            "reason": if name.is_some() { "initialize_agent_info" } else { "initialize_omitted_agent_info" },
        });
        value["detected_version"] = json!(version);
        value["detected_version_source"] = json!(version.map(|_| "acp_initialize"));
        value["initialization"] = observation;
    }
    value["checked_at"] = json!(chrono::Utc::now().to_rfc3339());
    value
}

pub(super) fn report(
    provider: &str,
    profile: &AcpProfile,
    executable: Option<&Path>,
    policy_valid: bool,
) -> Value {
    // process::resolve_executable accepts explicit relative paths for legacy
    // profiles. Diagnostics show the actual absolute file, not the input token.
    // A missing/raced file remains unknown; never fall back to another program.
    let resolved = executable
        .and_then(|path| path.canonicalize().ok())
        .filter(|path| path.is_absolute() && path.is_file());
    let executable_kind = resolved.as_deref().map(executable_kind);
    let not_probed = |reason| json!({"status":"not_probed","reason":reason});
    json!({
        "schema_version": "runtime_installation.v1",
        "provider_id": provider,
        "instance_id": provider,
        "execution_type": "acp",
        "configuration_source": profile.source,
        "configured_executable": profile.executable,
        "resolved_executable": resolved,
        "executable_kind": executable_kind,
        "configured_version": profile.version.trim(),
        "detected_version": null,
        "detected_version_source": null,
        "checked_at": chrono::Utc::now().to_rfc3339(),
        "readiness_scope": "configuration_only",
        "checks": {
            "configuration": {
                "status": if policy_valid { "passed" } else { "failed" },
                "reason": if policy_valid { "permission_policy_valid" } else { "permission_policy_invalid" },
            },
            "executable": {
                "status": if resolved.is_some() { "found" } else { "unavailable" },
                "reason": if resolved.is_some() { "absolute_file_resolved" } else { "executable_not_resolved" },
            },
            "process": not_probed("configuration_refresh_does_not_launch_commands"),
            "adapter": not_probed("launcher_presence_does_not_verify_adapter"),
            "authentication": not_probed("no_authentication_observation"),
            "protocol": not_probed("no_acp_initialize_observation"),
            "inference": not_probed("no_prompt_sent"),
        },
    })
}

fn executable_kind(path: &Path) -> &'static str {
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        stem.as_str(),
        "node" | "npx" | "npm" | "python" | "python3" | "uv" | "bun" | "deno"
    ) {
        "bootstrap"
    } else if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["cmd", "bat", "ps1", "sh"]
                .iter()
                .any(|script| extension.eq_ignore_ascii_case(script))
        })
    {
        "launcher_script"
    } else {
        "program"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> AcpProfile {
        AcpProfile {
            executable: "node".into(),
            args: vec!["adapter.js".into(), "sensitive-argument".into()],
            env: std::collections::BTreeMap::from([(
                "TEST_PRIVATE_VALUE".into(),
                "sensitive-environment".into(),
            )]),
            version: " configured-adapter-version ".into(),
            permission_policy: "deny".into(),
            source: "profile".into(),
        }
    }

    #[test]
    fn configured_version_is_never_a_detected_version() {
        let value = report("acp.example", &profile(), None, true);
        assert_eq!(value["configured_version"], "configured-adapter-version");
        assert!(value["detected_version"].is_null());
        assert!(value["detected_version_source"].is_null());
        assert_eq!(value["readiness_scope"], "configuration_only");
    }

    #[test]
    fn discovered_program_does_not_prove_launch_auth_protocol_or_inference() {
        let executable = std::env::current_exe().unwrap();
        let value = report("acp.example", &profile(), Some(&executable), true);
        assert_eq!(value["checks"]["executable"]["status"], "found");
        assert_eq!(value["checks"]["configuration"]["status"], "passed");
        for stage in [
            "process",
            "adapter",
            "authentication",
            "protocol",
            "inference",
        ] {
            assert_eq!(value["checks"][stage]["status"], "not_probed");
            assert!(!value["checks"][stage]["reason"]
                .as_str()
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn missing_program_keeps_each_unobserved_stage_unknown() {
        let value = report("acp.example", &profile(), None, true);
        assert_eq!(value["checks"]["executable"]["status"], "unavailable");
        assert!(value["resolved_executable"].is_null());
        assert_eq!(value["checks"]["authentication"]["status"], "not_probed");
    }

    #[test]
    fn executable_path_is_canonical_absolute_and_input_is_preserved() {
        let executable = std::env::current_exe().unwrap();
        let value = report("acp.example", &profile(), Some(&executable), true);
        let observed = value["resolved_executable"].as_str().unwrap();
        assert!(Path::new(observed).is_absolute());
        assert_eq!(Path::new(observed), executable.canonicalize().unwrap());
        assert_eq!(value["configured_executable"], "node");
    }

    #[test]
    fn bootstrap_and_launcher_presence_are_distinct_from_adapter() {
        assert_eq!(executable_kind(Path::new("node.exe")), "bootstrap");
        assert_eq!(executable_kind(Path::new("NPX.CMD")), "bootstrap");
        assert_eq!(executable_kind(Path::new("adapter.cmd")), "launcher_script");
        assert_eq!(executable_kind(Path::new("opencode.exe")), "program");
    }

    #[test]
    fn configuration_failure_does_not_invent_an_authentication_failure() {
        let value = report("acp.example", &profile(), None, false);
        assert_eq!(value["checks"]["configuration"]["status"], "failed");
        assert_eq!(
            value["checks"]["configuration"]["reason"],
            "permission_policy_invalid"
        );
        assert_eq!(value["checks"]["authentication"]["status"], "not_probed");
    }

    #[test]
    fn passive_report_omits_arguments_and_environment_and_dates_its_observation() {
        let value = report("acp.example", &profile(), None, true);
        let serialized = serde_json::to_string(&value).unwrap();
        assert!(!serialized.contains("sensitive-argument"));
        assert!(!serialized.contains("sensitive-environment"));
        assert!(!serialized.contains("TEST_PRIVATE_VALUE"));
        assert!(
            chrono::DateTime::parse_from_rfc3339(value["checked_at"].as_str().unwrap()).is_ok()
        );
        assert_eq!(value["instance_id"], "acp.example");
        assert_eq!(value["configuration_source"], "profile");
    }

    struct Peer {
        root: PathBuf,
        profile: AcpProfile,
    }

    impl Peer {
        fn new(case: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "acp-installation-{}-{}-{}-space 目录",
                std::process::id(),
                super::super::unix_millis(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ));
            std::fs::create_dir_all(&root).unwrap();
            let script = root.join("peer.mjs");
            std::fs::write(&script, r#"import fs from 'node:fs';
import readline from 'node:readline';
import {spawn} from 'node:child_process';
fs.writeFileSync('started.json',JSON.stringify({pid:process.pid,offline:process.env.npm_config_offline??null}));
for await(const line of readline.createInterface({input:process.stdin})) {
 const r=JSON.parse(line);if(!r.method)continue;
 fs.appendFileSync('methods.jsonl',JSON.stringify({method:r.method,params:r.params})+'\n');
 if(r.method!=='initialize')process.exit(21);
 const kind=process.argv[2];
 if(kind==='timeout'){setInterval(()=>{},1000);continue;}
 if(kind==='child') {const child=spawn(process.execPath,['-e','setInterval(()=>{},1000)'],{stdio:'inherit'});fs.writeFileSync('child-pid',String(child.pid));}
 if(kind==='error'){process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:r.id,error:{code:-32000,message:'PRIVATE_REMOTE_ERROR'}})+'\n');continue;}
 const result={protocolVersion:kind==='unsupported'?2:1,authMethods:[{id:'login',name:'Example login'}]};
 if(kind!=='no-info')result.agentInfo={name:'Synthetic adapter',version:'9.8.7'};
 process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:r.id,result})+'\n');
}
"#).unwrap();
            let profile = AcpProfile {
                executable: "node".into(),
                args: vec![script.to_string_lossy().into_owned(), case.into()],
                env: Default::default(),
                version: "user-configured-version".into(),
                permission_policy: "allow_once".into(),
                source: "synthetic-peer".into(),
            };
            Self { root, profile }
        }

        fn probe(&self, timeout: Duration) -> Value {
            probe_profile("acp.synthetic", &self.profile, &self.root, timeout)
        }

        fn assert_initialize_only(&self) {
            let raw = std::fs::read_to_string(self.root.join("methods.jsonl")).unwrap();
            let methods: Vec<Value> = raw
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(methods.len(), 1, "{raw}");
            assert_eq!(methods[0]["method"], "initialize");
            assert!(methods[0]["params"].get("mcpServers").is_none());
        }
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[cfg(windows)]
    fn assert_exited(pid: u32) {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, WaitForSingleObject},
        };
        let handle = unsafe { OpenProcess(0x0010_0000, 0, pid) };
        if !handle.is_null() {
            let status = unsafe { WaitForSingleObject(handle, 1000) };
            unsafe {
                CloseHandle(handle);
            }
            assert_eq!(status, 0, "probe leaked process {pid}");
        }
    }

    #[test]
    fn explicit_probe_only_initializes_and_reports_actual_adapter_not_authentication() {
        let peer = Peer::new("normal");
        let value = peer.probe(Duration::from_secs(5));
        peer.assert_initialize_only();
        assert_eq!(value["checks"]["process"]["status"], "started");
        assert_eq!(value["checks"]["protocol"]["status"], "passed");
        assert_eq!(value["checks"]["adapter"]["status"], "reported");
        assert_eq!(value["initialization"]["agent_name"], "Synthetic adapter");
        assert_eq!(value["detected_version"], "9.8.7");
        assert_eq!(value["detected_version_source"], "acp_initialize");
        assert_eq!(value["configured_version"], "user-configured-version");
        assert_eq!(value["readiness_scope"], "initialize_only");
        assert_eq!(value["launch"]["executable"], value["resolved_executable"]);
        assert_eq!(
            value["launch"]["executable_hash_scope"],
            "launcher_file_only"
        );
        assert_eq!(
            value["launch"]["executable_sha256"].as_str().unwrap().len(),
            64
        );
        assert!(chrono::DateTime::parse_from_rfc3339(
            value["launch"]["started_at"].as_str().unwrap()
        )
        .is_ok());
        assert_eq!(value["checks"]["authentication"]["status"], "not_probed");
        assert_eq!(value["checks"]["inference"]["status"], "not_probed");
        assert!(!value.to_string().contains("authMethods"));
        #[cfg(windows)]
        assert_exited(value["launch"]["pid"].as_u64().unwrap() as u32);
    }

    #[test]
    fn initialize_without_agent_info_does_not_reuse_configured_version() {
        let peer = Peer::new("no-info");
        let value = peer.probe(Duration::from_secs(5));
        peer.assert_initialize_only();
        assert_eq!(value["checks"]["protocol"]["status"], "passed");
        assert_eq!(value["checks"]["adapter"]["status"], "not_reported");
        assert!(value["detected_version"].is_null());
        assert!(value["detected_version_source"].is_null());
    }

    #[test]
    fn initialize_timeout_is_bounded_and_reaps_the_owned_process() {
        let peer = Peer::new("timeout");
        let started = std::time::Instant::now();
        let value = peer.probe(Duration::from_millis(800));
        // The initialize timeout is only part of the bound: the probe also
        // spends its cancel grace period, the graceful-exit window and Windows
        // process-tree termination. Measured 5.7-6.0 s on Windows, so a 6 s
        // assertion had no headroom under load. 8 s still proves the probe is
        // bounded, and the checks below still prove the owned process was reaped.
        assert!(started.elapsed() < Duration::from_secs(8));
        peer.assert_initialize_only();
        assert_eq!(value["checks"]["protocol"]["reason"], "initialize_timeout");
        assert_eq!(value["checks"]["authentication"]["status"], "not_probed");
        assert_eq!(value["checks"]["cleanup"]["status"], "finished");
        #[cfg(windows)]
        assert_exited(value["launch"]["pid"].as_u64().unwrap() as u32);
    }

    #[test]
    fn unsupported_initialize_and_remote_error_remain_failed_without_raw_error_leak() {
        for (case, reason) in [
            ("unsupported", "unsupported_protocol_version"),
            ("error", "initialize_failed"),
        ] {
            let peer = Peer::new(case);
            let value = peer.probe(Duration::from_secs(5));
            peer.assert_initialize_only();
            assert_eq!(value["checks"]["protocol"]["status"], "failed");
            assert_eq!(value["checks"]["protocol"]["reason"], reason);
            assert_eq!(value["checks"]["authentication"]["status"], "not_probed");
            assert!(!value.to_string().contains("PRIVATE_REMOTE_ERROR"));
        }
    }

    #[test]
    fn invalid_configuration_and_missing_executable_never_spawn_a_peer() {
        let mut peer = Peer::new("normal");
        peer.profile.permission_policy = "invalid".into();
        let value = peer.probe(Duration::from_secs(1));
        assert_eq!(
            value["checks"]["process"]["reason"],
            "configuration_invalid"
        );
        peer.profile.permission_policy = "deny".into();
        peer.profile.executable = peer.root.join("missing.exe").to_string_lossy().into_owned();
        let value = peer.probe(Duration::from_secs(1));
        assert_eq!(
            value["checks"]["process"]["reason"],
            "executable_not_resolved"
        );
        assert!(!peer.root.join("started.json").exists());
        assert!(value["launch"].is_null());
    }

    #[test]
    fn spawn_failure_is_distinct_from_an_unobserved_protocol() {
        let mut peer = Peer::new("normal");
        let invalid = peer.root.join("invalid.exe");
        std::fs::write(&invalid, "not an executable").unwrap();
        peer.profile.executable = invalid.to_string_lossy().into_owned();
        let value = peer.probe(Duration::from_secs(1));
        assert_eq!(value["checks"]["executable"]["status"], "found");
        assert_eq!(value["checks"]["process"]["reason"], "process_spawn_failed");
        assert_eq!(value["checks"]["protocol"]["status"], "not_probed");
        assert!(value["initialization"].is_null());
    }

    #[cfg(windows)]
    #[test]
    fn initialized_peer_and_inherited_pipe_descendant_are_both_reaped() {
        let peer = Peer::new("child");
        let started = std::time::Instant::now();
        let value = peer.probe(Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(8));
        peer.assert_initialize_only();
        assert_eq!(value["checks"]["protocol"]["status"], "passed");
        assert_exited(value["launch"]["pid"].as_u64().unwrap() as u32);
        let pid = std::fs::read_to_string(peer.root.join("child-pid"))
            .unwrap()
            .parse()
            .unwrap();
        assert_exited(pid);
    }

    #[cfg(windows)]
    #[test]
    fn discovery_bootstrap_receives_offline_policy_without_a_package_install() {
        let mut peer = Peer::new("normal");
        // A synthetic npx shim delegates directly to the Node fixture; no real
        // package manager or registry is invoked by this regression test.
        let node = resolve_executable("node").unwrap();
        let shim = peer.root.join("npx.cmd");
        std::fs::write(&shim, format!("@echo off\r\n\"{}\" %*\r\n", node.display())).unwrap();
        peer.profile.executable = shim.to_string_lossy().into_owned();
        let value = peer.probe(Duration::from_secs(5));
        peer.assert_initialize_only();
        assert_eq!(value["checks"]["protocol"]["status"], "passed");
        let started: Value =
            serde_json::from_slice(&std::fs::read(peer.root.join("started.json")).unwrap())
                .unwrap();
        assert_eq!(started["offline"], "true");
    }
}
