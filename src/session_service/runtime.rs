//! Negotiated runtime controls shared by workspace and extension sessions.
use serde_json::{json, Value};

pub(crate) mod claude;
mod claude_access;
mod claude_files;
#[cfg(windows)]
pub(crate) use claude_files::{
    read_selected_pinned_bytes, read_workspace_preview, workspace_file_identity,
    PinnedWorkspaceRead,
};
mod claude_interactions;
mod claude_mcp;
mod claude_native;
mod claude_wire;
pub(crate) mod codex;
mod codex_access;
pub(crate) mod codex_events;
pub(crate) mod codex_images;
pub(crate) mod codex_models;
mod codex_questions;
pub(crate) mod codex_rpc;
pub(crate) mod codex_skills;
pub(crate) mod codex_usage;
pub(crate) mod control;
pub(crate) mod controller;
pub(crate) mod deepseek_harness;
mod deepseek_harness_personal;
pub(crate) mod dsh;
pub(crate) mod dsh_review;
pub(crate) mod events;
mod file_review;
mod native_review;
pub(crate) mod personal_chat_scope;
pub(crate) mod preview;
pub(crate) mod replay;
pub(crate) mod subscription;
pub(crate) mod workbench_control;

// Windows can retain a share lock or an executable image mapping briefly
// after an owned test process has exited.
#[cfg(test)]
fn retry_fixture_sharing<T>(
    mut operation: impl FnMut() -> std::io::Result<T>,
    mut wait: impl FnMut(),
) -> std::io::Result<T> {
    for attempt in 0..=250 {
        match operation() {
            Err(error)
                if cfg!(windows)
                    && matches!(error.raw_os_error(), Some(32 | 33 | 1224))
                    && attempt < 250 =>
            {
                wait();
            }
            result => return result,
        }
    }
    unreachable!()
}

pub(crate) fn read_selected_workspace_bytes(
    workspace: &std::path::Path,
    selected: &std::path::Path,
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    claude_files::read_selected_bytes(workspace, selected, max_bytes)
}

pub(crate) fn read_selected_image(
    workspace: &std::path::Path,
    selected: &std::path::Path,
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    claude_files::read_selected_bytes(workspace, selected, max_bytes)
}

/// Capabilities describe the adapter's observed controls. History discovery,
/// launching an original client, and runtime installation have separate facts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SessionRuntimeCapabilities {
    pub supports_live_session: bool,
    pub supports_event_stream: bool,
    pub supports_message_inject: bool,
    pub supports_interrupt: bool,
    pub supports_approval: bool,
    pub supports_question: bool,
    pub supports_resume: bool,
    pub supports_artifact: bool,
}

impl SessionRuntimeCapabilities {
    pub(crate) fn as_json(self) -> Value {
        json!({
            "supports_live_session": self.supports_live_session,
            "supports_event_stream": self.supports_event_stream,
            "supports_message_inject": self.supports_message_inject,
            "supports_interrupt": self.supports_interrupt,
            "supports_approval": self.supports_approval,
            "supports_question": self.supports_question,
            "supports_resume": self.supports_resume,
            "supports_artifact": self.supports_artifact,
            "supports_remote_control": self.supports_message_inject
                || self.supports_interrupt
                || self.supports_approval
                || self.supports_question
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unprobed_runtime_has_no_implied_controls() {
        let snapshot = SessionRuntimeCapabilities::default().as_json();
        assert_eq!(snapshot.as_object().unwrap().len(), 9);
        assert!(snapshot
            .as_object()
            .unwrap()
            .values()
            .all(|value| value == false));
    }

    #[test]
    fn controls_are_independent_of_the_first_party_runtime() {
        let snapshot = SessionRuntimeCapabilities {
            supports_event_stream: true,
            supports_interrupt: true,
            supports_resume: true,
            supports_artifact: true,
            ..Default::default()
        }
        .as_json();
        assert_eq!(snapshot["supports_live_session"], false);
        assert_eq!(snapshot["supports_message_inject"], false);
        assert_eq!(snapshot["supports_approval"], false);
        assert_eq!(snapshot["supports_question"], false);
        assert_eq!(snapshot["supports_event_stream"], true);
        assert_eq!(snapshot["supports_interrupt"], true);
        assert_eq!(snapshot["supports_resume"], true);
        assert_eq!(snapshot["supports_artifact"], true);
        assert_eq!(snapshot["supports_remote_control"], true);
    }
}
