//! Native Workflow permissions reuse each installed adapter's existing policy.
//! OpenCode permission sources and managed receipts: R193/R208/R442.
//! This does not admit a scheduled Mission or create another ACP transport.
use super::{claude, managed, opencode_policy::NativeProfile, AcpProfile};
use agent_client_protocol::schema::v1::{Implementation, NewSessionRequest};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Claude(claude::Access),
    Harness(managed::ExecutionAccess),
    OpenCode(managed::ExecutionAccess, Option<NativeProfile>),
}

impl Access {
    pub(super) fn for_workflow(
        provider: &str,
        requested: Option<&str>,
    ) -> Result<Option<Self>, String> {
        if provider == super::deepseek_harness::PROVIDER {
            return requested
                .map(|mode| {
                    managed::Backend::Harness
                        .access(Some(mode))
                        .map(Self::Harness)
                })
                .transpose();
        }
        if provider == managed::OPENCODE_PROVIDER {
            // Catalog and historical callers do not opt into native permissions.
            return requested
                .map(|mode| {
                    managed::Backend::OpenCode
                        .access(Some(mode))
                        .map(|access| Self::OpenCode(access, None))
                })
                .transpose();
        }
        claude::Access::for_workflow(provider, requested).map(|value| value.map(Self::Claude))
    }

    /// A host-held frozen scheduler profile can narrow the audited mapping.
    /// Re-pinning cannot replace an already bound policy or change the mode.
    pub(super) fn pin_opencode_profile(self, profile: NativeProfile) -> Result<Self, String> {
        match self {
            Self::OpenCode(access, None) => Ok(Self::OpenCode(access, Some(profile))),
            Self::OpenCode(_, Some(current)) if current == profile => Ok(self),
            _ => Err("ACP_OPENCODE_PROFILE_MISMATCH".into()),
        }
    }

    pub(super) fn prepare_profile(self, profile: &mut AcpProfile) -> Result<(), String> {
        match self {
            // 2.4.2 merges managed and project permission rules after launch
            // configuration. Freeze the effective policy on the session.
            Self::OpenCode(_, Some(NativeProfile::Session242)) => Ok(()),
            Self::OpenCode(access, _) => managed::apply_opencode_profile_access(profile, access),
            Self::Claude(_) => Ok(()),
            Self::Harness(_) => Err("DEEPSEEK_HARNESS_NATIVE_LAUNCH_REQUIRED".into()),
        }
    }

    pub(super) fn validate_agent(self, info: Option<&Implementation>) -> Result<(), String> {
        match self {
            Self::Claude(access) => access.validate_agent(info),
            Self::Harness(_) => {
                if info.is_some_and(|info| info.name == "deepseek-harness-acp") {
                    Ok(())
                } else {
                    Err("DEEPSEEK_HARNESS_ACP_UNSUPPORTED".into())
                }
            }
            // Frozen historical profiles retain their exact version constraint;
            // a broader current mapping never upgrades an existing grant.
            Self::OpenCode(_, profile) => {
                if profile
                    .unwrap_or(NativeProfile::CURRENT)
                    .matches_agent(info)
                {
                    Ok(())
                } else {
                    Err("ACP_OPENCODE_ADAPTER_UNSUPPORTED".into())
                }
            }
        }
    }

    pub(super) fn prepare_session(self, request: NewSessionRequest) -> NewSessionRequest {
        match self {
            Self::Claude(access) => access.prepare_session(request),
            // Do not inject a writable HiMind capability gateway into a verifier.
            // Configured native integrations remain subject to native permission rules.
            Self::OpenCode(managed::ExecutionAccess::ReadOnly, _)
            | Self::Harness(managed::ExecutionAccess::ReadOnly) => request.mcp_servers(vec![]),
            Self::OpenCode(_, _) | Self::Harness(_) => request,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    #[test]
    fn harness_requires_explicit_native_access_and_removes_verifier_mcp() {
        let provider = super::super::deepseek_harness::PROVIDER;
        assert_eq!(Access::for_workflow(provider, None).unwrap(), None);
        for mode in ["read_only", "workspace_write", "full_access"] {
            let access = managed::Backend::Harness.access(Some(mode)).unwrap();
            let policy = Access::for_workflow(provider, Some(mode)).unwrap().unwrap();
            assert_eq!(policy, Access::Harness(access));
            assert!(policy.pin_opencode_profile(NativeProfile::CURRENT).is_err());
            let mut profile = profile("{}");
            assert_eq!(
                policy.prepare_profile(&mut profile).unwrap_err(),
                "DEEPSEEK_HARNESS_NATIVE_LAUNCH_REQUIRED"
            );
            policy
                .validate_agent(Some(&Implementation::new(
                    "deepseek-harness-acp",
                    "fixture-only",
                )))
                .unwrap();
            assert!(policy
                .validate_agent(Some(&Implementation::new("other", "fixture-only")))
                .is_err());
            let request: NewSessionRequest = serde_json::from_value(json!({"cwd":"C:/fixture","mcpServers":[{"name":"fixture","command":"unused","args":[],"env":[]}]})).unwrap();
            let request = serde_json::to_value(policy.prepare_session(request)).unwrap();
            assert_eq!(
                request["mcpServers"].as_array().unwrap().len(),
                if access == managed::ExecutionAccess::ReadOnly {
                    0
                } else {
                    1
                }
            );
        }
        for invalid in ["", "full_access ", "danger-full-access", "unknown"] {
            assert!(Access::for_workflow(provider, Some(invalid)).is_err());
        }
    }

    #[test]
    fn only_explicit_opencode_access_uses_native_policy_without_workspace_sandbox_claim() {
        assert_eq!(Access::for_workflow("acp.opencode", None).unwrap(), None);
        for (mode, expected) in [
            ("read_only", managed::ExecutionAccess::ReadOnly),
            ("full_access", managed::ExecutionAccess::FullAccess),
        ] {
            assert_eq!(
                Access::for_workflow("acp.opencode", Some(mode)).unwrap(),
                Some(Access::OpenCode(expected, None))
            );
        }
        assert_eq!(
            Access::for_workflow("acp.opencode", Some("workspace_write")).unwrap_err(),
            "OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"
        );
        for mode in ["", "full_access ", "unknown", "danger-full-access"] {
            assert!(
                Access::for_workflow("acp.opencode", Some(mode)).is_err(),
                "{mode}"
            );
        }
        assert_eq!(
            Access::for_workflow("acp.other", Some("full_access")).unwrap(),
            None
        );
        assert_eq!(
            Access::for_workflow("acp.claude", Some("read_only")).unwrap(),
            Some(Access::Claude(claude::Access::ReadOnly))
        );
    }

    fn profile(content: &str) -> AcpProfile {
        AcpProfile {
            executable: "not-launched-opencode".into(),
            args: vec!["acp".into()],
            env: BTreeMap::from([
                ("OPENCODE_CONFIG_CONTENT".into(), content.into()),
                ("PRESERVED_TEST_VALUE".into(), "unchanged".into()),
            ]),
            version: "2.4.0".into(),
            permission_policy: "prompt".into(),
            source: "synthetic".into(),
        }
    }

    #[test]
    fn workflow_and_managed_launch_profiles_have_identical_native_permissions() {
        let original_config = json!({"provider":{"test":{"name":"kept"}},"plugins":["kept"],"mcp":{"test":{"enabled":true}},"permissions":[{"action":"*","resource":"*","effect":"allow"}]});
        let original = profile(&original_config.to_string());
        for mode in [
            managed::ExecutionAccess::ReadOnly,
            managed::ExecutionAccess::FullAccess,
        ] {
            let mut workflow = original.clone();
            let mut managed = original.clone();
            Access::OpenCode(mode, None)
                .prepare_profile(&mut workflow)
                .unwrap();
            managed::apply_opencode_profile_access(&mut managed, mode).unwrap();
            assert_eq!(workflow.env, managed.env);
            assert_eq!(workflow.executable, original.executable);
            assert_eq!(workflow.args, original.args);
            assert_eq!(workflow.permission_policy, original.permission_policy);
            assert_eq!(workflow.env["PRESERVED_TEST_VALUE"], "unchanged");
            let overlay: Value =
                serde_json::from_str(&workflow.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
            for key in ["provider", "plugins", "mcp"] {
                assert_eq!(overlay[key], original_config[key]);
            }
            let expected = match mode {
                managed::ExecutionAccess::ReadOnly => json!([
                    {"action":"*","resource":"*","effect":"deny"},
                    {"action":"read","resource":"*","effect":"allow"}
                ]),
                managed::ExecutionAccess::FullAccess => {
                    json!([{"action":"*","resource":"*","effect":"allow"}])
                }
                _ => unreachable!(),
            };
            assert_eq!(overlay["permissions"], expected);
        }
        assert_eq!(
            original.env["OPENCODE_CONFIG_CONTENT"],
            original_config.to_string()
        );
        let mut unchanged = original.clone();
        Access::Claude(claude::Access::ReadOnly)
            .prepare_profile(&mut unchanged)
            .unwrap();
        assert_eq!(unchanged.env, original.env);
    }

    #[test]
    fn malformed_native_configuration_is_rejected_before_profile_mutation() {
        for content in ["not json", "[]", "null", "42"] {
            let mut p = profile(content);
            let original = p.env.clone();
            assert_eq!(
                Access::OpenCode(managed::ExecutionAccess::ReadOnly, None)
                    .prepare_profile(&mut p)
                    .unwrap_err(),
                "OPENCODE_PROFILE_INVALID"
            );
            assert_eq!(p.env, original);
        }
    }

    #[test]
    fn workflow_requires_the_supported_native_adapter_identity() {
        for access in [
            managed::ExecutionAccess::ReadOnly,
            managed::ExecutionAccess::FullAccess,
        ] {
            let policy = Access::OpenCode(access, None);
            for version in ["2.4.0", "2.4.1"] {
                policy
                    .validate_agent(Some(&Implementation::new("OpenCode", version)))
                    .unwrap();
            }
            for (name, version) in [("other", "2.4.0"), ("OpenCode", "1.0.0"), ("OpenCode", "")] {
                assert_eq!(
                    policy
                        .validate_agent(Some(&Implementation::new(name, version)))
                        .unwrap_err(),
                    "ACP_OPENCODE_ADAPTER_UNSUPPORTED"
                );
            }
            assert!(policy.validate_agent(None).is_err());
        }
    }

    #[test]
    fn launch_overlay_normalizes_windows_environment_aliases_and_rejects_ambiguity() {
        let config = json!({"plugins":["preserved"],"permissions":[{"action":"*","resource":"*","effect":"allow"}]}).to_string();
        for key in [
            "opencode_config_content",
            "OpenCode_Config_Content",
            " OPENCODE_CONFIG_CONTENT ",
        ] {
            let mut p = profile(&config);
            p.env.remove("OPENCODE_CONFIG_CONTENT");
            p.env.insert(key.into(), config.clone());
            Access::OpenCode(managed::ExecutionAccess::ReadOnly, None)
                .prepare_profile(&mut p)
                .unwrap();
            assert_eq!(p.env.len(), 2);
            assert!(p.env.contains_key("OPENCODE_CONFIG_CONTENT"));
            assert!(!p.env.contains_key(key));
            let parsed: Value = serde_json::from_str(&p.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
            assert_eq!(parsed["plugins"], json!(["preserved"]));
            assert_eq!(parsed["permissions"][0]["effect"], "deny");
        }
        let mut ambiguous = profile(&config);
        ambiguous
            .env
            .insert("opencode_config_content".into(), config);
        let original = ambiguous.env.clone();
        assert_eq!(
            Access::OpenCode(managed::ExecutionAccess::ReadOnly, None)
                .prepare_profile(&mut ambiguous)
                .unwrap_err(),
            "OPENCODE_PROFILE_INVALID"
        );
        assert_eq!(ambiguous.env, original);
    }

    #[test]
    fn frozen_opencode_profile_preserves_access_and_cannot_be_replaced() {
        for access in [
            managed::ExecutionAccess::ReadOnly,
            managed::ExecutionAccess::FullAccess,
        ] {
            let original = Access::OpenCode(access, None);
            for profile in [NativeProfile::Legacy240, NativeProfile::CURRENT] {
                let pinned = original.pin_opencode_profile(profile).unwrap();
                assert_eq!(pinned, Access::OpenCode(access, Some(profile)));
                assert_eq!(pinned.pin_opencode_profile(profile).unwrap(), pinned);
                let other = if profile == NativeProfile::Legacy240 {
                    NativeProfile::CURRENT
                } else {
                    NativeProfile::Legacy240
                };
                assert_eq!(
                    pinned.pin_opencode_profile(other).unwrap_err(),
                    "ACP_OPENCODE_PROFILE_MISMATCH"
                );
                let mut unpinned_launch = self::profile("{}");
                let mut pinned_launch = unpinned_launch.clone();
                original.prepare_profile(&mut unpinned_launch).unwrap();
                pinned.prepare_profile(&mut pinned_launch).unwrap();
                assert_eq!(unpinned_launch.env, pinned_launch.env);
            }
        }
        assert_eq!(
            Access::Claude(claude::Access::ReadOnly)
                .pin_opencode_profile(NativeProfile::CURRENT)
                .unwrap_err(),
            "ACP_OPENCODE_PROFILE_MISMATCH"
        );
    }

    #[test]
    fn opencode_wire_checks_identity_and_readonly_mcp_before_any_prompt() {
        use super::super::{
            drive_session, AcpAttribution, AcpSessionPlan, AcpSessionShared, AcpTrace,
            AcpTraceMode, HimindMcpSpec, PermissionPolicy,
        };
        use agent_client_protocol::{Client, Lines};
        use futures::{channel::mpsc, future::Either, SinkExt, StreamExt};
        use std::{io, path::PathBuf, sync::Arc, time::Duration};

        let mode_options = |current: &str| json!([{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":current,"options":[{"value":"plan","name":"Plan"},{"value":"build","name":"Build"}]}]);
        let model_option = |current: &str| json!({"id":"model","name":"Model","category":"model","type":"select","currentValue":current,"options":[{"value":"route/original","name":"Original"},{"value":"route/wanted","name":"Wanted"}]});
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        for access in [
            managed::ExecutionAccess::ReadOnly,
            managed::ExecutionAccess::FullAccess,
        ] {
            for (name, version, profile, allowed) in [
                ("OpenCode", "2.4.0", None, true),
                ("OpenCode", "2.4.1", None, true),
                ("other", "2.4.0", None, false),
                ("OpenCode", "2.4.2", None, false),
                ("OpenCode", "2.4.0", Some(NativeProfile::Legacy240), true),
                ("OpenCode", "2.4.1", Some(NativeProfile::Legacy240), false),
                ("OpenCode", "2.4.0", Some(NativeProfile::CURRENT), true),
                ("OpenCode", "2.4.1", Some(NativeProfile::CURRENT), true),
                ("OpenCode", "2.4.2", Some(NativeProfile::Session242), true),
                ("OpenCode", "2.4.1", Some(NativeProfile::Session242), false),
            ] {
                for (initial, response, setter, mode_allowed) in [
                    (
                        "build",
                        json!({"configOptions":mode_options("build")}),
                        false,
                        true,
                    ),
                    (
                        "plan",
                        json!({"configOptions":mode_options("build")}),
                        true,
                        true,
                    ),
                    (
                        "plan",
                        json!({"configOptions":mode_options("plan")}),
                        true,
                        false,
                    ),
                    ("plan", json!({}), true, false),
                    (
                        "plan",
                        json!({"error":{"code":-32000,"message":"synthetic mode rejection"}}),
                        true,
                        false,
                    ),
                    ("missing", json!({}), false, false),
                    (
                        "model_reset",
                        json!({"configOptions":mode_options("build")}),
                        true,
                        true,
                    ),
                    (
                        "model_reset_missing",
                        json!({"configOptions":mode_options("build")}),
                        true,
                        false,
                    ),
                    (
                        "model_reset_changed",
                        json!({"configOptions":mode_options("build")}),
                        true,
                        false,
                    ),
                    ("resume_rejected", json!({}), false, false),
                    ("canceled_at_gate", json!({}), false, false),
                ] {
                    let resume = profile == Some(NativeProfile::Session242);
                    if !resume && matches!(initial, "resume_rejected" | "canceled_at_gate") {
                        continue;
                    }
                    let (sent, mut requests) = mpsc::channel::<String>(8);
                    let (answers, incoming) = mpsc::unbounded::<io::Result<String>>();
                    let transport = Lines::new(
                        sent.sink_map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error)),
                        incoming,
                    );
                    let shared = Arc::new(AcpSessionShared::default());
                    let trace = AcpTrace {
                        mode: AcpTraceMode::Off,
                        path: PathBuf::new(),
                    };
                    let plan = AcpSessionPlan {
                        runtime_instance_id: None,
                        workspace: std::env::temp_dir(),
                        prompt: "synthetic OpenCode permissions".into(),
                        policy: if access == managed::ExecutionAccess::ReadOnly {
                            PermissionPolicy::Deny
                        } else {
                            PermissionPolicy::AllowOnce
                        },
                        attribution: AcpAttribution {
                            provider: "acp.opencode".into(),
                            run_id: "synthetic-opencode-permissions".into(),
                        },
                        mcp: Some(HimindMcpSpec {
                            name: "synthetic-gateway".into(),
                            command: PathBuf::from("not-launched"),
                            args: vec![],
                            env: vec![],
                        }),
                        requested_model: initial
                            .starts_with("model_reset")
                            .then(|| "route/wanted".into()),
                        native_access: Some(Access::OpenCode(access, profile)),
                        prepared_opencode_session: resume.then(|| "owned-opencode".into()),
                        purpose: super::super::AcpSessionPurpose::Execute,
                        workflow_executor: None,
                    };
                    let mut methods = Vec::new();
                    let outcome=runtime.block_on(async {
                    let client=Client.builder().connect_with(transport,async |cx| {Ok(drive_session(&cx,&shared,&trace,&plan).await)});
                    let peer=async {
                        while let Some(line)=requests.next().await {
                            let request:Value=serde_json::from_str(&line).unwrap();
                            let method=request["method"].as_str().unwrap();methods.push(method.to_owned());
                            let payload=match method {
                                "initialize"=>json!({"protocolVersion":1,"agentInfo":{"name":name,"version":version}}),
                                "session/new" | "session/resume"=>{
                                    assert!(allowed,"unsupported adapter reached session setup");
                                    assert_eq!(method, if resume {"session/resume"} else {"session/new"});
                                    let servers=request["params"]["mcpServers"].as_array().map_or(0, Vec::len);
                                    assert_eq!(servers,if access==managed::ExecutionAccess::ReadOnly {0} else {1});
                                    assert!(request["params"]["_meta"].is_null());
                                    if resume {
                                        assert_eq!(request["params"]["sessionId"], "owned-opencode");
                                        assert_eq!(request["params"]["cwd"], json!(super::super::opencode_session::wire_workspace(&plan.workspace).unwrap()));
                                        assert!(request["params"]["additionalDirectories"].is_null());
                                    }
                                    let mut options=if initial=="missing" {json!([])} else {mode_options(if initial=="plan" {"plan"} else {"build"})};
                                    if initial.starts_with("model_reset") {options.as_array_mut().unwrap().push(model_option("route/original"));}
                                    if initial == "resume_rejected" {
                                        json!({"error":{"code":-32602,"message":"session does not belong to cwd"}})
                                    } else if resume {
                                        json!({"configOptions":options})
                                    } else {
                                        json!({"sessionId":"owned-opencode","configOptions":options})
                                    }
                                },
                                "session/set_config_option"=>{
                                    assert!(allowed);assert_eq!(request["params"]["sessionId"],"owned-opencode");
                                    if request["params"]["configId"]=="model" {
                                        assert!(initial.starts_with("model_reset"));assert_eq!(request["params"]["value"],"route/wanted");
                                        let mut options=mode_options("plan");options.as_array_mut().unwrap().push(model_option("route/wanted"));
                                        json!({"configOptions":options})
                                    } else {
                                        assert!(setter);assert_eq!(request["params"]["configId"],"mode");assert_eq!(request["params"]["value"],"build");
                                        let mut reply=response.clone();
                                        if initial=="model_reset" {reply["configOptions"].as_array_mut().unwrap().push(model_option("route/wanted"));}
                                        if initial=="model_reset_changed" {reply["configOptions"].as_array_mut().unwrap().push(model_option("route/original"));}
                                        reply
                                    }
                                },
                                "session/prompt"=>{assert!(allowed&&mode_allowed,"unconfirmed OpenCode mode reached prompt");assert_eq!(request["params"]["sessionId"],"owned-opencode");json!({"stopReason":"end_turn"})},
                                _=>panic!("unexpected OpenCode permission method: {method}"),
                            };
                            let frame=if payload.get("error").is_some() {json!({"jsonrpc":"2.0","id":request["id"],"error":payload["error"]})} else {json!({"jsonrpc":"2.0","id":request["id"],"result":payload})};
                            answers.unbounded_send(Ok(frame.to_string())).unwrap();
                        }
                    };
                    let gate = async {
                        loop {
                            let permit = shared.before_prompt.lock().unwrap().take();
                            if let Some(permit) = permit {
                                if initial != "canceled_at_gate" {
                                    permit.send(()).unwrap();
                                }
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                    };
                    let driver = async {
                        futures::pin_mut!(peer,gate);
                        match futures::future::select(peer,gate).await {
                            Either::Left(((),_)) => {},
                            Either::Right(((),peer)) => peer.await,
                        }
                    };
                    futures::pin_mut!(client,driver);
                    match tokio::time::timeout(Duration::from_secs(5),futures::future::select(client,driver)).await.expect("OpenCode permissions dialogue timed out") {
                        Either::Left((result,_))=>result.unwrap(),
                        Either::Right(((),_))=>panic!("OpenCode transport ended prematurely"),
                    }
                });
                    if allowed {
                        let mut expected = vec![
                            "initialize",
                            if resume {
                                "session/resume"
                            } else {
                                "session/new"
                            },
                        ];
                        if initial.starts_with("model_reset") {
                            expected.push("session/set_config_option");
                        }
                        if setter {
                            expected.push("session/set_config_option");
                        }
                        if mode_allowed {
                            expected.push("session/prompt");
                            assert_eq!(
                                outcome.unwrap().native_permission_mode.as_deref(),
                                Some(access.as_str())
                            );
                        } else {
                            assert!(outcome.err().unwrap().starts_with(
                                if initial == "resume_rejected" {
                                    "OPENCODE_SESSION_RESUME_UNCONFIRMED"
                                } else if initial == "canceled_at_gate" {
                                    "OPENCODE_SESSION_PROMPT_NOT_AUTHORIZED"
                                } else if initial.starts_with("model_reset") {
                                    "OPENCODE_NATIVE_MODEL_UNCONFIRMED"
                                } else if setter {
                                    "OPENCODE_NATIVE_MODE_UNCONFIRMED"
                                } else {
                                    "OPENCODE_NATIVE_MODE_UNAVAILABLE"
                                }
                            ));
                        }
                        assert_eq!(methods, expected, "{initial}");
                    } else {
                        assert_eq!(methods, ["initialize"]);
                        assert_eq!(outcome.err().unwrap(), "ACP_OPENCODE_ADAPTER_UNSUPPORTED");
                    }
                }
            }
        }
    }
}
