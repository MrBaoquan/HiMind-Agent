//! Offline history of host-admitted official Harness conversations. This source
//! never launches ACP, scans the official client's files or reuses legacy IDs.
use crate::session_history::{
    associate_workspace, SessionCapabilities, SessionSource, SessionSourceStatus, SessionSummary,
    SessionTranscriptMessage, SessionTranscriptPage, SourceAvailability,
};
use crate::session_history_sources::ProviderScan;
use crate::store::local_runs::LocalRunLedger;
use crate::workspace_registry::Registry;
use sha2::{Digest, Sha256};

const PROVIDER: &str = super::runtime::deepseek_harness::PROVIDER;
const MAX_SESSIONS: usize = 10_000;

pub(super) fn scan(registry: &Registry) -> ProviderScan {
    let result = super::managed_ledger().and_then(|ledger| scan_with(&ledger, registry));
    match result {
        Ok(scan) => scan,
        Err(_) => ProviderScan {
            sessions: vec![],
            status: SessionSourceStatus {
                source: SessionSource::DeepSeekHarness,
                availability: SourceAvailability::Error,
                session_count: 0,
                error_code: Some("managed_history_unavailable".into()),
            },
        },
    }
}

pub(super) fn scan_with(
    ledger: &LocalRunLedger,
    registry: &Registry,
) -> Result<ProviderScan, String> {
    let (entries, mut partial) = ledger
        .managed_history_catalog(PROVIDER, MAX_SESSIONS)
        .map_err(|_| "MANAGED_HISTORY_UNAVAILABLE")?;
    let mut sessions = Vec::new();
    for entry in entries {
        let Some(workspace) = entry.reference.workspace_ref.as_deref() else {
            partial = true;
            continue;
        };
        let association = match associate_workspace(registry, workspace) {
            Ok(association)
                if entry.reference.project_id.as_deref().is_none_or(|id| {
                    association.as_ref().map(|hit| hit.project_id.as_str()) == Some(id)
                }) =>
            {
                association
            }
            _ => {
                partial = true;
                continue;
            }
        };
        let title = entry
            .title
            .as_deref()
            .unwrap_or("DeepSeek Harness 对话")
            .chars()
            .filter(|ch| !ch.is_control())
            .take(80)
            .collect();
        sessions.push(SessionSummary::new(
            SessionSource::DeepSeekHarness,
            entry.reference.provider_session_id,
            workspace.to_string(),
            title,
            entry
                .updated_at_ms
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|time| time.to_rfc3339()),
            Some(entry.message_count),
            SessionCapabilities {
                can_preview: true,
                can_open_original: false,
                can_resume: false,
            },
            association,
        )?);
    }
    Ok(ProviderScan {
        status: SessionSourceStatus {
            source: SessionSource::DeepSeekHarness,
            availability: if partial {
                SourceAvailability::Partial
            } else {
                SourceAvailability::Available
            },
            session_count: sessions.len(),
            error_code: partial.then(|| "managed_history_partial".into()),
        },
        sessions,
    })
}

pub(super) fn transcript(
    registry: &Registry,
    project: Option<&str>,
    native: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<SessionTranscriptPage, String> {
    transcript_with(
        &super::managed_ledger()?,
        registry,
        project,
        native,
        cursor,
        limit,
    )
}

pub(super) fn transcript_with(
    ledger: &LocalRunLedger,
    registry: &Registry,
    project: Option<&str>,
    native: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<SessionTranscriptPage, String> {
    let session_id = SessionSource::DeepSeekHarness.stable_session_id(native)?;
    let identity = format!("{:x}", Sha256::digest(session_id.as_bytes()));
    let (upper, before) = if let Some(cursor) = cursor {
        let parts: Vec<_> = cursor.split('.').collect();
        if parts.len() != 4 || parts[0] != "h1" || parts[1] != identity {
            return Err("SESSION_CURSOR_INVALID".into());
        }
        (
            Some(
                parts[2]
                    .parse::<u64>()
                    .map_err(|_| "SESSION_CURSOR_INVALID")?,
            ),
            Some(
                parts[3]
                    .parse::<u64>()
                    .map_err(|_| "SESSION_CURSOR_INVALID")?,
            ),
        )
    } else {
        (None, None)
    };
    let (reference, events, upper, before, more) = ledger
        .managed_history_page(PROVIDER, native, upper, before, limit)
        .map_err(|_| "MANAGED_HISTORY_UNAVAILABLE")?;
    let workspace = reference
        .workspace_ref
        .as_deref()
        .ok_or("SESSION_WORKSPACE_REQUIRED")?;
    let association = associate_workspace(registry, workspace)?;
    if reference
        .project_id
        .as_deref()
        .is_some_and(|id| association.as_ref().map(|hit| hit.project_id.as_str()) != Some(id))
        || project
            .is_some_and(|id| association.as_ref().map(|hit| hit.project_id.as_str()) != Some(id))
    {
        return Err("SESSION_NOT_FOUND".into());
    }
    let boundary = |before| format!("h1.{identity}.{upper}.{before}");
    let next = more.then(|| boundary(events.first().unwrap().sequence));
    let mut messages = Vec::new();
    for record in events {
        let event = record.event;
        let role = match event.event_type.as_str() {
            "message.user" => "user",
            "message.assistant" => "assistant",
            _ => return Err("SESSION_EVENT_INVALID".into()),
        };
        let content = event.payload["content"]
            .as_str()
            .ok_or("SESSION_EVENT_INVALID")?;
        messages.push(SessionTranscriptMessage {
            id: record.sequence.to_string(),
            role: role.into(),
            content: content.into(),
            // Observation/file timestamps cannot establish when work happened.
            timestamp: event
                .occurred_at_ms
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|time| time.to_rfc3339()),
            execution: None,
            files: vec![],
        });
    }
    Ok(SessionTranscriptPage {
        snapshot_cursor: Some(boundary(before)),
        session_id,
        through_seq: None,
        messages,
        next_cursor: next,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_service::runtime::{
        control::SessionRuntimeReference, events::SessionRuntimeEvent,
    };
    use serde_json::json;

    fn fixture() -> (std::path::PathBuf, LocalRunLedger, SessionRuntimeReference) {
        let root = std::env::temp_dir().join(format!("harness-history-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let ledger = LocalRunLedger::new(root.join("ledger.sqlite3"));
        let reference = SessionRuntimeReference::new_managed(
            PROVIDER,
            "same-native",
            Some(root.to_string_lossy().into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        for (index, (kind, time, payload)) in [
            (
                "message.user",
                Some(1_792_000_000_000),
                json!({"content":"build reports","private_reasoning":"NEVER_PROJECT"}),
            ),
            (
                "tool.completed",
                Some(1_792_000_001_000),
                json!({"content":"TOOL_SECRET","arguments":"NEVER_PROJECT"}),
            ),
            (
                "message.assistant",
                Some(1_792_000_002_000),
                json!({"content":"reports ready"}),
            ),
            ("message.user", None, json!({"content":"undated work"})),
        ]
        .into_iter()
        .enumerate()
        {
            ledger
                .append_session_event(&SessionRuntimeEvent {
                    runtime_provider: PROVIDER.into(),
                    provider_session_id: reference.provider_session_id.clone(),
                    provider_event_id: format!("native-{index}"),
                    provider_sequence: None,
                    turn_id: Some("turn".into()),
                    event_type: kind.into(),
                    occurred_at_ms: time,
                    payload,
                })
                .unwrap();
        }
        (root, ledger, reference)
    }

    #[test]
    fn official_history_is_distinct_offline_and_projects_only_admitted_message_fields() {
        let (root, ledger, reference) = fixture();
        let legacy = SessionRuntimeReference::new_managed(
            "himind.builtin",
            "same-native",
            Some(root.to_string_lossy().into()),
            None,
        )
        .unwrap();
        ledger.register_session_binding(&legacy).unwrap();
        let registry = Registry::default();
        let scan = scan_with(&ledger, &registry).unwrap();
        assert_eq!(scan.status.availability, SourceAvailability::Available);
        assert_eq!(scan.sessions.len(), 1);
        let session = &scan.sessions[0];
        assert_eq!(session.id, "deepseek-harness:same-native");
        assert_eq!(session.native_id, "same-native");
        assert_eq!(session.message_count, Some(3));
        assert!(!session.capabilities.can_resume);
        assert!(ledger
            .get_session_binding(&reference.session_id)
            .unwrap()
            .unwrap()
            .history_session_id
            .is_none());
        let page = transcript_with(&ledger, &registry, None, "same-native", None, 32).unwrap();
        let serialized = serde_json::to_string(&page).unwrap();
        assert!(!serialized.contains("NEVER_PROJECT"));
        assert!(!serialized.contains("TOOL_SECRET"));
        assert_eq!(page.messages.len(), 3);
        assert!(page.messages[0].timestamp.is_some());
        assert!(page.messages[2].timestamp.is_none());
        assert!(
            transcript_with(&ledger, &registry, Some("foreign"), "same-native", None, 32).is_err()
        );
        assert!(transcript_with(&ledger, &registry, None, "not-admitted", None, 32).is_err());
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ledger_pages_are_bound_to_native_identity_and_stable_after_appends_and_reopen() {
        let (root, ledger, reference) = fixture();
        let registry = Registry::default();
        let page = transcript_with(&ledger, &registry, None, "same-native", None, 1).unwrap();
        assert_eq!(page.messages[0].content, "undated work");
        ledger
            .append_session_event(&SessionRuntimeEvent {
                runtime_provider: PROVIDER.into(),
                provider_session_id: reference.provider_session_id.clone(),
                provider_event_id: "late".into(),
                provider_sequence: None,
                turn_id: Some("turn".into()),
                event_type: "message.assistant".into(),
                occurred_at_ms: Some(1_792_000_003_000),
                payload: json!({"content":"late append"}),
            })
            .unwrap();
        let reopened = LocalRunLedger::new(ledger.path());
        assert_eq!(
            transcript_with(
                &reopened,
                &registry,
                None,
                "same-native",
                page.snapshot_cursor.as_deref(),
                1
            )
            .unwrap(),
            page
        );
        let previous = transcript_with(
            &reopened,
            &registry,
            None,
            "same-native",
            page.next_cursor.as_deref(),
            1,
        )
        .unwrap();
        assert_eq!(previous.messages[0].content, "reports ready");
        let first = transcript_with(
            &reopened,
            &registry,
            None,
            "same-native",
            previous.next_cursor.as_deref(),
            1,
        )
        .unwrap();
        assert_eq!(first.messages[0].content, "build reports");
        assert!(first.next_cursor.is_none());
        assert!(transcript_with(
            &reopened,
            &registry,
            None,
            "other-native",
            page.snapshot_cursor.as_deref(),
            1
        )
        .is_err());
        assert_eq!(
            transcript_with(&reopened, &registry, None, "same-native", None, 1)
                .unwrap()
                .messages[0]
                .content,
            "late append"
        );
        drop(reopened);
        drop(ledger);
        std::fs::remove_dir_all(root).unwrap();
    }
}
