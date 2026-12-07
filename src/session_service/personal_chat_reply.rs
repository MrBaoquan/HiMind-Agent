//! Read the completed reply to a specific accepted personal ChatOnly turn.

use sha2::{Digest, Sha256};

use super::runtime::events::SessionRuntimeEvent;
use crate::store::local_runs::channel_session_profiles::PersonalChatExecutionProfile;
use crate::store::local_runs::LocalRunLedger;

const SCOPE_DENIED: &str = "PERSONAL_CHAT_REPLY_SCOPE_DENIED";
const RECEIPT_INVALID: &str = "PERSONAL_CHAT_REPLY_RECEIPT_INVALID";
const READ_FAILED: &str = "PERSONAL_CHAT_REPLY_READ_FAILED";
const EVIDENCE_INVALID: &str = "PERSONAL_CHAT_REPLY_EVIDENCE_INVALID";
const SCAN_LIMIT: &str = "PERSONAL_CHAT_REPLY_SCAN_LIMIT";
const PAGE_SIZE: usize = 200;
const MAX_PAGES: usize = 50;
const MAX_REPLY_UTF16: usize = 32_000;

#[derive(PartialEq, Eq)]
pub(crate) enum PersonalChatReply {
    /// The accepted turn has no terminal observation. The caller can check
    /// again or invoke the ordinary owner recovery path without resending.
    Pending,
    Completed(String),
    TerminalWithoutReply,
}

/// The caller supplies the authorized owner profile and both identities from
/// the original accepted send. A successful exact terminal observation is
/// required before any text leaves the reader.
pub(crate) fn read(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    request_id: &str,
    provider_request_id: &str,
    native_turn_id: &str,
) -> Result<PersonalChatReply, &'static str> {
    let binding = &profile.binding;
    if !matches!(
        binding.runtime_provider.as_str(),
        super::runtime::deepseek_harness::PROVIDER
            | super::runtime::claude::PROVIDER
            | crate::runtime::PROVIDER_CODEX
    ) || binding.workspace_ref.is_some()
        || ledger
            .personal_chat_session_profile(
                &binding.session_id,
                &profile.installation_id,
                &profile.local_principal_id,
            )
            .map_err(|_| SCOPE_DENIED)?
            .as_ref()
            != Some(profile)
    {
        return Err(SCOPE_DENIED);
    }

    let request_id = super::requests::request_id(Some(request_id)).map_err(|_| RECEIPT_INVALID)?;
    let expected_provider = stable_provider_request_id(&binding.session_id, &request_id);
    if provider_request_id != expected_provider
        || native_turn_id.is_empty()
        || native_turn_id.len() > 512
        || native_turn_id.chars().any(char::is_control)
        || (binding.runtime_provider == super::runtime::deepseek_harness::PROVIDER
            && native_turn_id != stable_native_turn_id(provider_request_id))
    {
        return Err(RECEIPT_INVALID);
    }
    let receipt = ledger
        .session_request(&request_id)
        .map_err(|_| READ_FAILED)?
        .ok_or(RECEIPT_INVALID)?;
    let payload = &receipt.payload;
    let acknowledgement = &payload["acknowledgement"]["result"];
    if receipt.state != "accepted"
        || receipt.operation != "send"
        || receipt.request_id != request_id
        || payload["request_id"].as_str() != Some(request_id.as_str())
        || payload["provider_request_id"].as_str() != Some(provider_request_id)
        || payload["turn_id"].as_str() != Some(native_turn_id)
        || acknowledgement["ok"] != true
        || acknowledgement["value"]["accepted"] != true
        || acknowledgement["value"]["turn_id"].as_str() != Some(native_turn_id)
        || serde_json::from_value::<super::runtime::control::SessionRuntimeReference>(
            payload["session"].clone(),
        )
        .map_err(|_| RECEIPT_INVALID)?
            != *binding
    {
        return Err(RECEIPT_INVALID);
    }

    let mut after = 0;
    let mut projection = ReplyProjection::default();
    for _ in 0..MAX_PAGES {
        let (events, more) = ledger
            .list_session_events(&binding.session_id, after, PAGE_SIZE)
            .map_err(|_| READ_FAILED)?;
        for row in events {
            if row.session_id != binding.session_id || row.sequence <= after {
                return Err(EVIDENCE_INVALID);
            }
            after = row.sequence;
            if row.event.turn_id.as_deref() != Some(native_turn_id) {
                continue;
            }
            if row.event.runtime_provider != binding.runtime_provider
                || row.event.provider_session_id != binding.provider_session_id
            {
                return Err(EVIDENCE_INVALID);
            }
            if let Some(terminal) =
                projection.observe(&row.event, provider_request_id, &binding.runtime_provider)?
            {
                return Ok(terminal);
            }
        }
        if !more {
            return if projection.dispatched {
                Ok(PersonalChatReply::Pending)
            } else {
                Err(EVIDENCE_INVALID)
            };
        }
    }
    Err(SCAN_LIMIT)
}

fn stable_provider_request_id(session_id: &str, request_id: &str) -> String {
    format!(
        "himind-{:x}",
        Sha256::digest(format!("{session_id}:{request_id}").as_bytes())
    )
}

fn stable_native_turn_id(provider_request_id: &str) -> String {
    format!(
        "deepseek-{:x}",
        Sha256::digest(provider_request_id.as_bytes())
    )
}

#[derive(Default)]
struct ReplyProjection {
    started: bool,
    dispatched: bool,
    suppress_text: bool,
    text: String,
    utf16_units: usize,
}

impl ReplyProjection {
    fn observe(
        &mut self,
        event: &SessionRuntimeEvent,
        provider_request_id: &str,
        runtime_provider: &str,
    ) -> Result<Option<PersonalChatReply>, &'static str> {
        let payload = &event.payload;
        let exact_request = payload["request_id"].as_str() == Some(provider_request_id);
        let native_response = payload["origin"] == "native_prompt_response";
        match event.event_type.as_str() {
            "turn.started" if !self.started => self.started = true,
            "message.user"
                if self.started
                    && !self.dispatched
                    && exact_request
                    && accepts_delivery_evidence(
                        runtime_provider,
                        payload["delivery_evidence"].as_str().unwrap_or_default(),
                    )
                    && payload["content"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty()) =>
            {
                self.dispatched = true;
            }
            "message.assistant" if self.dispatched => {
                let text = payload["content"].as_str().ok_or(EVIDENCE_INVALID)?;
                self.add_text(text);
            }
            event_type if self.dispatched && event_type.starts_with("tool.") => {
                // ChatOnly rejects tool activity. A tool observation in this
                // turn invalidates any accompanying assistant text.
                self.suppress_text = true;
                self.text.clear();
            }
            "turn.completed"
                if self.dispatched
                    && exact_request
                    && native_response
                    && payload["outcome"] == "succeeded" =>
            {
                return Ok(Some(if self.suppress_text || self.text.trim().is_empty() {
                    PersonalChatReply::TerminalWithoutReply
                } else {
                    PersonalChatReply::Completed(std::mem::take(&mut self.text))
                }));
            }
            "turn.failed"
                if self.dispatched
                    && (exact_request && native_response
                        || payload.get("request_id").is_none()
                            && payload["origin"] == "host_observation"
                            && payload["reason"] == "native_connection_lost"
                            && payload["outcome"] == "unknown"
                            && payload["native_outcome"] == "unknown") =>
            {
                return Ok(Some(PersonalChatReply::TerminalWithoutReply));
            }
            "turn.canceled"
                if self.dispatched
                    && exact_request
                    && native_response
                    && payload["outcome"] == "canceled" =>
            {
                return Ok(Some(PersonalChatReply::TerminalWithoutReply));
            }
            // Old Claude adapters saved only the outcome. With an exact
            // accepted dispatch this is terminal, but provides no authority to
            // publish its text. Closing the inbox item lets later work proceed.
            "turn.completed" | "turn.failed" | "turn.canceled"
                if self.dispatched
                    && runtime_provider == super::runtime::claude::PROVIDER
                    && payload.as_object().is_some_and(|fields| fields.len() == 1)
                    && matches!(
                        (event.event_type.as_str(), payload["outcome"].as_str()),
                        ("turn.completed", Some("succeeded"))
                            | ("turn.failed", Some("failed" | "authentication_required"))
                            | ("turn.canceled", Some("canceled"))
                    ) =>
            {
                return Ok(Some(PersonalChatReply::TerminalWithoutReply));
            }
            "turn.started" | "message.user" | "message.assistant" | "turn.completed"
            | "turn.failed" | "turn.canceled" => return Err(EVIDENCE_INVALID),
            _ => {}
        }
        Ok(None)
    }

    fn add_text(&mut self, text: &str) {
        if self.suppress_text || text.trim().is_empty() {
            return;
        }
        let separator_units = if self.text.is_empty() { 0 } else { 2 };
        let utf16_units = self.utf16_units + separator_units + text.encode_utf16().count();
        // Some model routes return DSML tool requests inside plain text blocks.
        // Protect the channel even when the runtime recorded no tool event.
        if utf16_units > MAX_REPLY_UTF16 || text.contains('\0') || text.contains("<｜｜DSML｜｜")
        {
            // A deliberately suppressed reply is never returned as a prefix.
            self.suppress_text = true;
            self.text.clear();
            return;
        }
        if separator_units > 0 {
            self.text.push_str("\n\n");
        }
        self.text.push_str(text);
        self.utf16_units = utf16_units;
    }
}

fn accepts_delivery_evidence(runtime_provider: &str, evidence: &str) -> bool {
    match runtime_provider {
        super::runtime::deepseek_harness::PROVIDER | crate::runtime::PROVIDER_CODEX => {
            evidence == "local_dispatch"
        }
        super::runtime::claude::PROVIDER => {
            matches!(evidence, "exclusive_native_response" | "native_replay")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::local_runs::channel_session_profiles::PersonalChatCreateIntent;
    use serde_json::{json, Value};

    const SESSION: &str = "managed:30000000-0000-4000-8000-000000000003";
    const INSTALLATION: &str = "fixture-installation";
    const OWNER: &str = "fixture-owner";
    const NATIVE: &str = "fixture-native-session";
    const CREATE: &str = "fixture-create-request";
    const REQUEST: &str = "im:fixture-send";
    const OTHER: &str = "deepseek-older-or-newer-turn";
    const PROVIDER: &str = super::super::runtime::deepseek_harness::PROVIDER;

    struct Fixture {
        root: std::path::PathBuf,
        ledger: LocalRunLedger,
        profile: PersonalChatExecutionProfile,
        provider_request: String,
        turn: String,
        sequence: u32,
    }

    impl Fixture {
        fn new() -> Self {
            Self::for_provider(PROVIDER)
        }

        fn for_provider(provider: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "himind-personal-chat-reply-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir(&root).unwrap();
            let ledger = LocalRunLedger::new(root.join("ledger.sqlite"));
            let mut create_binding =
                crate::store::local_runs::channel_session_profiles::test_personal_chat_binding();
            let pin = create_binding.execution_provider.as_mut().unwrap();
            pin.provider_id = provider.into();
            let intent = PersonalChatCreateIntent {
                managed_session_id: SESSION.into(),
                installation_id: INSTALLATION.into(),
                local_principal_id: OWNER.into(),
                policy_version: 1,
                policy_sha256: "a".repeat(64),
                create_binding,
            };
            ledger
                .reserve_personal_chat_session_create(CREATE, &intent)
                .unwrap();
            ledger
                .mark_personal_chat_native_created(CREATE, INSTALLATION, OWNER, NATIVE)
                .unwrap();
            ledger
                .finish_personal_chat_session_create(CREATE, INSTALLATION, OWNER)
                .unwrap();
            let profile = ledger
                .personal_chat_session_profile(SESSION, INSTALLATION, OWNER)
                .unwrap()
                .unwrap();
            let provider_request = stable_provider_request_id(SESSION, REQUEST);
            let turn = if provider == super::super::runtime::deepseek_harness::PROVIDER {
                stable_native_turn_id(&provider_request)
            } else {
                "native-codex-turn".into()
            };
            ledger
                .reserve_session_request(
                    REQUEST,
                    "send",
                    &"b".repeat(64),
                    &json!({
                        "session_id": SESSION,
                        "provider_request_id": provider_request,
                    }),
                )
                .unwrap();
            Self {
                root,
                ledger,
                profile,
                provider_request,
                turn,
                sequence: 0,
            }
        }

        fn accept(&self) {
            self.ledger
                .update_session_request(
                    REQUEST,
                    "prepared",
                    "accepted",
                    &json!({
                        "session": self.profile.binding,
                        "request_id": REQUEST,
                        "provider_request_id": self.provider_request,
                        "turn_id": self.turn,
                        "acknowledgement":{"result":{"ok":true,"value":{
                            "accepted":true,"turn_id":self.turn
                        }}},
                    }),
                )
                .unwrap();
        }

        fn append_turn(&mut self, target: bool, kind: &str, payload: Value) {
            self.sequence += 1;
            self.ledger
                .append_session_event(&SessionRuntimeEvent {
                    runtime_provider: self.profile.binding.runtime_provider.clone(),
                    provider_session_id: NATIVE.into(),
                    provider_event_id: format!("fixture-event-{}", self.sequence),
                    provider_sequence: None,
                    turn_id: Some(if target {
                        self.turn.clone()
                    } else {
                        OTHER.into()
                    }),
                    event_type: kind.into(),
                    occurred_at_ms: None,
                    payload,
                })
                .unwrap()
                .unwrap();
        }

        fn start(&mut self) {
            self.append_turn(true, "turn.started", json!({}));
            let evidence = if self.profile.binding.runtime_provider
                == super::super::runtime::claude::PROVIDER
            {
                "exclusive_native_response"
            } else {
                "local_dispatch"
            };
            self.append_turn(
                true,
                "message.user",
                json!({
                    "content":"fixture question",
                    "request_id":self.provider_request,
                    "delivery_evidence":evidence
                }),
            );
        }

        fn success(&mut self) {
            self.append_turn(
                true,
                "turn.completed",
                json!({
                    "request_id":self.provider_request,
                    "origin":"native_prompt_response",
                    "outcome":"succeeded",
                }),
            );
        }

        fn read(&self) -> Result<PersonalChatReply, &'static str> {
            read(
                &self.ledger,
                &self.profile,
                REQUEST,
                &self.provider_request,
                &self.turn,
            )
        }
    }

    #[test]
    fn workspace_free_unknown_send_recovers_only_the_exact_observed_reply() {
        let mut fixture = Fixture::new();
        let reopened = LocalRunLedger::new(fixture.ledger.path().to_path_buf());
        let request = reopened.session_request(REQUEST).unwrap().unwrap();
        reopened
            .update_session_request(REQUEST, "prepared", "indeterminate", &request.payload)
            .unwrap();
        let request = reopened.session_request(REQUEST).unwrap().unwrap();
        let reconcile = |profile: &PersonalChatExecutionProfile| {
            super::super::requests::reconcile_workspace_free_send(
                &reopened,
                &profile.binding,
                &request,
            )
        };
        assert_eq!(
            reconcile(&fixture.profile).unwrap_err(),
            "SESSION_REQUEST_INDETERMINATE"
        );
        fixture.append_turn(
            false,
            "message.user",
            json!({
                "content":"different request","request_id":"different-provider-request"
            }),
        );
        fixture.start();
        assert_eq!(
            reconcile(&fixture.profile).unwrap_err(),
            "SESSION_REQUEST_INDETERMINATE"
        );
        fixture.append_turn(true, "message.assistant", json!({"content":"准确回执"}));
        fixture.success();
        let receipt = reconcile(&fixture.profile).unwrap();
        assert_eq!(receipt["turn_id"], fixture.turn);
        assert!(
            matches!(fixture.read(), Ok(PersonalChatReply::Completed(text)) if text == "准确回执")
        );
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for file in ["ledger.sqlite", "ledger.sqlite-wal", "ledger.sqlite-shm"] {
                let _ = std::fs::remove_file(self.root.join(file));
            }
            let _ = std::fs::remove_dir(&self.root);
        }
    }

    #[test]
    fn waits_for_exact_success_across_a_page_boundary_and_ignores_other_turns() {
        let mut fixture = Fixture::new();
        for _ in 0..PAGE_SIZE - 2 {
            fixture.append_turn(false, "message.assistant", json!({"content":"unrelated"}));
        }
        fixture.start();
        fixture.accept();
        fixture.append_turn(true, "message.assistant", json!({"content":"第一段"}));
        fixture.append_turn(false, "turn.completed", json!({"outcome":"succeeded"}));
        assert!(matches!(fixture.read(), Ok(PersonalChatReply::Pending)));
        fixture.append_turn(true, "message.assistant", json!({"content":"第二段 🙂"}));
        fixture.success();
        fixture.append_turn(
            false,
            "message.assistant",
            json!({"content":"newer unrelated text"}),
        );
        assert!(
            matches!(fixture.read(), Ok(PersonalChatReply::Completed(text)) if text == "第一段\n\n第二段 🙂")
        );
    }

    #[test]
    fn codex_reply_uses_the_exact_accepted_native_turn_and_projected_history() {
        let mut fixture = Fixture::for_provider(crate::runtime::PROVIDER_CODEX);
        fixture.start();
        fixture.accept();
        fixture.append_turn(true, "message.assistant", json!({"content":"Codex reply"}));
        fixture.success();
        assert_eq!(fixture.turn, "native-codex-turn");
        assert!(matches!(
            fixture.read(),
            Ok(PersonalChatReply::Completed(text)) if text == "Codex reply"
        ));
    }

    #[test]
    fn legacy_claude_terminal_closes_the_accepted_item_without_releasing_text() {
        let mut fixture = Fixture::for_provider(super::super::runtime::claude::PROVIDER);
        fixture.start();
        fixture.accept();
        fixture.append_turn(true, "message.assistant", json!({"content":"old reply"}));
        fixture.append_turn(true, "turn.completed", json!({"outcome":"succeeded"}));
        assert!(matches!(
            fixture.read(),
            Ok(PersonalChatReply::TerminalWithoutReply)
        ));
    }

    #[test]
    fn denies_unaccepted_wrong_owner_and_wrong_turn_receipts() {
        let mut fixture = Fixture::new();
        fixture.start();
        assert!(matches!(fixture.read(), Err(RECEIPT_INVALID)));
        fixture.accept();
        let mut other_profile = fixture.profile.clone();
        other_profile.local_principal_id = "other-owner".into();
        assert!(matches!(
            read(
                &fixture.ledger,
                &other_profile,
                REQUEST,
                &fixture.provider_request,
                &fixture.turn
            ),
            Err(SCOPE_DENIED)
        ));
        assert!(matches!(
            read(
                &fixture.ledger,
                &fixture.profile,
                REQUEST,
                &fixture.provider_request,
                OTHER
            ),
            Err(RECEIPT_INVALID)
        ));
        fixture.append_turn(
            true,
            "turn.completed",
            json!({
                "request_id":"different-provider-request",
                "origin":"native_prompt_response",
                "outcome":"succeeded",
            }),
        );
        assert!(matches!(fixture.read(), Err(EVIDENCE_INVALID)));
    }

    #[test]
    fn terminal_host_recovery_does_not_release_partial_text() {
        let mut fixture = Fixture::new();
        fixture.start();
        fixture.accept();
        fixture.append_turn(
            true,
            "message.assistant",
            json!({"content":"still generating"}),
        );
        let reopened = LocalRunLedger::new(fixture.ledger.path().to_path_buf());
        assert!(matches!(
            read(
                &reopened,
                &fixture.profile,
                REQUEST,
                &fixture.provider_request,
                &fixture.turn
            ),
            Ok(PersonalChatReply::Pending)
        ));
        fixture.append_turn(
            true,
            "turn.failed",
            json!({
                "origin":"host_observation",
                "reason":"native_connection_lost",
                "outcome":"unknown",
                "native_outcome":"unknown"
            }),
        );
        assert!(matches!(
            fixture.read(),
            Ok(PersonalChatReply::TerminalWithoutReply)
        ));
    }

    #[test]
    fn suppresses_a_turn_with_tool_activity_or_oversized_text() {
        let mut fixture = Fixture::new();
        fixture.start();
        fixture.accept();
        let tool_payload = json!({"content":"private tool output"});
        fixture.append_turn(true, "tool.completed", tool_payload);
        fixture.append_turn(
            true,
            "message.assistant",
            json!({"content":"ordinary looking output"}),
        );
        fixture.success();
        assert!(matches!(
            fixture.read(),
            Ok(PersonalChatReply::TerminalWithoutReply)
        ));

        let mut fixture = Fixture::new();
        fixture.start();
        fixture.accept();
        fixture.append_turn(
            true,
            "message.assistant",
            json!({"content":"界".repeat(MAX_REPLY_UTF16)}),
        );
        fixture.append_turn(true, "message.assistant", json!({"content":"🙂"}));
        fixture.success();
        assert!(matches!(
            fixture.read(),
            Ok(PersonalChatReply::TerminalWithoutReply)
        ));
    }

    #[test]
    fn suppresses_unexecuted_claude_tool_markup_from_channel_reply() {
        let mut fixture = Fixture::for_provider(super::super::runtime::claude::PROVIDER);
        fixture.start();
        fixture.accept();
        fixture.append_turn(
            true,
            "message.assistant",
            json!({"content":"partial reply"}),
        );
        fixture.append_turn(
            true,
            "message.assistant",
            json!({"content":"<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name=\"Write\">"}),
        );
        fixture.append_turn(
            true,
            "message.assistant",
            json!({"content":"another reply"}),
        );
        fixture.success();
        assert!(matches!(
            fixture.read(),
            Ok(PersonalChatReply::TerminalWithoutReply)
        ));
    }
}
