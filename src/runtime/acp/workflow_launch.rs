//! Prepare one launch for the existing ACP owner. Managed native commands keep
//! their explicit environment removals and cwd; they never become AcpProfiles.
use super::{
    launch::Executable, managed, process, profile_for, profile_permission_policy,
    workflow_access::Access, AcpProfile, PermissionPolicy,
};
use crate::store::local_runs::session_executor::SessionExecutorBinding;
use serde_json::{json, Value};
use std::{path::Path, process::Command};

pub(super) enum Launch {
    Profile {
        profile: AcpProfile,
        executable: Executable,
        command: Command,
    },
    Managed(managed::binding::Launch),
}

impl Launch {
    pub(super) fn for_workflow(
        provider: &str,
        instance: Option<&str>,
        workspace: &Path,
        access: Option<Access>,
    ) -> Result<Self, String> {
        if provider == managed::ANTIGRAVITY_PROVIDER {
            return Err("WORKFLOW_EXECUTOR_UNSUPPORTED".into());
        }
        if provider == super::deepseek_harness::PROVIDER {
            let Some(Access::Harness(access)) = access else {
                return Err("DEEPSEEK_HARNESS_EXPLICIT_NATIVE_ACCESS_REQUIRED".into());
            };
            let installation =
                managed::Installation::discover_instance(managed::Backend::Harness, instance)?;
            return managed::binding::Launch::prepare(&installation, workspace, access)
                .map(Self::Managed);
        }
        let mut profile = if provider == managed::OPENCODE_PROVIDER && instance.is_some() {
            managed::Installation::discover_instance(managed::Backend::OpenCode, instance)?
                .workflow_profile()?
        } else {
            profile_for(provider).map_err(|error| error.to_string())?
        };
        if let Some(access) = access {
            access.prepare_profile(&mut profile)?;
        }
        Self::from_profile(profile, workspace, false)
    }

    pub(super) fn from_profile(
        profile: AcpProfile,
        workspace: &Path,
        discovery: bool,
    ) -> Result<Self, String> {
        let executable = Executable::capture(&profile.executable)?;
        let mut command = Command::new(executable.path());
        command.args(&profile.args).current_dir(workspace);
        process::remove_himind_secret_environment(&mut command);
        for (key, value) in &profile.env {
            let key = key.trim();
            if !key.is_empty() {
                command.env(key, value);
            }
        }
        // Keep the existing installation/catalog no-bootstrap rule.
        if discovery
            && executable
                .path()
                .file_stem()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("npx"))
        {
            command.env("npm_config_offline", "true");
        }
        process::configure_hidden_process(&mut command);
        Ok(Self::Profile {
            profile,
            executable,
            command,
        })
    }

    pub(super) fn configured_policy(&self) -> Result<PermissionPolicy, String> {
        match self {
            Self::Profile { profile, .. } => {
                profile_permission_policy(profile).map_err(|error| error.to_string())
            }
            // Harness's launch-local native preset controls its own tools.
            // An unexpected client permission request must not widen that preset.
            Self::Managed(_) => Ok(PermissionPolicy::Deny),
        }
    }

    pub(super) fn executable(&self) -> &Path {
        match self {
            Self::Profile { executable, .. } => executable.path(),
            Self::Managed(launch) => &launch.binding.instance.executable,
        }
    }

    pub(super) fn prepare_opencode_session(
        &self,
        workspace: &Path,
        access: managed::ExecutionAccess,
        started: std::time::Instant,
        timeout: std::time::Duration,
        canceled: &mut dyn FnMut() -> Result<bool, Box<dyn std::error::Error>>,
    ) -> Result<String, Box<dyn std::error::Error>> {
        match self {
            Self::Profile {
                profile,
                executable,
                ..
            } => super::opencode_session::prepare(
                executable, profile, workspace, access, started, timeout, canceled,
            ),
            Self::Managed(_) => Err("OPENCODE_SESSION_LAUNCH_PROFILE_REQUIRED".into()),
        }
    }

    pub(super) fn profile_args(&self) -> Option<&[String]> {
        match self {
            Self::Profile { profile, .. } => Some(&profile.args),
            Self::Managed(_) => None,
        }
    }

    pub(super) fn workflow_binding(
        &self,
        provider: &str,
        workspace: &Path,
        instance: Option<&str>,
    ) -> Result<SessionExecutorBinding, String> {
        let mut binding = match self {
            Self::Profile {
                profile,
                executable,
                ..
            } => executable.workflow_binding(profile, provider, workspace)?,
            Self::Managed(launch) => {
                launch.binding.validate(provider)?;
                if instance.is_some_and(|instance| instance != launch.binding.instance.instance_id)
                {
                    return Err("SESSION_EXECUTOR_BINDING_CONFLICT".into());
                }
                launch.binding.clone()
            }
        };
        if let Some(instance) = instance {
            binding.instance.instance_id = instance.into();
            binding.validate(provider)?;
        }
        Ok(binding)
    }

    pub(super) fn command(&mut self) -> &mut Command {
        match self {
            Self::Profile { command, .. } => command,
            Self::Managed(launch) => &mut launch.command,
        }
    }

    pub(super) fn validate_file(&self) -> Result<(), String> {
        match self {
            Self::Profile { executable, .. } => executable.validate(),
            Self::Managed(launch) => launch.validate_file(),
        }
    }

    pub(super) fn observation(&self, provider: &str, run_id: &str, pid: u32) -> Value {
        match self {
            Self::Profile {
                profile,
                executable,
                ..
            } => executable.observation(profile, provider, run_id, pid),
            Self::Managed(launch) => {
                let binding = &launch.binding;
                json!({
                    "schema_version":"runtime_launch.v1",
                    "provider_id":binding.instance.provider_id,
                    "instance_id":binding.instance.instance_id,
                    "run_id":run_id,
                    "execution_type":"acp",
                    "configuration_source":binding.instance.configuration_source,
                    "configuration_sha256":binding.instance.configuration_sha256,
                    "configured_executable":binding.instance.executable,
                    "configured_version":binding.version.configured,
                    "executable":binding.instance.executable,
                    "executable_sha256":binding.instance.executable_sha256,
                    "executable_hash_scope":"launcher_file_only",
                    "pid":pid,
                    "started_at":chrono::Utc::now().to_rfc3339(),
                })
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::runtime::acp::{
        workflow_events, AcpAttribution, AcpProcess, AcpSessionPlan, AcpSessionPurpose, AcpTrace,
        AcpTraceMode, HimindMcpSpec, WorkflowExecutorLaunch,
    };
    use crate::store::local_runs::LocalRunLedger;
    use crate::workflow::{
        WorkflowPackage, WorkflowRunner, WorkflowStep, WorkflowStepAttempt, WorkflowStepExecution,
        WorkflowStepExecutor,
    };
    use std::{error::Error, path::PathBuf, time::Duration};

    #[test]
    fn managed_workflow_requires_explicit_access_before_any_discovery() {
        for access in [
            None,
            Some(Access::Claude(super::super::claude::Access::ReadOnly)),
        ] {
            let error = Launch::for_workflow(
                super::super::deepseek_harness::PROVIDER,
                None,
                Path::new("C:/not-read-or-created"),
                access,
            )
            .err()
            .expect("No implicit Harness launch");
            assert_eq!(error, "DEEPSEEK_HARNESS_EXPLICIT_NATIVE_ACCESS_REQUIRED");
        }
    }

    struct Probe {
        workspace: PathBuf,
        access: managed::ExecutionAccess,
        scenario: &'static str,
        ledger: LocalRunLedger,
    }

    impl WorkflowStepExecutor for Probe {
        fn execute(
            &self,
            _: &WorkflowPackage,
            _: &WorkflowStep,
            _: &Value,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            panic!("Original Runner attempt required")
        }

        fn execute_attempt(
            &self,
            package: &WorkflowPackage,
            step: &WorkflowStep,
            input: &Value,
            attempt: &WorkflowStepAttempt<'_>,
        ) -> Result<WorkflowStepExecution, Box<dyn Error>> {
            let run_id = attempt
                .require_active(&self.ledger, package, step, input)?
                .run_id;
            let context = attempt.executor_context(package, step, input)?;
            let node = process::resolve_executable("node").ok_or("Node test runtime missing")?;
            let installation = managed::Installation::protocol_fixture(
                managed::Backend::Harness,
                node,
                vec!["peer.mjs".into()],
            );
            let mut native =
                managed::binding::Launch::prepare(&installation, &self.workspace, self.access)?;
            let frozen = native.binding.clone();
            native
                .command
                .env("HIMIND_TEST_NATIVE_KEEP", "synthetic-preserved")
                .env("HIMIND_TEST_NATIVE_SCENARIO", self.scenario)
                .env("HIMIND_TEST_NATIVE_ACCESS", self.access.as_str())
                .env_remove("HIMIND_TEST_NATIVE_REMOVED");
            let mut launch = Launch::Managed(native);
            assert_eq!(
                launch.command().get_current_dir(),
                Some(self.workspace.as_path())
            );
            assert!(launch
                .command()
                .get_envs()
                .any(|(key, value)| key == "HIMIND_TEST_NATIVE_REMOVED" && value.is_none()));
            assert!(launch.profile_args().is_none());
            assert_eq!(launch.configured_policy()?, PermissionPolicy::Deny);
            assert!(launch
                .workflow_binding("acp.opencode", &self.workspace, None)
                .is_err());
            assert!(launch
                .workflow_binding("acp.deepseek-harness", &self.workspace, Some("acp.other"))
                .is_err());
            let recorded = launch.observation("acp.deepseek-harness", &run_id, 123);
            assert!(!recorded.to_string().contains("synthetic-preserved"));
            assert!(!recorded.to_string().contains("HIMIND_TEST_NATIVE_KEEP"));
            let events =
                workflow_events::Binding::new("acp.deepseek-harness", &run_id, &step.id, 1)?;
            let recorder = workflow_events::Recorder::begin(&events)?;
            let plan = AcpSessionPlan {
                runtime_instance_id: Some("acp.deepseek-harness".into()),
                workspace: self.workspace.clone(),
                prompt: "Synthetic native launch only".into(),
                policy: PermissionPolicy::Deny,
                attribution: AcpAttribution {
                    provider: "acp.deepseek-harness".into(),
                    run_id: run_id.clone(),
                },
                requested_model: Some(r#"["route","wanted"]"#.into()),
                native_access: Some(Access::Harness(self.access)),
                prepared_opencode_session: None,
                purpose: AcpSessionPurpose::Execute,
                workflow_executor: Some(WorkflowExecutorLaunch {
                    context,
                    binding: None,
                }),
                mcp: Some(HimindMcpSpec {
                    name: "synthetic-not-launched".into(),
                    command: PathBuf::from("unused"),
                    args: vec![],
                    env: vec![],
                }),
            };
            let trace = AcpTrace {
                mode: AcpTraceMode::Off,
                path: PathBuf::new(),
            };
            let mut process = AcpProcess::spawn_prepared(launch, plan, trace, Some(recorder))?;
            let outcome = process.drive(Duration::from_secs(10), &mut || Ok(false));
            let observed = process.shared.installation_observation().unwrap();
            let journal = process.shared.event_summary()?.unwrap();
            let shared = process.shared.clone();
            process.finish()?;
            let binding = self
                .ledger
                .workflow_executor_binding(&run_id, &step.id)?
                .unwrap();
            assert_eq!(binding.instance, frozen.instance);
            assert_eq!(
                observed["configuration_sha256"],
                binding.instance.configuration_sha256
            );
            assert_eq!(observed["run_id"], run_id);
            assert_eq!(observed["instance_id"], "acp.deepseek-harness");
            let methods = std::fs::read_to_string(self.workspace.join("methods.jsonl"))?;
            if self.scenario == "good" {
                let outcome = outcome?;
                assert_eq!(outcome.model, r#"["route","wanted"]"#);
                assert_eq!(
                    outcome.native_permission_mode.as_deref(),
                    Some(self.access.as_str())
                );
                assert_eq!(shared.take_state().final_text, r#"{"passed":true}"#);
                let inv = &observed["current_review_invocation"];
                assert_eq!(inv["executor_binding"], serde_json::to_value(&binding)?);
                assert_eq!(
                    inv["selection"]["native_permission_mode"],
                    self.access.as_str()
                );
                assert_eq!(inv["selection"]["selected_model"], r#"["route","wanted"]"#);
                let prompt = std::fs::read_to_string(self.workspace.join("provider.prompt"))?;
                assert!(prompt.contains(&serde_json::to_string(inv)?));
                assert_eq!(
                    methods.lines().collect::<Vec<_>>(),
                    vec![
                        "initialize",
                        "session/new",
                        "session/set_config_option",
                        "session/prompt"
                    ]
                );
                let page = crate::runtime::codex_native_events::read_after_acp(
                    &crate::store::paths::agent_home(),
                    &events.identity,
                    &events.provider,
                    0,
                    20,
                )?;
                assert_eq!(page.evidence.unwrap().terminal_observation, "completed");
                assert_eq!(
                    page.runtime_provider.as_deref(),
                    Some("acp.deepseek-harness")
                );
                assert_eq!(journal["runtime_provider"], "acp.deepseek-harness");
            } else {
                let error = outcome
                    .err()
                    .expect("Unconfirmed native peer/model must fail")
                    .to_string();
                assert!(!self.workspace.join("provider.prompt").exists());
                assert!(!methods.contains("session/prompt"));
                assert!(!shared
                    .prompt_sent
                    .load(std::sync::atomic::Ordering::Acquire));
                if self.scenario == "model-mismatch" {
                    assert!(error.contains("ACP_MODEL_SELECTION_UNCONFIRMED"), "{error}");
                } else {
                    assert!(
                        error.contains("DEEPSEEK_HARNESS_ACP_UNSUPPORTED"),
                        "{error}"
                    );
                    assert_eq!(methods.lines().collect::<Vec<_>>(), vec!["initialize"]);
                }
            }
            Ok(WorkflowStepExecution::output(
                json!({"fixture_boundary_checked":true}),
            ))
        }
    }

    #[test]
    fn managed_harness_real_transport_preserves_command_attempt_and_permission_boundaries() {
        let _lock = crate::store::paths::test_env_lock();
        let environment = crate::runtime::process::codex_test_support::Environment::new();
        for access in [
            managed::ExecutionAccess::ReadOnly,
            managed::ExecutionAccess::WorkspaceWrite,
            managed::ExecutionAccess::FullAccess,
        ] {
            for scenario in ["good", "wrong-peer", "missing-capability", "model-mismatch"] {
                let workspace = environment
                    .root
                    .join(format!("harness-{}-{scenario}", access.as_str()));
                std::fs::create_dir_all(&workspace).unwrap();
                std::fs::write(workspace.join("peer.mjs"), r#"import fs from 'node:fs';import readline from 'node:readline';import assert from 'node:assert/strict';
assert.equal(process.env.HIMIND_TEST_NATIVE_KEEP,'synthetic-preserved');assert.equal(process.env.HIMIND_TEST_NATIVE_REMOVED,undefined);
const scenario=process.env.HIMIND_TEST_NATIVE_SCENARIO,access=process.env.HIMIND_TEST_NATIVE_ACCESS;
const model=current=>({id:'model',name:'Model',category:'model',type:'select',currentValue:current,options:[{value:JSON.stringify(['route','initial']),name:'Initial'},{value:JSON.stringify(['route','wanted']),name:'Wanted'}]});
const emit=value=>process.stdout.write(JSON.stringify(value)+'\n');
for await(const line of readline.createInterface({input:process.stdin})) {const r=JSON.parse(line);fs.appendFileSync('methods.jsonl',r.method+'\n');let result;
if(r.method==='initialize')result={protocolVersion:1,agentInfo:{name:scenario==='wrong-peer'?'Synthetic Wrong':'deepseek-harness-acp',version:'synthetic-only'},agentCapabilities:{sessionCapabilities:scenario==='missing-capability'?{resume:{}}:{resume:{},close:{}}}};
else if(r.method==='session/new'){assert.equal(r.params.mcpServers.length,access==='read_only'?0:1);result={sessionId:'synthetic-harness-session',configOptions:[model(JSON.stringify(['route','initial']))]};}
else if(r.method==='session/set_config_option'){assert.equal(r.params.configId,'model');assert.equal(r.params.value,JSON.stringify(['route','wanted']));result={configOptions:[model(JSON.stringify(['route',scenario==='model-mismatch'?'initial':'wanted']))]};}
else if(r.method==='session/prompt'){fs.writeFileSync('provider.prompt',r.params.prompt[0].text);emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'synthetic-harness-session',update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text:'{"passed":true}'}}}});result={stopReason:'end_turn'};}
else continue;emit({jsonrpc:'2.0',id:r.id,result});}
"#).unwrap();
                let package: WorkflowPackage = serde_json::from_value(json!({
                    "schema_version":"workflow_package.v1", "id":"com.himind.mission.verify.synthetic-harness-launch", "version":"1.0.0",
                    "name":"Synthetic managed native launch", "min_agent_version":"0.3.90",
                    "steps":[{"id":"VERIFY","title":"Fixture","kind":"runtime","execution_mode":"sync","risk_level":"read_only","runtime":{"provider":"acp.deepseek-harness","prompt":"fixture"}}],
                    "supported_runtimes":["acp.deepseek-harness"],"artifacts":[],"ui":{"mode":"standard"}
                })).unwrap();
                let ledger = LocalRunLedger::new(workspace.join("runs.sqlite3"));
                let runner = WorkflowRunner::with_ledger(ledger.clone());
                let input = json!({});
                let run = runner
                    .start(
                        "fixture",
                        &package,
                        &format!("harness-launch-{}-{scenario}", access.as_str()),
                        &input,
                    )
                    .unwrap();
                let result = runner
                    .run_ready(
                        &package,
                        run,
                        &input,
                        &Probe {
                            workspace,
                            access,
                            scenario,
                            ledger,
                        },
                    )
                    .unwrap();
                assert_eq!(
                    result.run.status,
                    crate::agent_core_contracts::LocalRunStatus::Succeeded,
                    "{:?}",
                    result.run
                );
            }
        }
    }
}
