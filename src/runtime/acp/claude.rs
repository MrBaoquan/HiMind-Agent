//! Permission mapping for the pinned Claude ACP adapter, not a second runtime.
//! ACP 0.78.0 / SDK 0.3.270 receipts and source mapping: long-task R216–R219.
//! Read-only mirrors session_service/runtime/claude_{access,wire}.rs. Full
//! Access retains the native tool/integration defaults and is not a cwd sandbox.
use agent_client_protocol::schema::v1::{
    Implementation, NewSessionRequest, SessionConfigId, SessionConfigOption,
};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    ReadOnly,
    FullAccess,
}

impl Access {
    pub(super) fn for_workflow(
        provider: &str,
        access: Option<&str>,
    ) -> Result<Option<Self>, String> {
        if provider != "acp.claude" {
            return Ok(None);
        }
        match access {
            None => Ok(None), // Legacy/catalog callers do not gain native access.
            Some("read_only") => Ok(Some(Self::ReadOnly)),
            Some("full_access") => Ok(Some(Self::FullAccess)),
            Some("workspace_write") => Err("ACP_CLAUDE_WORKSPACE_SANDBOX_UNAVAILABLE".into()),
            _ => Err("ACP_CLAUDE_EXECUTION_ACCESS_INVALID".into()),
        }
    }

    pub(super) fn validate_agent(self, info: Option<&Implementation>) -> Result<(), String> {
        // Read-only uses this adapter's provider-specific SDK options. An unknown
        // adapter/version may ignore them; do not run a prompt on that assumption.
        if info.is_some_and(|info| {
            info.name == "@agentclientprotocol/claude-agent-acp" && info.version == "0.78.0"
        }) {
            Ok(())
        } else {
            Err("ACP_CLAUDE_ADAPTER_UNSUPPORTED".into())
        }
    }

    pub(super) fn prepare_session(self, request: NewSessionRequest) -> NewSessionRequest {
        if self == Self::FullAccess {
            return request;
        }
        // This is a per-session SDK policy, never a user-settings file edit.
        // Empty ACP mcpServers alone does not suppress native configured MCP.
        let meta = json!({"claudeCode":{"options":{
            "tools":["Read","Glob","Grep"],
            "allowedTools":["Read","Glob","Grep"],
            "allowDangerouslySkipPermissions":false,
            "settingSources":["user"],
            "strictMcpConfig":true,
            "skills":[],
            "settings":{"disableAllHooks":true},
            "extraArgs":{"no-chrome":null,"disable-slash-commands":null}
        }}});
        request
            .mcp_servers(vec![])
            .meta(meta.as_object().expect("literal object").clone())
    }
}

pub(super) struct Selection {
    pub config_id: SessionConfigId,
    pub target: String,
    current: String,
}

pub(super) fn select(
    options: Option<&[SessionConfigOption]>,
    access: Access,
) -> Result<Selection, String> {
    const UNAVAILABLE: &str = "ACP_CLAUDE_NATIVE_MODE_UNAVAILABLE";
    let mut modes = options.unwrap_or_default().iter().filter_map(|option| {
        let value = serde_json::to_value(option).ok()?;
        (value["id"] == "mode" || value["category"] == "mode").then_some((option, value))
    });
    let (option, mode) = modes.next().ok_or(UNAVAILABLE)?;
    if modes.next().is_some() || mode["id"] != "mode" || mode["type"] != "select" {
        return Err(UNAVAILABLE.into());
    }
    let choices = mode["options"].as_array().ok_or(UNAVAILABLE)?;
    let mut targets = choices.iter().filter(|choice| match access {
        Access::FullAccess => {
            choice.pointer("/_meta/kind").and_then(Value::as_str) == Some("full_access")
        }
        Access::ReadOnly => {
            choice["value"] == "default"
                && choice.pointer("/_meta/kind").and_then(Value::as_str) == Some("standard")
        }
    });
    let target = targets
        .next()
        .and_then(|choice| choice["value"].as_str())
        .filter(|target| !target.is_empty())
        .ok_or(UNAVAILABLE)?;
    if targets.next().is_some()
        || choices
            .iter()
            .filter(|choice| choice["value"] == target)
            .count()
            != 1
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(Selection {
        config_id: option.id.clone(),
        target: target.into(),
        current: mode["currentValue"].as_str().ok_or(UNAVAILABLE)?.into(),
    })
}

pub(super) fn confirm(
    options: &[SessionConfigOption],
    access: Access,
    requested: &Selection,
) -> Result<String, String> {
    const UNCONFIRMED: &str = "ACP_CLAUDE_NATIVE_MODE_UNCONFIRMED";
    let applied = select(Some(options), access).map_err(|_| UNCONFIRMED)?;
    if applied.config_id != requested.config_id
        || applied.target != requested.target
        || applied.current != requested.target
    {
        return Err(UNCONFIRMED.into());
    }
    Ok(applied.current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes(current: &str) -> Vec<SessionConfigOption> {
        serde_json::from_value(json!([{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":current,"options":[
            {"value":"default","name":"Manual","_meta":{"kind":"standard"}},
            {"value":"bypassPermissions","name":"Bypass permissions","_meta":{"kind":"full_access"}}
        ]}])).unwrap()
    }

    #[test]
    fn only_explicit_claude_workflow_access_selects_native_policy() {
        assert_eq!(Access::for_workflow("acp.claude", None).unwrap(), None);
        assert_eq!(
            Access::for_workflow("acp.opencode", Some("full_access")).unwrap(),
            None
        );
        assert_eq!(
            Access::for_workflow("acp.claude", Some("read_only")).unwrap(),
            Some(Access::ReadOnly)
        );
        assert_eq!(
            Access::for_workflow("acp.claude", Some("full_access")).unwrap(),
            Some(Access::FullAccess)
        );
        assert_eq!(
            Access::for_workflow("acp.claude", Some("workspace_write")).unwrap_err(),
            "ACP_CLAUDE_WORKSPACE_SANDBOX_UNAVAILABLE"
        );
        assert!(Access::for_workflow("acp.claude", Some("bypassPermissions")).is_err());
    }

    #[test]
    fn provider_specific_readonly_options_require_the_verified_adapter() {
        for access in [Access::ReadOnly, Access::FullAccess] {
            assert!(access.validate_agent(None).is_err());
            assert!(access
                .validate_agent(Some(&Implementation::new("another", "0.78.0")))
                .is_err());
            assert!(access
                .validate_agent(Some(&Implementation::new(
                    "@agentclientprotocol/claude-agent-acp",
                    "0.79.0"
                )))
                .is_err());
            assert!(access
                .validate_agent(Some(&Implementation::new(
                    "@agentclientprotocol/claude-agent-acp",
                    "0.78.0"
                )))
                .is_ok());
        }
    }

    #[test]
    fn readonly_limits_native_tools_and_integrations_without_changing_full_access() {
        let request: NewSessionRequest = serde_json::from_value(json!({"cwd":"C:/test","mcpServers":[{"name":"himind","command":"agent","args":[],"env":[]}]})).unwrap();
        let full =
            serde_json::to_value(Access::FullAccess.prepare_session(request.clone())).unwrap();
        assert_eq!(full["mcpServers"].as_array().unwrap().len(), 1);
        assert!(full["_meta"].is_null());
        let readonly = serde_json::to_value(Access::ReadOnly.prepare_session(request)).unwrap();
        assert_eq!(readonly["mcpServers"], json!([]));
        let options = &readonly["_meta"]["claudeCode"]["options"];
        assert_eq!(options["tools"], json!(["Read", "Glob", "Grep"]));
        assert_eq!(options["allowedTools"], options["tools"]);
        assert_eq!(options["allowDangerouslySkipPermissions"], false);
        assert_eq!(options["strictMcpConfig"], true);
        assert_eq!(options["settingSources"], json!(["user"]));
        assert_eq!(options["settings"]["disableAllHooks"], true);
        assert_eq!(options["skills"], json!([]));
        assert!(options["extraArgs"].get("no-chrome").is_some());
        assert!(options["extraArgs"].get("disable-slash-commands").is_some());
    }

    #[test]
    fn full_access_uses_advertised_kind_and_readonly_never_inherits_bypass() {
        let options = modes("bypassPermissions");
        assert_eq!(
            select(Some(&options), Access::FullAccess).unwrap().target,
            "bypassPermissions"
        );
        assert_eq!(
            select(Some(&options), Access::ReadOnly).unwrap().target,
            "default"
        );
        assert!(select(None, Access::ReadOnly).is_err());
        let mut duplicate = options.clone();
        duplicate.push(options[0].clone());
        assert!(select(Some(&duplicate), Access::FullAccess).is_err());
        let misleading: Vec<SessionConfigOption> = serde_json::from_value(json!([{"id":"mode","name":"Full Access","type":"select","currentValue":"auto","options":[{"value":"auto","name":"Full Access","_meta":{"kind":"standard"}}]}])).unwrap();
        assert!(select(Some(&misleading), Access::FullAccess).is_err());
    }

    #[test]
    fn missing_changed_or_ambiguous_mode_receipt_cannot_confirm_access() {
        let requested = select(Some(&modes("default")), Access::FullAccess).unwrap();
        assert_eq!(
            confirm(&modes("bypassPermissions"), Access::FullAccess, &requested).unwrap(),
            "bypassPermissions"
        );
        assert!(confirm(&[], Access::FullAccess, &requested).is_err());
        assert!(confirm(&modes("default"), Access::FullAccess, &requested).is_err());
        let mut duplicate = modes("bypassPermissions");
        duplicate.push(duplicate[0].clone());
        assert!(confirm(&duplicate, Access::FullAccess, &requested).is_err());
        let requested = select(Some(&modes("bypassPermissions")), Access::ReadOnly).unwrap();
        assert!(confirm(&modes("bypassPermissions"), Access::ReadOnly, &requested).is_err());
        assert_eq!(
            confirm(&modes("default"), Access::ReadOnly, &requested).unwrap(),
            "default"
        );
    }

    #[test]
    fn shared_driver_never_prompts_on_unconfirmed_native_access() {
        use super::super::{
            drive_session, AcpAttribution, AcpSessionPlan, AcpSessionShared, AcpTrace,
            AcpTraceMode, PermissionPolicy,
        };
        use agent_client_protocol::{Client, Lines};
        use futures::{channel::mpsc, future::Either, SinkExt, StreamExt};
        use std::{io, path::PathBuf, sync::Arc, time::Duration};

        let full = Access::FullAccess;
        let readonly = Access::ReadOnly;
        let full_ack = json!({"configOptions":modes("bypassPermissions")});
        let read_ack = json!({"configOptions":modes("default")});
        let mut wrong_id = serde_json::to_value(modes("bypassPermissions")).unwrap();
        wrong_id[0]["id"] = json!("foreign");
        wrong_id[0]["category"] = Value::Null;
        let mut duplicate = modes("bypassPermissions");
        duplicate.push(duplicate[0].clone());
        // name, access, initial mode, setter response, prompt allowed
        let cases = [
            ("full", full, "default", full_ack.clone(), true),
            (
                "already full still requires receipt",
                full,
                "bypassPermissions",
                full_ack.clone(),
                true,
            ),
            (
                "readonly cannot inherit bypass",
                readonly,
                "bypassPermissions",
                read_ack.clone(),
                true,
            ),
            (
                "already readonly still requires receipt",
                readonly,
                "default",
                read_ack,
                true,
            ),
            ("missing receipt", full, "default", json!({}), false),
            (
                "wrong config",
                full,
                "default",
                json!({"configOptions":wrong_id}),
                false,
            ),
            (
                "wrong kind",
                full,
                "default",
                json!({"configOptions":[{"id":"mode","name":"Toggle","type":"boolean","currentValue":true}]}),
                false,
            ),
            (
                "duplicate config",
                full,
                "default",
                json!({"configOptions":duplicate}),
                false,
            ),
            (
                "unchanged",
                full,
                "default",
                json!({"configOptions":modes("default")}),
                false,
            ),
            (
                "readonly still bypass",
                readonly,
                "bypassPermissions",
                full_ack.clone(),
                false,
            ),
            (
                "setter rejected",
                full,
                "default",
                json!({"error":{"code":-32000,"message":"native policy rejected"}}),
                false,
            ),
            ("model before permission", full, "default", full_ack, true),
        ];
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        for (case, access, initial, response, prompt_allowed) in cases {
            let model_change = case == "model before permission";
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
                prompt: "synthetic permissions test".into(),
                policy: if access == readonly {
                    PermissionPolicy::Deny
                } else {
                    PermissionPolicy::AllowOnce
                },
                attribution: AcpAttribution {
                    provider: "acp.claude".into(),
                    run_id: case.into(),
                },
                mcp: None,
                requested_model: model_change.then(|| "new-model".into()),
                native_access: Some(super::super::workflow_access::Access::Claude(access)),
                prepared_opencode_session: None,
                purpose: super::super::AcpSessionPurpose::Execute,
                workflow_executor: None,
            };
            let model_option = |current| json!({"id":"model","name":"Model","category":"model","type":"select","currentValue":current,"options":[{"value":"old-model","name":"Old"},{"value":"new-model","name":"New"}]});
            let mut methods = Vec::new();
            let result=runtime.block_on(async {
                let client=Client.builder().connect_with(transport,async |cx| {Ok(drive_session(&cx,&shared,&trace,&plan).await)});
                let peer=async {
                    while let Some(line)=requests.next().await {
                        let request:Value=serde_json::from_str(&line).unwrap();
                        let method=request["method"].as_str().unwrap();
                        methods.push(if method=="session/set_config_option" {format!("{method}:{}",request["params"]["configId"].as_str().unwrap())} else {method.into()});
                        let payload=match method {
                            "initialize"=>json!({"protocolVersion":1,"agentInfo":{"name":"@agentclientprotocol/claude-agent-acp","version":"0.78.0"}}),
                            "session/new"=>{
                                if access==readonly {
                                    assert_eq!(request["params"]["mcpServers"],json!([]));
                                    assert_eq!(request.pointer("/params/_meta/claudeCode/options/tools"),Some(&json!(["Read","Glob","Grep"])));
                                    assert_eq!(request.pointer("/params/_meta/claudeCode/options/allowDangerouslySkipPermissions"),Some(&json!(false)));
                                } else {assert!(request["params"]["_meta"].is_null());}
                                let mut options=serde_json::to_value(modes(initial)).unwrap().as_array().unwrap().clone();
                                if model_change {options.push(model_option("old-model"));}
                                json!({"sessionId":"owned-session","configOptions":options})
                            },
                            "session/set_config_option"=>{
                                assert_eq!(request["params"]["sessionId"],"owned-session");
                                if request["params"]["configId"]=="model" {
                                    assert!(model_change);assert_eq!(request["params"]["value"],"new-model");
                                    let mut options=serde_json::to_value(modes(initial)).unwrap().as_array().unwrap().clone();options.push(model_option("new-model"));
                                    json!({"configOptions":options})
                                } else {
                                    assert_eq!(request["params"]["configId"],"mode");
                                    assert_eq!(request["params"]["value"],if access==readonly {"default"} else {"bypassPermissions"});
                                    response.clone()
                                }
                            },
                            "session/prompt"=>{assert!(prompt_allowed,"{case}: unsafe prompt");json!({"stopReason":"end_turn"})},
                            _=>panic!("{case}: unexpected {method}"),
                        };
                        let frame=if payload.get("error").is_some() {json!({"jsonrpc":"2.0","id":request["id"],"error":payload["error"]})} else {json!({"jsonrpc":"2.0","id":request["id"],"result":payload})};
                        answers.unbounded_send(Ok(frame.to_string())).unwrap();
                    }
                };
                futures::pin_mut!(client,peer);
                match tokio::time::timeout(Duration::from_secs(5),futures::future::select(client,peer)).await.expect("ACP permission dialogue timed out") {
                    Either::Left((result,_))=>result.unwrap(),
                    Either::Right(((),_))=>panic!("{case}: transport ended prematurely"),
                }
            });
            let mut expected = vec!["initialize", "session/new"];
            if model_change {
                expected.push("session/set_config_option:model");
            }
            expected.push("session/set_config_option:mode");
            if prompt_allowed {
                expected.push("session/prompt");
                assert_eq!(
                    result.unwrap().native_permission_mode.as_deref(),
                    Some(if access == readonly {
                        "default"
                    } else {
                        "bypassPermissions"
                    })
                );
            } else {
                let Err(error) = result else {
                    panic!("{case}: unconfirmed permission accepted")
                };
                assert!(
                    error.starts_with("ACP_CLAUDE_NATIVE_MODE_UNCONFIRMED"),
                    "{case}: {error}"
                );
            }
            assert_eq!(
                methods, expected,
                "{case}: no setter retry or premature prompt"
            );
        }
    }
}
