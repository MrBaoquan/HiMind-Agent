//! Bounded, prompt-free ACP discovery for the shared Mission assignment directory.
use super::*;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub(crate) struct SessionCatalog {
    pub current_model: String,
    pub models: Vec<String>,
}

type Cached = (Instant, Result<SessionCatalog, String>);
static CACHE: OnceLock<Mutex<BTreeMap<String, Cached>>> = OnceLock::new();

pub(crate) fn session_catalog(
    provider: &str,
    workspace: Option<&str>,
) -> Result<SessionCatalog, String> {
    session_catalog_for_instance(provider, None, workspace)
}

pub(crate) fn session_catalog_for_instance(
    provider: &str,
    runtime_instance_id: Option<&str>,
    workspace: Option<&str>,
) -> Result<SessionCatalog, String> {
    // Reject a foreign selection before creating even a discovery workspace.
    let profile = if provider == deepseek_harness::PROVIDER {
        managed::selected_instance(managed::Backend::Harness, runtime_instance_id)?;
        None
    } else {
        Some(selected_profile(provider, runtime_instance_id)?)
    };
    let workspace = match workspace.filter(|value| !value.trim().is_empty()) {
        Some(workspace) => {
            process::canonical_workspace(workspace).map_err(|error| error.to_string())?
        }
        None => {
            // A disposable discovery workspace must not become backed-up state.
            let root = crate::store::paths::agent_home().join("acp/catalog-workspace.cache");
            fs::create_dir_all(&root).map_err(|error| error.to_string())?;
            root
        }
    };
    let launch = match profile {
        Some(profile) => workflow_launch::Launch::from_profile(profile, &workspace, true)?,
        None => prepare_launch(provider, runtime_instance_id, &workspace)?,
    };
    // Managed native commands are not profiles. Their safe frozen binding binds
    // the content-addressed overlay and launcher without serializing args/env.
    let fingerprint = launch_cache_key(provider, runtime_instance_id, &workspace, &launch)?;
    let cache = CACHE.get_or_init(Default::default);
    if let Some((_, result)) = cache
        .lock()
        .map_err(|_| "ACP catalog cache unavailable")?
        .get(&fingerprint)
        .filter(|(time, _)| time.elapsed() < Duration::from_secs(60))
    {
        return result.clone();
    }
    let result = discover(launch, provider, runtime_instance_id, workspace);
    let mut entries = cache.lock().map_err(|_| "ACP catalog cache unavailable")?;
    entries.retain(|_, (time, _)| time.elapsed() < Duration::from_secs(60));
    entries.insert(fingerprint, (Instant::now(), result.clone()));
    result
}

fn prepare_launch(
    provider: &str,
    instance: Option<&str>,
    workspace: &Path,
) -> Result<workflow_launch::Launch, String> {
    if provider == deepseek_harness::PROVIDER {
        return workflow_launch::Launch::for_workflow(
            provider,
            instance,
            workspace,
            Some(workflow_access::Access::Harness(
                managed::ExecutionAccess::ReadOnly,
            )),
        );
    }
    workflow_launch::Launch::from_profile(selected_profile(provider, instance)?, workspace, true)
}

fn launch_cache_key(
    provider: &str,
    instance: Option<&str>,
    workspace: &Path,
    launch: &workflow_launch::Launch,
) -> Result<String, String> {
    match launch {
        workflow_launch::Launch::Profile { profile, .. } => {
            cache_key(provider, instance, workspace, profile)
        }
        workflow_launch::Launch::Managed(launch) => {
            managed_cache_key(provider, instance, workspace, &launch.binding)
        }
    }
}

fn managed_cache_key(
    provider: &str,
    instance: Option<&str>,
    workspace: &Path,
    binding: &crate::store::local_runs::session_executor::SessionExecutorBinding,
) -> Result<String, String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(
                "managed_native_catalog.v1",
                provider,
                instance,
                workspace,
                &binding.instance,
                &binding.version.configured,
            ))
            .map_err(|_| "ACP_CATALOG_IDENTITY_INVALID")?
        )
    ))
}

fn selected_profile(provider: &str, instance: Option<&str>) -> Result<AcpProfile, String> {
    if let Some(instance) = instance {
        if matches!(
            provider,
            managed::OPENCODE_PROVIDER | managed::ANTIGRAVITY_PROVIDER
        ) {
            let backend = managed::Backend::for_provider(provider)
                .ok_or("WORKFLOW_EXECUTOR_INSTANCE_UNSUPPORTED")?;
            return managed::Installation::discover_instance(backend, Some(instance))?
                .workflow_profile();
        }
        if instance != provider {
            return Err("WORKFLOW_EXECUTOR_INSTANCE_UNSUPPORTED".into());
        }
    }
    if provider == managed::ANTIGRAVITY_PROVIDER {
        return managed::Installation::discover(managed::Backend::Antigravity)?.workflow_profile();
    }
    profile_for(provider).map_err(|error| error.to_string())
}

fn cache_key(
    provider: &str,
    instance: Option<&str>,
    workspace: &Path,
    profile: &AcpProfile,
) -> Result<String, String> {
    // Structured identity prevents delimiter collisions. None retains the legacy
    // default route; a selected configuration is never satisfied by that cache.
    Ok(format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(provider, instance, workspace, profile))
                .map_err(|error| error.to_string())?
        )
    ))
}

fn discover(
    launch: workflow_launch::Launch,
    provider: &str,
    runtime_instance_id: Option<&str>,
    workspace: PathBuf,
) -> Result<SessionCatalog, String> {
    let plan = AcpSessionPlan {
        runtime_instance_id: runtime_instance_id.map(str::to_owned),
        workspace,
        prompt: String::new(),
        policy: PermissionPolicy::Deny,
        attribution: AcpAttribution {
            provider: provider.into(),
            run_id: "catalog".into(),
        },
        mcp: None,
        requested_model: None,
        native_access: (provider == deepseek_harness::PROVIDER).then_some(
            workflow_access::Access::Harness(managed::ExecutionAccess::ReadOnly),
        ),
        prepared_opencode_session: None,
        purpose: AcpSessionPurpose::Catalog,
        workflow_executor: None,
    };
    let mut process = AcpProcess::spawn_prepared(
        launch,
        plan,
        AcpTrace {
            mode: AcpTraceMode::Off,
            path: PathBuf::new(),
        },
        None,
    )
    .map_err(|error| error.to_string())?;
    let outcome = match process.drive(Duration::from_secs(20), &mut || Ok(false)) {
        Ok(outcome) => outcome,
        Err(error) => {
            let failure = session_failure(process, &error.to_string());
            if failure.contains("ENOTCACHED") {
                return Err("ACP 适配器尚未安装或未缓存，请先在执行器设置中完成接入；目录探测不会自动下载软件。".into());
            }
            return Err(failure);
        }
    };
    process.finish().map_err(|error| error.to_string())?;
    Ok(SessionCatalog {
        current_model: outcome.model,
        models: outcome.model_choices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_catalog_cache_uses_frozen_safe_identity_without_observation_time() {
        let workspace = std::env::temp_dir();
        let installation = managed::Installation::protocol_fixture(
            managed::Backend::Harness,
            std::env::current_exe().unwrap(),
            vec!["synthetic-private-argument".into()],
        );
        let launch = managed::binding::Launch::prepare(
            &installation,
            &workspace,
            managed::ExecutionAccess::ReadOnly,
        )
        .unwrap();
        let binding = launch.binding;
        let provider = deepseek_harness::PROVIDER;
        let key = managed_cache_key(provider, Some(provider), &workspace, &binding).unwrap();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|value| value.is_ascii_hexdigit()));
        let mut observed = binding.clone();
        observed.observed_at = "another observation".into();
        observed.version.reported_name = Some("not part of prepared launch".into());
        assert_eq!(
            key,
            managed_cache_key(provider, Some(provider), &workspace, &observed).unwrap()
        );
        for field in [
            "provider",
            "instance",
            "workspace",
            "configuration",
            "launcher",
            "source",
            "version",
        ] {
            let mut changed = binding.clone();
            match field {
                "configuration" => changed.instance.configuration_sha256 = "a".repeat(64),
                "launcher" => changed.instance.executable_sha256 = "b".repeat(64),
                "source" => changed.instance.configuration_source.push_str("changed"),
                "version" => changed.version.configured = Some("configured change".into()),
                _ => {}
            }
            assert_ne!(
                key,
                managed_cache_key(
                    if field == "provider" {
                        "acp.other"
                    } else {
                        provider
                    },
                    if field == "instance" {
                        None
                    } else {
                        Some(provider)
                    },
                    if field == "workspace" {
                        Path::new("another-workspace")
                    } else {
                        &workspace
                    },
                    &changed,
                )
                .unwrap(),
                "{field}"
            );
        }
    }

    #[test]
    fn managed_catalog_rejects_a_foreign_instance_without_profile_fallback() {
        let error = prepare_launch(
            deepseek_harness::PROVIDER,
            Some("acp.foreign"),
            Path::new("not-created"),
        )
        .err()
        .expect("A foreign instance must fail before discovery");
        assert_eq!(error, "SESSION_EXECUTOR_INSTANCE_UNSUPPORTED");
    }

    #[test]
    #[cfg(windows)]
    fn managed_catalog_real_transport_is_readonly_prompt_free_and_closes_owned_session() {
        let _lock = crate::store::paths::test_env_lock();
        let environment = process::codex_test_support::Environment::new();
        for scenario in ["good", "wrong-peer", "missing-capability", "close-error"] {
            let workspace = environment.root.join(format!("catalog-{scenario}"));
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::write(workspace.join("peer.mjs"), r#"import fs from 'node:fs';import readline from 'node:readline';import assert from 'node:assert/strict';
const scenario=process.env.HIMIND_SYNTHETIC_CATALOG_SCENARIO;
for await(const line of readline.createInterface({input:process.stdin})) {const r=JSON.parse(line);fs.appendFileSync('methods.jsonl',r.method+'\n');let result;
if(r.method==='initialize')result={protocolVersion:1,agentInfo:{name:scenario==='wrong-peer'?'Synthetic Wrong':'deepseek-harness-acp',version:'synthetic-only'},agentCapabilities:{sessionCapabilities:scenario==='missing-capability'?{resume:{}}:{resume:{},close:{}}}};
else if(r.method==='session/new'){assert.equal(r.params.mcpServers.length,0);result={sessionId:'owned-catalog-session',configOptions:[{id:'model',name:'Model',category:'model',type:'select',currentValue:JSON.stringify(['route','model-a']),options:[{value:JSON.stringify(['route','model-a']),name:'A'},{value:JSON.stringify(['route','model-b']),name:'B'}]}]};}
else if(r.method==='session/close'){assert.equal(r.params.sessionId,'owned-catalog-session');if(scenario==='close-error'){process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:r.id,error:{code:-32000,message:'synthetic close refusal'}})+'\n');continue;}result={};}
else throw new Error('Catalog must never select, authenticate or prompt: '+r.method);
process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:r.id,result})+'\n');}
"#).unwrap();
            let installation = managed::Installation::protocol_fixture(
                managed::Backend::Harness,
                process::resolve_executable("node").unwrap(),
                vec!["peer.mjs".into()],
            );
            let mut launch = managed::binding::Launch::prepare(
                &installation,
                &workspace,
                managed::ExecutionAccess::ReadOnly,
            )
            .unwrap();
            launch
                .command
                .env("HIMIND_SYNTHETIC_CATALOG_SCENARIO", scenario);
            let result = discover(
                workflow_launch::Launch::Managed(launch),
                deepseek_harness::PROVIDER,
                Some(deepseek_harness::PROVIDER),
                workspace.clone(),
            );
            let methods = std::fs::read_to_string(workspace.join("methods.jsonl")).unwrap();
            if scenario == "good" {
                let catalog = result.unwrap();
                assert_eq!(catalog.current_model, r#"["route","model-a"]"#);
                assert_eq!(
                    catalog.models,
                    [r#"["route","model-a"]"#, r#"["route","model-b"]"#]
                );
            } else {
                let error = result.unwrap_err();
                assert!(
                    error.contains(if scenario == "close-error" {
                        "DEEPSEEK_HARNESS_CATALOG_CLOSE_UNCONFIRMED"
                    } else {
                        "DEEPSEEK_HARNESS_ACP_UNSUPPORTED"
                    }),
                    "{error}"
                );
            }
            assert_eq!(
                methods.lines().collect::<Vec<_>>(),
                if matches!(scenario, "good" | "close-error") {
                    vec!["initialize", "session/new", "session/close"]
                } else {
                    vec!["initialize"]
                }
            );
        }
    }

    #[test]
    fn catalog_cache_identity_binds_provider_instance_workspace_and_profile_privately() {
        let profile = AcpProfile {
            executable: "opencode.exe".into(),
            args: vec!["acp".into()],
            env: BTreeMap::from([("PRIVATE_FIXTURE".into(), "not-a-real-secret".into())]),
            version: "configured".into(),
            permission_policy: "deny".into(),
            source: "agent".into(),
        };
        let root = Path::new("fixture-root");
        let key = cache_key("acp.opencode", Some("acp.second"), root, &profile).unwrap();
        assert_eq!(key.len(), 64);
        assert!(!key.contains("PRIVATE_FIXTURE") && !key.contains("not-a-real-secret"));
        assert_eq!(
            key,
            cache_key("acp.opencode", Some("acp.second"), root, &profile).unwrap()
        );
        for (provider, instance, workspace) in [
            ("acp.other", Some("acp.second"), root),
            ("acp.opencode", Some("acp.other"), root),
            ("acp.opencode", None, root),
            (
                "acp.opencode",
                Some("acp.second"),
                Path::new("another-root"),
            ),
        ] {
            assert_ne!(
                key,
                cache_key(provider, instance, workspace, &profile).unwrap()
            );
        }
        for field in ["executable", "args", "env", "version", "policy"] {
            let mut changed = profile.clone();
            match field {
                "executable" => changed.executable = "another/opencode.exe".into(),
                "args" => changed.args.push("changed".into()),
                "env" => {
                    changed
                        .env
                        .insert("PRIVATE_FIXTURE".into(), "changed".into());
                }
                "version" => changed.version = "changed".into(),
                _ => changed.permission_policy = "allow_once".into(),
            }
            assert_ne!(
                key,
                cache_key("acp.opencode", Some("acp.second"), root, &changed).unwrap()
            );
        }
        assert_eq!(
            selected_profile("acp.claude", Some("acp.second")).unwrap_err(),
            "WORKFLOW_EXECUTOR_INSTANCE_UNSUPPORTED"
        );
        assert!(selected_profile("acp.opencode", Some("acp.bad/path")).is_err());
    }
}
