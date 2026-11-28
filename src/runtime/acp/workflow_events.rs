//! Durable observations for one host-reserved Workflow ACP invocation.
//! Reuses the existing append-only journal; never owns launch, retry or recovery.
use crate::runtime::codex_native_events::{
    self as events, ContentDigest, EventKind, ItemKind, ItemStatus, Journal, Observation,
};
use serde_json::Value;
use std::{collections::BTreeMap, error::Error, path::Path};

#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub(crate) provider: String,
    pub(crate) identity: String,
}

impl Binding {
    /// A locator, not an authority token. Workflow callers prove their original
    /// active attempt through WorkflowStepAttempt::require_active. Initial plan
    /// callers hold the Mission plan lock and its durable fresh planning intent.
    pub(crate) fn new(
        provider: &str,
        run: &str,
        step: &str,
        attempt: u32,
    ) -> Result<Self, Box<dyn Error>> {
        if !matches!(
            provider,
            "acp.opencode" | "acp.claude" | "acp.deepseek-harness"
        ) || run.is_empty()
            || step.is_empty()
            || run.len() > 512
            || step.len() > 160
            || attempt == 0
            || run.chars().chain(step.chars()).any(char::is_control)
        {
            return Err("ACP_NATIVE_EVENTS_ATTEMPT_INVALID".into());
        }
        Ok(Self {
            provider: provider.into(),
            identity: format!("{run}:{step}:{attempt}"),
        })
    }
}

pub(super) struct Recorder {
    journal: Journal,
    provider: String,
    session: Option<String>,
    prompt_rpc: Option<Value>,
    prompt_dispatched: bool,
    item_kinds: BTreeMap<String, ItemKind>,
}

impl Recorder {
    pub(super) fn begin(binding: &Binding) -> Result<Self, Box<dyn Error>> {
        Self::begin_at(&crate::store::paths::agent_home(), binding)
    }

    fn begin_at(root: &Path, binding: &Binding) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            journal: Journal::begin_acp(root, &binding.identity, &binding.provider)?,
            provider: binding.provider.clone(),
            session: None,
            prompt_rpc: None,
            prompt_dispatched: false,
            item_kinds: BTreeMap::new(),
        })
    }

    pub(super) fn bind_session(&mut self, session: &str) -> Result<(), String> {
        let session =
            events::native_identifier(Some(session)).ok_or("ACP_NATIVE_EVENTS_SESSION_INVALID")?;
        if self.session.is_some() {
            return Err("ACP_NATIVE_EVENTS_SESSION_ALREADY_BOUND".into());
        }
        // No native ACP turn ID is invented. The header carries the host attempt,
        // native_thread_id denotes the actual ACP session in this ACP schema.
        self.session = Some(session.clone());
        self.append(
            EventKind::SessionStarted,
            None,
            None,
            None,
            None,
            session.as_bytes(),
        )
    }

    pub(super) fn outgoing(&mut self, frame: &Value, raw: &[u8]) -> Result<(), String> {
        if frame["method"] != "session/prompt"
            || frame["params"]["sessionId"].as_str() != self.session.as_deref()
        {
            return Ok(());
        }
        let id = frame
            .get("id")
            .filter(|v| v.is_number() || v.is_string())
            .ok_or("ACP_NATIVE_EVENTS_PROMPT_ID_MISSING")?;
        if self.prompt_dispatched {
            return Err("ACP_NATIVE_EVENTS_DUPLICATE_PROMPT".into());
        }
        self.append(EventKind::PromptRequested, None, None, None, None, raw)?;
        self.prompt_rpc = Some(id.clone());
        self.prompt_dispatched = true;
        Ok(())
    }

    pub(super) fn incoming(&mut self, frame: &Value, raw: &[u8]) -> Result<(), String> {
        if !self.prompt_dispatched {
            return Ok(());
        }
        if frame["method"] == "session/update" {
            if frame["params"]["sessionId"].as_str() != self.session.as_deref() {
                return Ok(());
            }
            let update = &frame["params"]["update"];
            let event = match update["sessionUpdate"].as_str() {
                Some("tool_call") => EventKind::ItemStarted,
                Some("tool_call_update") => EventKind::ItemUpdated,
                // Arbitrary text/output is represented only by the record digest.
                _ => EventKind::Other,
            };
            let tool = matches!(event, EventKind::ItemStarted | EventKind::ItemUpdated);
            let id = tool
                .then(|| events::native_identifier(update["toolCallId"].as_str()))
                .flatten();
            let kind = if tool {
                let observed = match update["kind"].as_str() {
                    Some("execute") => Some(ItemKind::CommandExecution),
                    // The official Harness ACP peer reports its native PowerShell
                    // tool as other/pwsh. Require its provider and command input;
                    // arbitrary other tools must not become command observations.
                    Some("other")
                        if self.provider == super::deepseek_harness::PROVIDER
                            && update["title"].as_str() == Some("pwsh")
                            && update
                                .pointer("/rawInput/command")
                                .and_then(Value::as_str)
                                .is_some_and(|command| {
                                    !command.trim().is_empty() && command.len() <= 64 * 1024
                                }) =>
                    {
                        Some(ItemKind::CommandExecution)
                    }
                    Some("edit" | "delete" | "move") => Some(ItemKind::FileChange),
                    // ACP search may be local; do not claim a web request.
                    Some("search") => Some(ItemKind::Other),
                    Some(_) => Some(ItemKind::Other),
                    None => None,
                };
                let kind = observed
                    .or_else(|| id.as_ref().and_then(|id| self.item_kinds.get(id).cloned()))
                    .unwrap_or(ItemKind::Other);
                if let Some(id) = &id {
                    self.item_kinds.insert(id.clone(), kind.clone());
                }
                Some(kind)
            } else {
                None
            };
            let status = match update["status"].as_str() {
                Some("pending" | "in_progress") => Some(ItemStatus::InProgress),
                Some("completed") => Some(ItemStatus::Completed),
                Some("failed") => Some(ItemStatus::Failed),
                Some(_) => Some(ItemStatus::Other),
                None => None,
            };
            let command = update
                .pointer("/rawInput/command")
                .and_then(Value::as_str)
                .filter(|s| s.len() <= 64 * 1024)
                .map(|s| ContentDigest::of(s.as_bytes()));
            return self.append(event, kind, status, id, command, raw);
        }
        if frame.get("method").is_none()
            && frame.get("id").is_some()
            && frame.get("id") == self.prompt_rpc.as_ref()
        {
            let event = if frame.get("error").is_some() {
                Some(EventKind::PromptFailed)
            } else {
                match frame.pointer("/result/stopReason").and_then(Value::as_str) {
                    Some("cancelled") => Some(EventKind::PromptFailed),
                    Some("end_turn" | "max_tokens" | "max_turn_requests" | "refusal") => {
                        Some(EventKind::PromptCompleted)
                    }
                    _ => None,
                }
            };
            if let Some(event) = event {
                self.append(event, None, None, None, None, raw)?;
                self.prompt_rpc = None;
            }
        }
        Ok(())
    }

    fn append(
        &mut self,
        event_kind: EventKind,
        item_kind: Option<ItemKind>,
        status: Option<ItemStatus>,
        native_item_id: Option<String>,
        command: Option<ContentDigest>,
        raw: &[u8],
    ) -> Result<(), String> {
        if raw.len() > 64 * 1024 * 1024 {
            return Err("ACP_NATIVE_EVENTS_RECORD_TOO_LARGE".into());
        }
        self.journal
            .append(Observation {
                event_kind,
                item_kind,
                status,
                native_thread_id: self.session.clone(),
                native_turn_id: None,
                native_item_id,
                exit_code: None,
                command,
                record: ContentDigest::of(raw),
            })
            .map_err(|error| format!("ACP_NATIVE_EVENTS_PERSIST_FAILED: {error}"))
    }

    pub(super) fn summary(&self) -> Value {
        self.journal.summary()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn root() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("acp-workflow-events-{}", rand::random::<u64>()))
    }
    fn incoming(rec: &mut Recorder, v: Value) {
        rec.incoming(&v, &serde_json::to_vec(&v).unwrap()).unwrap();
    }
    fn outgoing(rec: &mut Recorder, v: Value) {
        rec.outgoing(&v, &serde_json::to_vec(&v).unwrap()).unwrap();
    }
    #[test]
    fn journal_isolated_by_provider_attempt_and_legacy_codex_bytes() {
        let root = root();
        let id = "run:STEP:1";
        let codex = Journal::begin(&root, id, "").unwrap();
        let old = codex.summary();
        assert!(old.get("runtime_provider").is_none());
        for provider in ["acp.opencode", "acp.claude", "acp.deepseek-harness"] {
            let journal = Journal::begin_acp(&root, id, provider).unwrap();
            assert_eq!(journal.summary()["runtime_provider"], provider);
            assert!(Journal::begin_acp(&root, id, provider).is_err());
        }
        assert!(Journal::begin_acp(&root, id, "acp.other").is_err());
        let page = events::read_after(&root, id, 0, 10).unwrap();
        assert_eq!(page.schema_version, "codex_native_events.v1");
        assert!(serde_json::to_value(page)
            .unwrap()
            .get("runtime_provider")
            .is_none());
        for provider in ["acp.opencode", "acp.claude", "acp.deepseek-harness"] {
            let page = events::read_after_acp(&root, id, provider, 0, 10).unwrap();
            assert_eq!(page.schema_version, "acp_native_events.v1");
            assert_eq!(page.runtime_provider.as_deref(), Some(provider));
        }
        assert!(events::read_after_acp(&root, "run:STEP:2", "acp.opencode", 0, 10).is_err());
        assert_eq!(std::fs::read_to_string(old["journal_path"].as_str().unwrap()).unwrap(),"{\"schema_version\":\"codex_native_events.v1\",\"run_id\":\"run:STEP:1\",\"resumed_session_id\":null}\n");
        drop(codex);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn persisted_paging_binds_session_prompt_and_tools_without_raw_output_or_native_turn_claim() {
        let root = root();
        let binding = Binding::new("acp.opencode", "run", "STEP", 1).unwrap();
        let mut rec = Recorder::begin_at(&root, &binding).unwrap();
        incoming(
            &mut rec,
            json!({"method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call","toolCallId":"early"}}}),
        );
        rec.bind_session("session").unwrap();
        outgoing(
            &mut rec,
            json!({"id":17,"method":"session/prompt","params":{"sessionId":"session","prompt":[{"text":"PRIVATE_PROMPT"}]}}),
        );
        incoming(
            &mut rec,
            json!({"method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"tool_call","toolCallId":"wrong"}}}),
        );
        incoming(
            &mut rec,
            json!({"id":99,"result":{"stopReason":"end_turn"}}),
        );
        incoming(
            &mut rec,
            json!({"method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call","toolCallId":"tool-1","kind":"execute","status":"in_progress","rawInput":{"command":"PRIVATE_COMMAND"},"content":[{"text":"PRIVATE_OUTPUT"}]}}}),
        );
        let first =
            events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 2).unwrap();
        assert!(first.has_more);
        assert_eq!(first.next_sequence, 2);
        assert_eq!(first.last_sequence, 3);
        assert_eq!(first.evidence.unwrap().unfinished_command_count, 1);
        incoming(
            &mut rec,
            json!({"method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call_update","toolCallId":"tool-1","status":"completed"}}}),
        );
        incoming(
            &mut rec,
            json!({"id":17,"result":{"stopReason":"end_turn","private":"PRIVATE_RESULT"}}),
        );
        incoming(
            &mut rec,
            json!({"id":17,"result":{"stopReason":"end_turn"}}),
        );
        let summary = rec.summary();
        drop(rec);
        let tail = events::read_after_acp(
            &root,
            &binding.identity,
            &binding.provider,
            first.next_sequence,
            10,
        )
        .unwrap();
        assert_eq!(tail.events.len(), 3);
        assert_eq!(tail.last_sequence, 5);
        assert!(!tail.has_more);
        assert!(tail
            .events
            .iter()
            .all(|e| e.observation.native_turn_id.is_none()));
        let evidence = tail.evidence.unwrap();
        assert_eq!(evidence.unfinished_command_count, 0);
        assert_eq!(evidence.terminal_event_count, 1);
        assert_eq!(evidence.terminal_observation, "completed");
        assert!(
            !evidence.business_completion_proven
                && !evidence.automatic_retry_allowed
                && !evidence.native_stop_proven
        );
        let raw = std::fs::read_to_string(summary["journal_path"].as_str().unwrap()).unwrap();
        for secret in [
            "PRIVATE_PROMPT",
            "PRIVATE_COMMAND",
            "PRIVATE_OUTPUT",
            "PRIVATE_RESULT",
            "other",
            "wrong",
            "early",
        ] {
            assert!(!raw.contains(secret), "{secret}");
        }
        assert!(events::read_after_acp(&root, &binding.identity, "acp.claude", 0, 10).is_err());
        assert!(
            events::read_after_acp(&root, &binding.identity, &binding.provider, 6, 10).is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn harness_pwsh_commands_keep_identity_through_completion_without_exposing_content() {
        for status in ["completed", "failed"] {
            let root = root();
            let binding = Binding::new("acp.deepseek-harness", status, "STEP", 1).unwrap();
            let mut rec = Recorder::begin_at(&root, &binding).unwrap();
            rec.bind_session("harness-session").unwrap();
            outgoing(
                &mut rec,
                json!({"id":17,"method":"session/prompt","params":{"sessionId":"harness-session"}}),
            );
            incoming(
                &mut rec,
                json!({"method":"session/update","params":{"sessionId":"harness-session","update":{"sessionUpdate":"tool_call","toolCallId":"native-pwsh","kind":"other","title":"pwsh","status":"in_progress","rawInput":{"command":"PRIVATE_HARNESS_COMMAND"}}}}),
            );
            let pending =
                events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 20).unwrap();
            assert_eq!(
                pending.evidence.as_ref().unwrap().unfinished_command_count,
                1
            );
            assert!(matches!(
                pending.events[2].observation.item_kind.as_ref(),
                Some(ItemKind::CommandExecution)
            ));
            assert_eq!(
                pending.events[2]
                    .observation
                    .command
                    .as_ref()
                    .unwrap()
                    .sha256,
                ContentDigest::of(b"PRIVATE_HARNESS_COMMAND").sha256
            );
            incoming(
                &mut rec,
                json!({"method":"session/update","params":{"sessionId":"foreign-session","update":{"sessionUpdate":"tool_call_update","toolCallId":"native-pwsh","status":"completed"}}}),
            );
            assert_eq!(
                events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 20)
                    .unwrap()
                    .last_sequence,
                3
            );
            incoming(
                &mut rec,
                json!({"method":"session/update","params":{"sessionId":"harness-session","update":{"sessionUpdate":"tool_call_update","toolCallId":"native-pwsh","status":status,"content":[{"type":"content","content":{"type":"text","text":"PRIVATE_HARNESS_OUTPUT"}}]}}}),
            );
            incoming(
                &mut rec,
                json!({"id":17,"result":{"stopReason":"end_turn"}}),
            );
            let summary = rec.summary();
            drop(rec);
            let page =
                events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 20).unwrap();
            let command_events: Vec<_> = page
                .events
                .iter()
                .filter(|e| {
                    matches!(
                        e.observation.item_kind.as_ref(),
                        Some(ItemKind::CommandExecution)
                    )
                })
                .collect();
            assert_eq!(command_events.len(), 2);
            assert!(command_events
                .iter()
                .all(|e| e.observation.native_item_id.as_deref() == Some("native-pwsh")));
            assert_eq!(
                serde_json::to_value(&command_events[1].observation).unwrap()["status"],
                status
            );
            assert!(command_events[1].observation.command.is_none());
            assert!(command_events
                .iter()
                .all(|e| e.observation.exit_code.is_none()));
            let evidence = page.evidence.unwrap();
            assert_eq!(evidence.unfinished_command_count, 0);
            assert_eq!(evidence.terminal_observation, "completed");
            assert!(
                !evidence.automatic_retry_allowed
                    && !evidence.native_stop_proven
                    && !evidence.business_completion_proven
            );
            let raw = std::fs::read_to_string(summary["journal_path"].as_str().unwrap()).unwrap();
            assert!(
                !raw.contains("PRIVATE_HARNESS_COMMAND") && !raw.contains("PRIVATE_HARNESS_OUTPUT")
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn harness_command_recognition_rejects_unrelated_tools_providers_and_invalid_inputs() {
        for (case, provider, title, input) in [
            (
                "opencode",
                "acp.opencode",
                "pwsh",
                json!({"command":"PRIVATE_COMMAND"}),
            ),
            (
                "claude",
                "acp.claude",
                "pwsh",
                json!({"command":"PRIVATE_COMMAND"}),
            ),
            (
                "read",
                "acp.deepseek-harness",
                "read",
                json!({"command":"PRIVATE_COMMAND"}),
            ),
            (
                "case",
                "acp.deepseek-harness",
                "Pwsh",
                json!({"command":"PRIVATE_COMMAND"}),
            ),
            (
                "space",
                "acp.deepseek-harness",
                "pwsh ",
                json!({"command":"PRIVATE_COMMAND"}),
            ),
            ("missing", "acp.deepseek-harness", "pwsh", json!({})),
            (
                "empty",
                "acp.deepseek-harness",
                "pwsh",
                json!({"command":"  "}),
            ),
            (
                "not-string",
                "acp.deepseek-harness",
                "pwsh",
                json!({"command":17}),
            ),
            (
                "too-long",
                "acp.deepseek-harness",
                "pwsh",
                json!({"command":"x".repeat(64*1024+1)}),
            ),
        ] {
            let root = root();
            let binding = Binding::new(provider, case, "STEP", 1).unwrap();
            let mut rec = Recorder::begin_at(&root, &binding).unwrap();
            rec.bind_session("session").unwrap();
            outgoing(
                &mut rec,
                json!({"id":1,"method":"session/prompt","params":{"sessionId":"session"}}),
            );
            incoming(
                &mut rec,
                json!({"method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call","toolCallId":"other-tool","kind":"other","title":title,"status":"in_progress","rawInput":input}}}),
            );
            drop(rec);
            let page =
                events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 20).unwrap();
            assert!(
                matches!(
                    page.events[2].observation.item_kind.as_ref(),
                    Some(ItemKind::Other)
                ),
                "{case}"
            );
            assert_eq!(page.evidence.unwrap().unfinished_command_count, 0, "{case}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn original_harness_other_journal_is_neither_reclassified_nor_replayed() {
        let root = root();
        let binding = Binding::new("acp.deepseek-harness", "legacy", "STEP", 1).unwrap();
        let mut journal = Journal::begin_acp(&root, &binding.identity, &binding.provider).unwrap();
        journal
            .append(Observation {
                event_kind: EventKind::ItemStarted,
                item_kind: Some(ItemKind::Other),
                status: Some(ItemStatus::InProgress),
                native_thread_id: Some("legacy-session".into()),
                native_turn_id: None,
                native_item_id: Some("legacy-pwsh".into()),
                exit_code: None,
                command: Some(ContentDigest::of(b"PRIVATE_LEGACY_COMMAND")),
                record: ContentDigest::of(b"original legacy record"),
            })
            .unwrap();
        let file = journal.summary()["journal_path"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(journal);
        let before = std::fs::read(&file).unwrap();
        for _ in 0..2 {
            let page =
                events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 20).unwrap();
            assert!(matches!(
                page.events[0].observation.item_kind.as_ref(),
                Some(ItemKind::Other)
            ));
            assert_eq!(page.evidence.unwrap().unfinished_command_count, 0);
            assert!(Recorder::begin_at(&root, &binding).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), before);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn malformed_identity_duplicate_prompt_and_failed_response_are_not_replays() {
        for (provider, run, step, attempt) in [
            ("acp.other", "run", "STEP", 1),
            ("acp.opencode", "", "STEP", 1),
            ("acp.opencode", "run", "STEP", 0),
            ("acp.opencode", "run\n", "STEP", 1),
        ] {
            assert!(Binding::new(provider, run, step, attempt).is_err());
        }
        let root = root();
        let binding = Binding::new("acp.opencode", "run", "STEP", 1).unwrap();
        let mut rec = Recorder::begin_at(&root, &binding).unwrap();
        assert!(rec.bind_session("bad\n").is_err());
        rec.bind_session("session").unwrap();
        assert!(rec.bind_session("other").is_err());
        let prompt =
            json!({"id":"rpc-1","method":"session/prompt","params":{"sessionId":"session"}});
        outgoing(&mut rec, prompt.clone());
        assert!(rec.outgoing(&prompt, b"duplicate").is_err());
        incoming(
            &mut rec,
            json!({"id":"rpc-1","error":{"code":-32000,"message":"PRIVATE_ERROR"}}),
        );
        drop(rec);
        let p = events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 10).unwrap();
        assert_eq!(p.events.len(), 3);
        assert_eq!(p.evidence.unwrap().terminal_observation, "failed");
        assert!(Recorder::begin_at(&root, &binding).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn actual_acp_transport_persists_with_trace_off_and_refuses_prompt_on_write_failure() {
        use super::super::{
            AcpAttribution, AcpProcess, AcpProfile, AcpSessionPlan, AcpTrace, AcpTraceMode,
            PermissionPolicy,
        };
        use std::{path::PathBuf, time::Duration};
        for fail in [false, true] {
            let root = root();
            let binding = Binding::new("acp.opencode", "fixture", "STEP", 1).unwrap();
            let mut recorder = Recorder::begin_at(&root, &binding).unwrap();
            if fail {
                recorder.journal.force_write_failure();
            }
            let script = root.join("peer.mjs");
            std::fs::write(&script,r#"import readline from 'node:readline';import fs from 'node:fs';
const emit=v=>process.stdout.write(JSON.stringify(v)+'\n');
for await(const line of readline.createInterface({input:process.stdin})) {const r=JSON.parse(line);let result;
if(r.method==='initialize')result={protocolVersion:1,agentInfo:{name:'OpenCode',version:'2.4.0'}};
else if(r.method==='session/new')result={sessionId:'fixture-session',configOptions:[{id:'mode',name:'Mode',type:'select',currentValue:'build',options:[{value:'build',name:'Build'}]}]};
else if(r.method==='session/prompt'){fs.writeFileSync('prompt-received','yes');
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'foreign-session',update:{sessionUpdate:'tool_call',toolCallId:'foreign-tool',title:'ignored',kind:'execute',status:'in_progress'}}});
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'fixture-session',update:{sessionUpdate:'agent_message_chunk',messageId:'progress',content:{type:'text',text:'PRIVATE_PROGRESS'}}}});
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'fixture-session',update:{sessionUpdate:'tool_call',toolCallId:'fixture-tool',title:'Synthetic command',kind:'execute',status:'in_progress',rawInput:{command:'PRIVATE_COMMAND'}}}});
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'fixture-session',update:{sessionUpdate:'tool_call_update',toolCallId:'fixture-tool',status:'completed'}}});
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'fixture-session',update:{sessionUpdate:'agent_message_chunk',messageId:'final',content:{type:'text',text:'{"passed":'}}}});
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'fixture-session',update:{sessionUpdate:'agent_message_chunk',messageId:'final',content:{type:'text',text:'true}'}}}});
emit({jsonrpc:'2.0',method:'session/update',params:{sessionId:'foreign-session',update:{sessionUpdate:'agent_message_chunk',messageId:'foreign-message',content:{type:'text',text:'PRIVATE_FOREIGN'}}}});result={stopReason:'end_turn'};
}else continue;emit({jsonrpc:'2.0',id:r.id,result});}
"#).unwrap();
            let profile = AcpProfile {
                executable: "node".into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: Default::default(),
                version: "synthetic".into(),
                permission_policy: "deny".into(),
                source: "fixture".into(),
            };
            let plan = AcpSessionPlan {
                runtime_instance_id: None,
                workspace: root.clone(),
                prompt: "Synthetic transport only".into(),
                policy: PermissionPolicy::Deny,
                attribution: AcpAttribution {
                    provider: binding.provider.clone(),
                    run_id: "fixture".into(),
                },
                mcp: None,
                requested_model: None,
                native_access: Some(super::super::workflow_access::Access::OpenCode(
                    super::super::managed::ExecutionAccess::ReadOnly,
                    None,
                )),
                prepared_opencode_session: None,
                purpose: super::super::AcpSessionPurpose::Execute,
                workflow_executor: None,
            };
            let trace = AcpTrace {
                mode: AcpTraceMode::Off,
                path: PathBuf::new(),
            };
            let mut process =
                AcpProcess::spawn_observed(&profile, plan, trace, Some(recorder)).unwrap();
            let outcome = process.drive(Duration::from_secs(10), &mut || Ok(false));
            if fail {
                assert!(outcome.is_err());
                assert!(!root.join("prompt-received").exists());
                assert!(!process
                    .shared
                    .prompt_sent
                    .load(std::sync::atomic::Ordering::Acquire));
                assert_eq!(
                    process.shared.event_summary().unwrap().unwrap()["write_failed"],
                    true
                );
            } else {
                assert_eq!(outcome.unwrap().session_id, "fixture-session");
                assert!(root.join("prompt-received").exists());
                let state = process.shared.take_state();
                assert_eq!(state.final_text, r#"{"passed":true}"#);
                assert_eq!(state.update_count, 5);
                assert_eq!(state.tool_call_count, 2);
            }
            let installation = process.shared.installation_observation().unwrap();
            assert_eq!(installation["instance_id"], "acp.opencode");
            assert_eq!(installation["run_id"], "fixture");
            assert_eq!(installation["detected_version"], "2.4.0");
            assert_eq!(installation["detected_version_source"], "acp_initialize");
            assert!(
                std::path::Path::new(installation["executable"].as_str().unwrap()).is_absolute()
            );
            assert_eq!(
                installation["executable_sha256"].as_str().unwrap().len(),
                64
            );
            process.finish().unwrap();
            let page =
                events::read_after_acp(&root, &binding.identity, &binding.provider, 0, 20).unwrap();
            assert_eq!(page.last_sequence, if fail { 0 } else { 8 });
            if !fail {
                assert_eq!(page.evidence.unwrap().terminal_observation, "completed");
                let raw = serde_json::to_string(&page.events).unwrap();
                assert!(!raw.contains("PRIVATE_COMMAND") && !raw.contains("foreign"));
                assert!(!raw.contains("PRIVATE_PROGRESS"));
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn actual_session_failure_keeps_dispatch_boundary_after_owned_transport_exit() {
        use super::super::{
            run_session, AcpWorkflowFailure, ACP_PROFILE_ENVIRONMENT, ACP_TRACE_ENVIRONMENT,
        };
        use std::{ffi::OsString, time::Instant};
        struct Restore(Vec<(&'static str, Option<OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
        let _lock = crate::store::paths::test_env_lock();
        let env = crate::runtime::process::codex_test_support::Environment::new();
        let _restore = Restore(
            [ACP_PROFILE_ENVIRONMENT, ACP_TRACE_ENVIRONMENT]
                .into_iter()
                .map(|key| (key, std::env::var_os(key)))
                .collect(),
        );
        std::env::set_var(ACP_TRACE_ENVIRONMENT, "off");
        let script = env.root.join("acp-fault-peer.mjs");
        std::fs::write(&script, r#"import readline from 'node:readline';import fs from 'node:fs';
const emit=v=>process.stdout.write(JSON.stringify(v)+'\n');
for await(const line of readline.createInterface({input:process.stdin})) {
 const r=JSON.parse(line);let result;
 if(r.method==='initialize')result={protocolVersion:1,agentInfo:{name:'OpenCode',version:'2.4.0'}};
 else if(r.method==='session/new') {
  if(process.env.FIXTURE_FAULT==='before-prompt'){emit({jsonrpc:'2.0',id:r.id,error:{code:-32603,message:'synthetic pre-prompt failure'}});continue;}
  result={sessionId:'original-fixture-session',configOptions:[{id:'mode',name:'Mode',type:'select',currentValue:'build',options:[{value:'build',name:'Build'}]}]};
 } else if(r.method==='session/prompt') {
  fs.writeFileSync('prompt-received','one');
  if(process.env.FIXTURE_FAULT==='response-error')emit({jsonrpc:'2.0',id:r.id,error:{code:-32603,message:'synthetic post-prompt failure'}});
  continue;
 } else continue;
 emit({jsonrpc:'2.0',id:r.id,result});
}
"#).unwrap();
        for mode in ["before-prompt", "response-error", "timeout", "cancel"] {
            let workspace = env.root.join(mode);
            std::fs::create_dir_all(&workspace).unwrap();
            std::env::set_var(
                ACP_PROFILE_ENVIRONMENT,
                json!({"opencode":{
                    "executable":"node","args":[script],"env":{"FIXTURE_FAULT":mode},
                        "version":"synthetic","permission_policy":"deny"
                }})
                .to_string(),
            );
            let binding = Binding::new("acp.opencode", mode, "STEP", 1).unwrap();
            let started = Instant::now();
            let error = run_session(
                "acp.opencode",
                &workspace,
                "synthetic transport only",
                if mode == "timeout" { 1 } else { 10 },
                mode,
                None,
                Some("read_only"),
                None,
                &mut || Ok(mode == "cancel" && workspace.join("prompt-received").exists()),
                Some(binding.clone()),
                None,
                None,
                None,
            )
            .err()
            .expect("synthetic failure expected");
            assert!(started.elapsed().as_secs() < 15);
            let failure = error
                .downcast_ref::<AcpWorkflowFailure>()
                .unwrap_or_else(|| {
                    panic!("{mode}: expected typed post-exit observations, got {error}")
                });
            assert_eq!(failure.prompt_dispatched, mode != "before-prompt", "{mode}");
            let installation = failure.installation.as_ref().unwrap();
            assert_eq!(installation["instance_id"], "acp.opencode");
            assert_eq!(installation["run_id"], mode);
            assert_eq!(installation["initialization"]["agent_name"], "OpenCode");
            assert_eq!(installation["detected_version"], "2.4.0");
            assert_eq!(installation["configured_version"], "synthetic");
            assert_eq!(
                workspace.join("prompt-received").exists(),
                mode != "before-prompt"
            );
            assert_eq!(
                failure.session_id.as_deref(),
                if mode == "before-prompt" {
                    None
                } else {
                    Some("original-fixture-session")
                }
            );
            let page = events::read_after_acp(
                &crate::store::paths::agent_home(),
                &binding.identity,
                &binding.provider,
                0,
                20,
            )
            .unwrap();
            assert_eq!(
                failure.native_events.as_ref().unwrap()["last_sequence"],
                page.last_sequence
            );
            if mode != "before-prompt" {
                assert!(page.last_sequence >= 2);
                let evidence = page.evidence.unwrap();
                assert!(
                    !evidence.native_stop_proven
                        && !evidence.automatic_retry_allowed
                        && !evidence.business_completion_proven
                );
            }
            assert!(
                Recorder::begin(&binding).is_err(),
                "original journal may not be replayed"
            );
            if mode == "timeout" {
                assert!(failure.message.contains("timed out"), "{}", failure.message);
            }
        }
    }
}
