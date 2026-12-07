//! Desktop continuation of a local personal ChatOnly conversation.

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::WebviewWindow;

use crate::channels::contracts::CHANNEL_REQUEST_ID_PREFIX;
use crate::channels::credentials::ChannelSecretStore;
use crate::channels::local_identity::{self, LocalChannelIdentity};
use crate::session_service::{personal_chat, runtime::events::native_item_id};
use crate::store::local_runs::channel_session_profiles::{
    PersonalChatExecutionProfile, PersonalChatExecutionScope,
};
use crate::store::local_runs::channel_workspace_grants::WorkspaceOperationClass;
use crate::store::local_runs::weixin_provisioning::WeixinActiveRoute;
use crate::store::{local_runs::LocalRunLedger, paths::agent_home};

const SESSION_UNAVAILABLE: &str = "PERSONAL_CHAT_SESSION_UNAVAILABLE";
const READ_UNAVAILABLE: &str = "PERSONAL_CHAT_STORE_UNAVAILABLE";
const PAGE_INVALID: &str = "PERSONAL_CHAT_PAGE_INVALID";
const SEND_UNCONFIRMED: &str = "PERSONAL_CHAT_SEND_UNCONFIRMED";
const TURN_INACTIVE: &str = "PERSONAL_CHAT_TURN_NOT_ACTIVE";
const LIST_MAX: usize = 32;
const PAGE_DEFAULT: usize = 40;
const PAGE_MAX: usize = 64;
const CONTENT_MAX: usize = 32_000;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ChatAction {
    List {
        instance_id: Option<String>,
        generation: Option<u64>,
    },
    State {
        session_id: String,
        cursor: Option<String>,
        direction: Option<HistoryDirection>,
        limit: Option<usize>,
    },
    TextSend {
        session_id: String,
        request_id: String,
        content: String,
        #[serde(default)]
        skill_references: Vec<crate::session_service::conversation_skills::SkillReference>,
    },
    SkillsList {
        session_id: String,
    },
    SkillSelect {
        session_id: String,
        skill_id: String,
    },
    Interrupt {
        session_id: String,
        expected_turn_id: String,
    },
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum HistoryDirection {
    #[default]
    Latest,
    Before,
    After,
}

impl HistoryDirection {
    fn as_str(self) -> &'static str {
        match self {
            Self::Latest => "latest",
            Self::Before => "before",
            Self::After => "after",
        }
    }

    fn position(self, session_id: &str, cursor: Option<&str>) -> Result<u64, &'static str> {
        match (self, cursor) {
            (Self::Latest | Self::After, None) => Ok(0),
            (Self::Before, None) | (Self::Latest, Some(_)) => Err(PAGE_INVALID),
            (_, Some(cursor)) => {
                let (owner, sequence) = cursor.rsplit_once(':').ok_or(PAGE_INVALID)?;
                if owner != session_id
                    || sequence.is_empty()
                    || sequence.len() > 19
                    || !sequence.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return Err(PAGE_INVALID);
                }
                sequence
                    .parse::<i64>()
                    .map(|value| value as u64)
                    .map_err(|_| PAGE_INVALID)
            }
        }
    }
}

#[tauri::command]
pub(super) async fn chat(window: WebviewWindow, action: ChatAction) -> Result<Value, String> {
    if !window
        .url()
        .is_ok_and(|url| is_chat_surface(window.label(), &url))
    {
        return Err("PERSONAL_CHAT_DESKTOP_REQUIRED".into());
    }
    tauri::async_runtime::spawn_blocking(move || dispatch(action))
        .await
        .map_err(|_| "PERSONAL_CHAT_DESKTOP_UNAVAILABLE")?
}

fn is_chat_surface(label: &str, url: &tauri::Url) -> bool {
    // Both trusted desktop surfaces continue the same private-channel owner.
    // Pairing, credentials and workspace grants keep their settings-only IPC.
    matches!(label, "main" | "settings") && super::personal_im::is_settings_document(url)
}

fn dispatch(action: ChatAction) -> Result<Value, String> {
    let home = agent_home();
    let Some(identity) = local_identity::load(&home).map_err(|_| READ_UNAVAILABLE)? else {
        return match action {
            ChatAction::List { .. } => Ok(json!({"sessions":[]})),
            _ => Err(SESSION_UNAVAILABLE.into()),
        };
    };
    let ledger = LocalRunLedger::open_default().map_err(|_| READ_UNAVAILABLE)?;
    dispatch_owned(&ledger, &identity, action)
}

fn dispatch_owned(
    ledger: &LocalRunLedger,
    identity: &LocalChannelIdentity,
    action: ChatAction,
) -> Result<Value, String> {
    dispatch_owned_with_reconcile(ledger, identity, action, personal_chat::reconcile)
}

fn dispatch_owned_with_reconcile(
    ledger: &LocalRunLedger,
    identity: &LocalChannelIdentity,
    action: ChatAction,
    reconcile: impl FnOnce(&LocalRunLedger, &PersonalChatExecutionProfile) -> Result<Value, String>,
) -> Result<Value, String> {
    let session_id = match &action {
        ChatAction::List {
            instance_id,
            generation,
        } => {
            if instance_id.is_some() != generation.is_some() {
                return Err(SESSION_UNAVAILABLE.into());
            }
            let routes = ledger
                .list_weixin_active_routes(
                    &identity.installation_id,
                    &identity.local_principal_id,
                    LIST_MAX,
                    &ChannelSecretStore::default(),
                )
                .map_err(|_| READ_UNAVAILABLE)?;
            let selected_routes = routes.iter().filter(|route| {
                instance_id
                    .as_deref()
                    .is_none_or(|id| route.activation.instance_id == id)
                    && generation.is_none_or(|value| route.activation.generation == value)
            });
            let sessions = selected_routes
                .map(|route| session_view(ledger, identity, route))
                .collect::<Result<Vec<_>, _>>()?;
            if instance_id.is_some() && sessions.len() != 1 {
                return Err(SESSION_UNAVAILABLE.into());
            }
            return Ok(json!({"sessions":sessions}));
        }
        ChatAction::State { session_id, .. }
        | ChatAction::TextSend { session_id, .. }
        | ChatAction::SkillsList { session_id }
        | ChatAction::SkillSelect { session_id, .. }
        | ChatAction::Interrupt { session_id, .. } => session_id.as_str(),
    };
    let profile = ledger
        .personal_chat_session_profile(
            session_id,
            &identity.installation_id,
            &identity.local_principal_id,
        )
        .map_err(|_| SESSION_UNAVAILABLE)?
        .ok_or(SESSION_UNAVAILABLE)?;
    match action {
        ChatAction::State {
            direction,
            cursor,
            limit,
            ..
        } => history_with_reconcile(
            ledger,
            &profile,
            direction.unwrap_or_default(),
            cursor.as_deref(),
            limit,
            reconcile,
        ),
        ChatAction::TextSend {
            request_id,
            content,
            skill_references,
            ..
        } => text_send(ledger, &profile, &request_id, &content, &skill_references),
        ChatAction::SkillsList { .. } => {
            if !personal_chat::text_skills_allowed(&profile) {
                return Ok(json!([]));
            }
            crate::session_service::conversation_skills::catalog(None, &[], None)
        }
        ChatAction::SkillSelect { skill_id, .. } => {
            if !personal_chat::text_skills_allowed(&profile) {
                return Err(SESSION_UNAVAILABLE.into());
            }
            crate::session_service::conversation_skills::catalog(None, &[], Some(&skill_id))
        }
        ChatAction::Interrupt {
            expected_turn_id, ..
        } => interrupt(ledger, &profile, &expected_turn_id),
        ChatAction::List { .. } => unreachable!(),
    }
}

fn session_view(
    ledger: &LocalRunLedger,
    identity: &LocalChannelIdentity,
    route: &WeixinActiveRoute,
) -> Result<Value, String> {
    let session_id = ledger
        .selected_weixin_chat(
            route,
            &identity.installation_id,
            &identity.local_principal_id,
        )
        .map_err(|_| READ_UNAVAILABLE)?;
    let profile = ledger
        .personal_chat_session_profile(
            &session_id,
            &identity.installation_id,
            &identity.local_principal_id,
        )
        .map_err(|_| READ_UNAVAILABLE)?
        .ok_or(SESSION_UNAVAILABLE)?;
    let provider_id = &profile.binding.runtime_provider;
    let provider_label = personal_chat::supported_execution_providers()
        .into_iter()
        .find_map(|(id, label)| (id == provider_id).then_some(label))
        .unwrap_or("未知执行器");
    let (workspace_label, workspace_access) = describe_workspace(ledger, identity, route, &profile);
    Ok(json!({
        "session_id":session_id,
        "session_suffix":session_id.rsplit('-').next().unwrap_or_default(),
        "execution_mode":"chat_only",
        "execution_provider_id":provider_id,
        "execution_provider_label":provider_label,
        "supports_text_skills":personal_chat::text_skills_allowed(&profile),
        "workspace_label":workspace_label,
        "workspace_access":workspace_access,
    }))
}

fn describe_workspace(
    ledger: &LocalRunLedger,
    identity: &LocalChannelIdentity,
    route: &WeixinActiveRoute,
    profile: &PersonalChatExecutionProfile,
) -> (String, &'static str) {
    match &profile.create_binding.scope {
        PersonalChatExecutionScope::ChatOnlyNoWorkspace => ("未绑定".into(), "仅聊天"),
        PersonalChatExecutionScope::Workspace {
            grant,
            canonical_root,
            access,
        } => {
            let registry = match crate::workspace_registry::Registry::load() {
                Ok(registry) => registry,
                Err(_) => return ("授权状态暂不可用".into(), "仅聊天"),
            };
            let current = ledger.resolve_channel_workspace_grant(
                identity,
                grant,
                &route.endpoint,
                route.activation.generation,
                &registry,
                *access,
                chrono::Utc::now().timestamp(),
            );
            if !current.is_ok_and(|root| root == *canonical_root) {
                return ("授权已失效".into(), "仅聊天");
            }
            let label = std::path::Path::new(canonical_root)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("已授权工作区");
            let access = match access {
                WorkspaceOperationClass::ReadOnly => "只读任务",
                WorkspaceOperationClass::CandidateOnly => "仅写入候选副本",
            };
            (label.into(), access)
        }
    }
}

fn history_with_reconcile(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    direction: HistoryDirection,
    cursor: Option<&str>,
    limit: Option<usize>,
    reconcile: impl FnOnce(&LocalRunLedger, &PersonalChatExecutionProfile) -> Result<Value, String>,
) -> Result<Value, String> {
    let session_id = &profile.binding.session_id;
    let position = direction.position(session_id, cursor)?;
    let limit = limit.unwrap_or(PAGE_DEFAULT);
    if !(1..=PAGE_MAX).contains(&limit) {
        return Err(PAGE_INVALID.into());
    }
    let status = reconcile(ledger, profile).map_err(|_| READ_UNAVAILABLE)?;
    let mut result = ledger
        .session_event_window(session_id, position, direction.as_str(), limit)
        .map_err(|_| READ_UNAVAILABLE)?;
    let messages = result["events"]
        .as_array()
        .ok_or(READ_UNAVAILABLE)?
        .iter()
        .filter_map(message_view)
        .collect::<Vec<_>>();
    result["events"] = json!(messages);
    result["session"] = json!({"session_id":session_id,"execution_mode":"chat_only"});
    result["live"] = json!(status["live"].as_bool().ok_or(READ_UNAVAILABLE)?);
    Ok(result)
}

fn message_view(row: &Value) -> Option<Value> {
    let event = &row["event"];
    let kind = event["event_type"].as_str()?;
    if !matches!(kind, "message.user" | "message.assistant") {
        return None;
    }
    let content = event["payload"]["content"].as_str()?;
    Some(json!({
        "sequence":row["sequence"].as_u64()?,
        "observed_at":row["observed_at"].as_str()?,
        "event":{
            "event_type":kind,
            "turn_id":event["turn_id"].as_str(),
            "payload":{"content":content,"skills":event["payload"]["skills"]},
        },
    }))
}

fn desktop_request_id(session_id: &str, request_id: &str) -> Result<String, &'static str> {
    if !(8..=128).contains(&request_id.len())
        || !request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
    {
        return Err("PERSONAL_CHAT_REQUEST_INVALID");
    }
    let mut fingerprint = Sha256::new();
    fingerprint.update(session_id.as_bytes());
    fingerprint.update(b"\0");
    fingerprint.update(request_id.as_bytes());
    Ok(format!(
        "{CHANNEL_REQUEST_ID_PREFIX}desktop:{:x}",
        fingerprint.finalize()
    ))
}

fn text_send(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    request_id: &str,
    content: &str,
    skills: &[crate::session_service::conversation_skills::SkillReference],
) -> Result<Value, String> {
    let session_id = &profile.binding.session_id;
    let desktop_id = desktop_request_id(session_id, request_id)?;
    if content.trim().is_empty() || content.chars().count() > CONTENT_MAX || content.contains('\0')
    {
        return Err("PERSONAL_CHAT_CONTENT_INVALID".into());
    }
    let result = personal_chat::send_with_skills(ledger, profile, &desktop_id, content, skills)
        .map_err(|error| send_error(&error))?;
    if result["session"]["session_id"] != *session_id
        || result["request_id"] != desktop_id
        || result["acknowledgement"]["result"]["value"]["accepted"] != true
    {
        return Err(SEND_UNCONFIRMED.into());
    }
    Ok(json!({"session_id":session_id,"request_id":request_id,
        "turn_id":result["turn_id"].as_str(),"accepted":true}))
}

fn send_error(error: &str) -> &'static str {
    match error {
        "PERSONAL_CHAT_RETRY_BUSY"
        | "SESSION_BUSY"
        | "DEEPSEEK_HARNESS_REQUEST_BUSY"
        | "DEEPSEEK_HARNESS_OWNER_BUSY" => "PERSONAL_CHAT_RETRY_BUSY",
        "SESSION_REQUEST_ID_CONFLICT" => "PERSONAL_CHAT_REQUEST_CONFLICT",
        "SESSION_REQUEST_REJECTED" => "PERSONAL_CHAT_SEND_REJECTED",
        "SESSION_SKILL_REFERENCE_INVALID"
        | "SESSION_SKILL_REFERENCE_STALE"
        | "SESSION_SKILL_DELIVERY_UNSUPPORTED"
        | "SESSION_SKILL_DEPENDENCY_BLOCKED"
        | "SESSION_SKILL_GUIDANCE_TOO_LONG" => "PERSONAL_CHAT_SKILL_UNAVAILABLE",
        _ => SEND_UNCONFIRMED,
    }
}

fn interrupt(
    ledger: &LocalRunLedger,
    profile: &PersonalChatExecutionProfile,
    expected_turn_id: &str,
) -> Result<Value, String> {
    if native_item_id(expected_turn_id).is_none() {
        return Err(TURN_INACTIVE.into());
    }
    personal_chat::interrupt(ledger, profile, expected_turn_id).map_err(|error| {
        if error == "DEEPSEEK_HARNESS_TURN_NOT_OWNED" {
            TURN_INACTIVE
        } else {
            "PERSONAL_CHAT_STOP_UNCONFIRMED"
        }
    })?;
    Ok(json!({"session_id":profile.binding.session_id,"turn_id":expected_turn_id,"accepted":true}))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::session_service::runtime::{deepseek_harness, events::SessionRuntimeEvent};
    use crate::store::local_runs::channel_session_profiles::PersonalChatCreateIntent;

    const SESSION: &str = "managed:10000000-0000-4000-8000-000000000001";
    const OTHER: &str = "managed:10000000-0000-4000-8000-000000000002";
    const CREATE: &str = "fixture-create-chat";
    const NATIVE: &str = "fixture-native-chat";

    #[test]
    fn chat_surface_allows_only_embedded_main_and_settings_documents() {
        let embedded = if cfg!(windows) {
            "http://tauri.localhost/index.html"
        } else {
            "tauri://localhost/index.html"
        };
        let url = embedded.parse().unwrap();
        assert!(is_chat_surface("main", &url));
        assert!(is_chat_surface("settings", &url));
        for label in ["plugin", "conversation-preview", "settings-copy", ""] {
            assert!(!is_chat_surface(label, &url));
        }
        for invalid in [
            "http://127.0.0.1:18181/index.html",
            "http://plugin-ui.localhost/index.html",
            "http://tauri.localhost:18181/index.html",
            "http://tauri.localhost/other.html",
            "data:text/html,hello",
        ] {
            assert!(!is_chat_surface("main", &invalid.parse().unwrap()));
            assert!(!is_chat_surface("settings", &invalid.parse().unwrap()));
        }
    }

    struct TestRoot(PathBuf);

    impl Drop for TestRoot {
        fn drop(&mut self) {
            if self.0.starts_with(std::env::temp_dir()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn desktop_reads_only_the_owned_chat_and_projects_out_native_metadata() {
        let root = TestRoot(
            std::env::temp_dir().join(format!("himind-desktop-chat-{:x}", rand::random::<u128>())),
        );
        let ledger = LocalRunLedger::new(root.0.join("ledger.sqlite3"));
        let identity = LocalChannelIdentity {
            installation_id: "fixture-installation".into(),
            local_principal_id: "fixture-owner".into(),
        };
        ledger
            .reserve_personal_chat_session_create(
                CREATE,
                &PersonalChatCreateIntent {
                    managed_session_id: SESSION.into(),
                    installation_id: identity.installation_id.clone(),
                    local_principal_id: identity.local_principal_id.clone(),
                    policy_version: 1,
                    policy_sha256: "a".repeat(64),
                    create_binding: crate::store::local_runs::channel_session_profiles::test_personal_chat_binding(),
                },
            )
            .unwrap();
        ledger
            .mark_personal_chat_native_created(
                CREATE,
                &identity.installation_id,
                &identity.local_principal_id,
                NATIVE,
            )
            .unwrap();
        ledger
            .finish_personal_chat_session_create(
                CREATE,
                &identity.installation_id,
                &identity.local_principal_id,
            )
            .unwrap();
        for (sequence, kind) in [
            (1, "message.user"),
            (2, "tool.started"),
            (3, "message.assistant"),
        ] {
            ledger.append_session_event(&SessionRuntimeEvent {
                runtime_provider: deepseek_harness::PROVIDER.into(),
                provider_session_id: NATIVE.into(),
                provider_event_id: format!("fixture-native-event-{sequence}"),
                provider_sequence: Some(sequence),
                turn_id: Some("fixture-turn".into()),
                event_type: kind.into(),
                occurred_at_ms: None,
                payload: json!({"content":"visible message","opaque":"fixture-private-metadata"}),
            }).unwrap().unwrap();
        }
        let state = |owner, id: &str| {
            dispatch_owned_with_reconcile(
                &ledger,
                owner,
                ChatAction::State {
                    session_id: id.into(),
                    cursor: None,
                    direction: None,
                    limit: Some(8),
                },
                |_, _| Ok(json!({"live": false})),
            )
        };
        let current = state(&identity, SESSION).unwrap();
        assert_eq!(
            current["session"],
            json!({"session_id":SESSION,"execution_mode":"chat_only"})
        );
        assert_eq!(current["events"].as_array().unwrap().len(), 2);
        assert_eq!(
            current["events"][1]["event"]["event_type"],
            "message.assistant"
        );
        assert_eq!(current["live"], false);
        let serialized = current.to_string();
        assert!(!serialized.contains(NATIVE));
        assert!(!serialized.contains("fixture-private-metadata"));
        assert_eq!(state(&identity, OTHER).unwrap_err(), SESSION_UNAVAILABLE);
        assert_eq!(
            state(
                &LocalChannelIdentity {
                    local_principal_id: "foreign-owner".into(),
                    ..identity.clone()
                },
                SESSION
            )
            .unwrap_err(),
            SESSION_UNAVAILABLE
        );
        assert_eq!(
            dispatch_owned(
                &ledger,
                &identity,
                ChatAction::Interrupt {
                    session_id: SESSION.into(),
                    expected_turn_id: String::new(),
                }
            )
            .unwrap_err(),
            TURN_INACTIVE
        );
    }

    #[test]
    fn pagination_cursors_and_send_receipts_are_scoped_to_one_session() {
        let cursor = format!("{SESSION}:42");
        assert_eq!(
            HistoryDirection::Before.position(SESSION, Some(&cursor)),
            Ok(42)
        );
        assert_eq!(
            HistoryDirection::After.position(OTHER, Some(&cursor)),
            Err(PAGE_INVALID)
        );
        assert_eq!(
            HistoryDirection::Before.position(SESSION, None),
            Err(PAGE_INVALID)
        );
        assert_eq!(
            HistoryDirection::Latest.position(SESSION, Some(&cursor)),
            Err(PAGE_INVALID)
        );
        let request = desktop_request_id(SESSION, "fixture-request").unwrap();
        assert!(request.starts_with("im:desktop:"));
        assert_eq!(
            desktop_request_id(SESSION, "fixture-request").unwrap(),
            request
        );
        assert_ne!(
            desktop_request_id(OTHER, "fixture-request").unwrap(),
            request
        );
        assert_ne!(
            desktop_request_id(SESSION, "fixture-request-next").unwrap(),
            request
        );
        assert!(desktop_request_id(SESSION, "bad id").is_err());
        assert!(serde_json::from_value::<ChatAction>(json!({
            "operation":"text_send","session_id":SESSION,"request_id":"fixture-request",
            "content":"hello","file_grant_id":"fixture-file"
        }))
        .is_err());
    }
}
