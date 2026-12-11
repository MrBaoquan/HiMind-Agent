//! Runtime-neutral control boundary. Provider wire formats stay in adapters.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Links a stable managed identity to both its read-only history key and the
/// provider-native address used by a runtime adapter.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionRuntimeReference {
    pub session_id: String,
    pub runtime_provider: String,
    pub provider_session_id: String,
    #[serde(default)]
    pub history_session_id: Option<String>,
    #[serde(default)]
    pub workspace_ref: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

impl SessionRuntimeReference {
    /// Owners use normalized workspace keys, but persisted bindings can contain
    /// display paths (backslashes on Windows). Check the exact normalized scope
    /// without rewriting the binding or accepting parent/child directories.
    pub(super) fn matches_owner(&self, provider: &str, normalized_workspace: &str) -> bool {
        self.runtime_provider == provider
            && self
                .workspace_ref
                .as_deref()
                .and_then(|scope| crate::workspace_registry::normalize_path(scope).ok())
                .is_some_and(|scope| {
                    crate::workspace_registry::paths_equal(normalized_workspace, &scope)
                })
    }

    pub(crate) fn new_managed(
        runtime_provider: &str,
        provider_session_id: &str,
        workspace_ref: Option<String>,
        project_id: Option<String>,
    ) -> Result<Self, String> {
        Self::new(
            format!("managed:{}", new_managed_session_id()?),
            runtime_provider.to_string(),
            provider_session_id.to_string(),
            None,
            workspace_ref,
            project_id,
        )
    }

    pub(crate) fn for_runtime(
        runtime_provider: &str,
        provider_session_id: &str,
    ) -> Result<Self, String> {
        let session_id = format!("runtime:{runtime_provider}:{provider_session_id}");
        Self::new(
            session_id,
            runtime_provider.to_string(),
            provider_session_id.to_string(),
            None,
            None,
            None,
        )
    }

    pub(crate) fn from_history(
        history: &crate::session_history::SessionSummary,
        runtime_provider: &str,
    ) -> Result<Self, String> {
        let history_session_id = history.source.stable_session_id(&history.native_id)?;
        if history_session_id != history.id {
            return Err("SESSION_REFERENCE_HISTORY_MISMATCH".into());
        }
        Self::new(
            format!("managed:{}", new_managed_session_id()?),
            runtime_provider.to_string(),
            history.native_id.clone(),
            Some(history_session_id),
            (!history.working_directory.trim().is_empty())
                .then(|| history.working_directory.clone()),
            history.project_id.clone(),
        )
    }

    pub(crate) fn attach_history(
        &self,
        history: &crate::session_history::SessionSummary,
    ) -> Result<Self, String> {
        let mut reference = self.clone();
        let history_session_id = history.source.stable_session_id(&history.native_id)?;
        if history.id != history_session_id || history.native_id != self.provider_session_id {
            return Err("SESSION_REFERENCE_HISTORY_MISMATCH".into());
        }
        reference.history_session_id = Some(history_session_id);
        reference.workspace_ref = (!history.working_directory.trim().is_empty())
            .then(|| history.working_directory.clone());
        reference.project_id = history.project_id.clone();
        reference.validate()?;
        Ok(reference)
    }

    fn new(
        session_id: String,
        runtime_provider: String,
        provider_session_id: String,
        history_session_id: Option<String>,
        workspace_ref: Option<String>,
        project_id: Option<String>,
    ) -> Result<Self, String> {
        let value = Self {
            session_id,
            runtime_provider,
            provider_session_id,
            history_session_id,
            workspace_ref,
            project_id,
        };
        value.validate()?;
        Ok(value)
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        Self::validate_fields(
            &self.session_id,
            &self.runtime_provider,
            &self.provider_session_id,
            self.history_session_id.as_deref(),
            self.workspace_ref.as_deref(),
            self.project_id.as_deref(),
        )
    }

    pub(crate) fn validate_fields(
        session_id: &str,
        runtime_provider: &str,
        provider_session_id: &str,
        history_session_id: Option<&str>,
        workspace_ref: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<(), String> {
        let is_managed_id = session_id.strip_prefix("managed:").is_some_and(|value| {
            value.len() == 36
                && value.bytes().enumerate().all(|(index, byte)| match index {
                    8 | 13 | 18 | 23 => byte == b'-',
                    _ => byte.is_ascii_hexdigit(),
                })
        });
        if !is_managed_id
            && (session_id.trim().is_empty()
                || session_id.len() > 2048
                || session_id.chars().any(char::is_control))
        {
            return Err("SESSION_REFERENCE_ID_INVALID".into());
        }
        if runtime_provider.is_empty()
            || runtime_provider.len() > 128
            || !runtime_provider
                .bytes()
                .all(|value| value.is_ascii_alphanumeric() || b"._-".contains(&value))
        {
            return Err("SESSION_REFERENCE_PROVIDER_INVALID".into());
        }
        if provider_session_id.trim().is_empty()
            || provider_session_id.len() > 512
            || provider_session_id.chars().any(char::is_control)
        {
            return Err("SESSION_REFERENCE_NATIVE_ID_INVALID".into());
        }
        if !is_managed_id {
            let legacy_matches = match history_session_id {
                Some(history_id) => session_id.strip_prefix("history:") == Some(history_id),
                None => {
                    session_id
                        .strip_prefix("runtime:")
                        .and_then(|id| id.split_once(':'))
                        == Some((runtime_provider, provider_session_id))
                }
            };
            if !legacy_matches {
                return Err("SESSION_REFERENCE_IDENTITY_MISMATCH".into());
            }
        }
        if let Some(history_id) = history_session_id {
            let (source, native_id) = history_id
                .split_once(':')
                .ok_or("SESSION_REFERENCE_HISTORY_INVALID")?;
            let source = match source {
                "dsh" => crate::session_history::SessionSource::Dsh,
                "acp" => crate::session_history::SessionSource::Acp,
                "claude_code" => crate::session_history::SessionSource::ClaudeCode,
                "codex" => crate::session_history::SessionSource::Codex,
                "opencode" => crate::session_history::SessionSource::OpenCode,
                _ => return Err("SESSION_REFERENCE_HISTORY_INVALID".into()),
            };
            if source.stable_session_id(native_id)?.as_str() != history_id
                || native_id != provider_session_id
            {
                return Err("SESSION_REFERENCE_HISTORY_MISMATCH".into());
            }
        }
        if workspace_ref.is_some_and(|value| {
            value.trim().is_empty() || value.len() > 4096 || value.chars().any(char::is_control)
        }) {
            return Err("SESSION_REFERENCE_WORKSPACE_INVALID".into());
        }
        if project_id.is_some_and(|value| {
            value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control)
        }) {
            return Err("SESSION_REFERENCE_PROJECT_INVALID".into());
        }
        Ok(())
    }
}

pub(in crate::session_service) fn new_managed_session_id() -> Result<String, String> {
    use rand::RngCore;

    let mut bytes = [0_u8; 16];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "SESSION_REFERENCE_ID_GENERATION_FAILED".to_string())?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8],
        bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}

/// A native session reference is meaningful only within its runtime provider.
/// Dashboard claim tokens and delivery bookkeeping are not adapter inputs.
pub(crate) struct SessionRuntimeCommand<'a> {
    pub session: &'a SessionRuntimeReference,
    pub command_type: &'a str,
    pub payload: &'a Value,
}

#[derive(Debug, PartialEq)]
pub(crate) enum SessionControlOutcome {
    Succeeded(Value),
    Unsupported(String),
    Deferred(String),
    Failed(String),
}

impl SessionControlOutcome {
    /// Preserve the existing Dashboard acknowledgement contract.
    pub(crate) fn into_gateway_result(self) -> (&'static str, Value, String) {
        match self {
            Self::Succeeded(value) => ("succeeded", value, String::new()),
            Self::Unsupported(error) => ("unsupported", json!({}), error),
            Self::Deferred(error) => ("defer", json!({}), error),
            Self::Failed(error) => ("failed", json!({}), error),
        }
    }
}

pub(crate) trait SessionRuntimeAdapter {
    fn provider(&self) -> &str;
    fn execute(&self, command: &SessionRuntimeCommand<'_>) -> SessionControlOutcome;
}

pub(crate) fn dispatch(
    adapter: &dyn SessionRuntimeAdapter,
    command: &SessionRuntimeCommand<'_>,
) -> SessionControlOutcome {
    if let Err(error) = command.session.validate() {
        return SessionControlOutcome::Failed(error);
    }
    if command.session.runtime_provider != adapter.provider() {
        return SessionControlOutcome::Unsupported(format!(
            "本机 Agent 不承载 {} 运行时",
            command.session.runtime_provider
        ));
    }
    adapter.execute(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct ExternalAdapter {
        calls: Cell<usize>,
    }

    impl SessionRuntimeAdapter for ExternalAdapter {
        fn provider(&self) -> &str {
            "fixture.external"
        }

        fn execute(&self, command: &SessionRuntimeCommand<'_>) -> SessionControlOutcome {
            self.calls.set(self.calls.get() + 1);
            SessionControlOutcome::Succeeded(json!({
                "session": command.session.provider_session_id,
                "session_id": command.session.session_id,
                "command": command.command_type,
                "payload": command.payload,
            }))
        }
    }

    #[test]
    fn external_adapter_receives_native_reference_and_payload_without_dsh_translation() {
        let adapter = ExternalAdapter {
            calls: Cell::new(0),
        };
        let payload = json!({"request_id":"request-1","content":"继续"});
        let session =
            SessionRuntimeReference::for_runtime("fixture.external", "native:session-1").unwrap();
        let command = SessionRuntimeCommand {
            session: &session,
            command_type: "message.inject",
            payload: &payload,
        };
        assert_eq!(
            dispatch(&adapter, &command),
            SessionControlOutcome::Succeeded(json!({
                "session":"native:session-1",
                "session_id":"runtime:fixture.external:native:session-1",
                "command":"message.inject", "payload":payload,
            }))
        );
        assert_eq!(adapter.calls.get(), 1);
    }

    #[test]
    fn provider_mismatch_never_calls_an_adapter_even_with_the_same_native_id() {
        let adapter = ExternalAdapter {
            calls: Cell::new(0),
        };
        let payload = json!({});
        for provider in ["himind.builtin", "personal.codex"] {
            let session =
                SessionRuntimeReference::for_runtime(provider, "native:session-1").unwrap();
            let command = SessionRuntimeCommand {
                session: &session,
                command_type: "session.interrupt",
                payload: &payload,
            };
            assert_eq!(
                dispatch(&adapter, &command),
                SessionControlOutcome::Unsupported(format!("本机 Agent 不承载 {provider} 运行时"))
            );
        }
        assert_eq!(adapter.calls.get(), 0);
    }

    #[test]
    fn invalid_managed_identity_never_reaches_an_adapter() {
        let adapter = ExternalAdapter {
            calls: Cell::new(0),
        };
        let payload = json!({});
        let mut session =
            SessionRuntimeReference::for_runtime("fixture.external", "native-1").unwrap();
        session.session_id = "runtime:fixture.external:other".into();
        let command = SessionRuntimeCommand {
            session: &session,
            command_type: "session.interrupt",
            payload: &payload,
        };
        assert_eq!(
            dispatch(&adapter, &command),
            SessionControlOutcome::Failed("SESSION_REFERENCE_IDENTITY_MISMATCH".into())
        );
        assert_eq!(adapter.calls.get(), 0);
    }

    #[test]
    fn identical_native_ids_are_namespaced_by_runtime_provider() {
        let dsh = SessionRuntimeReference::for_runtime("himind.builtin", "session-1").unwrap();
        let codex = SessionRuntimeReference::for_runtime("personal.codex", "session-1").unwrap();
        assert_ne!(dsh.session_id, codex.session_id);
        assert_eq!(dsh.provider_session_id, codex.provider_session_id);
    }

    #[test]
    fn history_reference_preserves_source_identity_and_project_association() {
        let history = crate::session_history::SessionSummary::new(
            crate::session_history::SessionSource::Codex,
            "native-1".into(),
            "C:/projects/demo".into(),
            "Demo".into(),
            None,
            Some(2),
            crate::session_history::SessionCapabilities::default(),
            Some(crate::session_history::WorkspaceAssociation {
                project_id: "project-1".into(),
                project_name: "Demo".into(),
                binding_path: "C:/projects/demo".into(),
            }),
        )
        .unwrap();
        let reference = SessionRuntimeReference::from_history(&history, "personal.codex").unwrap();
        assert!(reference.session_id.starts_with("managed:"));
        assert_eq!(
            reference.history_session_id.as_deref(),
            Some("codex:native-1")
        );
        assert_eq!(reference.runtime_provider, "personal.codex");
        assert_eq!(reference.provider_session_id, "native-1");
        assert_eq!(reference.workspace_ref.as_deref(), Some("C:/projects/demo"));
        assert_eq!(reference.project_id.as_deref(), Some("project-1"));
    }

    #[test]
    fn history_and_native_addresses_must_describe_the_same_session() {
        let error = SessionRuntimeReference::new(
            "history:codex:session-a".into(),
            "personal.codex".into(),
            "session-b".into(),
            Some("codex:session-a".into()),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(error, "SESSION_REFERENCE_HISTORY_MISMATCH");
    }

    #[test]
    fn owner_matches_display_paths_but_rejects_other_scopes() {
        for provider in ["personal.claude", "acp.deepseek-harness"] {
            let mut binding = SessionRuntimeReference::new_managed(
                provider,
                "native-1",
                Some(r"\\?\E:\工作区\demo".into()),
                None,
            )
            .unwrap();
            assert!(binding.matches_owner(provider, "E:/工作区/demo"));
            assert!(!binding.matches_owner(provider, "E:/工作区"));
            assert!(!binding.matches_owner(provider, "E:/工作区/demo/sub"));
            assert!(!binding.matches_owner("personal.codex", "E:/工作区/demo"));
            binding.workspace_ref = Some(r"E:工作区\demo".into());
            assert!(!binding.matches_owner(provider, "E:/工作区/demo"));
            binding.workspace_ref = None;
            assert!(!binding.matches_owner(provider, "E:/工作区/demo"));
        }
    }

    #[test]
    fn runtime_reference_rejects_invalid_identifiers_and_unknown_history_sources() {
        for (provider, native_id) in [
            ("", "session"),
            ("personal.codex ", "session"),
            ("personal.codex", " "),
            ("personal.codex", "bad\nvalue"),
        ] {
            assert!(SessionRuntimeReference::for_runtime(provider, native_id).is_err());
        }
        let error = SessionRuntimeReference::new(
            "history:unknown:session".into(),
            "personal.codex".into(),
            "session".into(),
            Some("unknown:session".into()),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(error, "SESSION_REFERENCE_HISTORY_INVALID");
    }

    #[test]
    fn gateway_acknowledgements_preserve_result_and_failure_categories() {
        let result = json!({"result":{"queued":true}});
        assert_eq!(
            SessionControlOutcome::Succeeded(result.clone()).into_gateway_result(),
            ("succeeded", result, String::new())
        );
        for (outcome, status) in [
            (
                SessionControlOutcome::Unsupported("method missing".into()),
                "unsupported",
            ),
            (SessionControlOutcome::Deferred("timeout".into()), "defer"),
            (SessionControlOutcome::Failed("denied".into()), "failed"),
        ] {
            let (actual, value, error) = outcome.into_gateway_result();
            assert_eq!(actual, status);
            assert_eq!(value, json!({}));
            assert!(!error.is_empty());
        }
    }
}
