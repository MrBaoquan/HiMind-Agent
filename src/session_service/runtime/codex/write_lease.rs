//! Workspace coordination follows the exact native turn, not its interrupt ACK.
//! No native policy, tool configuration, command text or output is changed here.
use super::Access;
use crate::workspace_lease::RuntimeLeaseGuard;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;

#[derive(Default)]
pub(super) struct WriteLeases {
    held: Option<Held>,
    closed: bool,
}

struct Held {
    guard: RuntimeLeaseGuard,
    native: String,
    turn: Option<String>,
    observations: HashMap<String, Progress>,
    uncertain: bool,
}

#[derive(Default)]
struct Progress {
    terminal: bool,
    uncertain: bool,
    items: HashMap<String, bool>,
}

impl Progress {
    fn observe(&mut self, method: &str, params: &Value) {
        if method == "turn/completed" {
            if matches!(
                params["turn"]["status"].as_str(),
                Some("completed" | "interrupted" | "failed")
            ) {
                self.terminal = true;
            } else {
                self.uncertain = true;
            }
            return;
        }
        if !matches!(method, "item/started" | "item/completed") {
            return;
        }
        let item = &params["item"];
        let kind = item["type"].as_str().unwrap_or_default();
        if matches!(
            kind,
            "userMessage"
                | "agentMessage"
                | "reasoning"
                | "plan"
                | "webSearch"
                | "contextCompaction"
                | "enteredReviewMode"
                | "exitedReviewMode"
        ) {
            return;
        }
        let Some(id) = item["id"]
            .as_str()
            .and_then(super::super::events::native_item_id)
        else {
            self.uncertain = true;
            return;
        };
        if self.items.len() >= 4096 && !self.items.contains_key(id) {
            self.uncertain = true;
            return;
        }
        let completed = method == "item/completed"
            && match kind {
                "commandExecution" => {
                    item["status"] == "declined"
                        || (matches!(item["status"].as_str(), Some("completed" | "failed"))
                            && item["exitCode"].as_i64().is_some())
                }
                "fileChange" | "mcpToolCall" | "dynamicToolCall" => matches!(
                    item["status"].as_str(),
                    Some("completed" | "failed" | "declined")
                ),
                // A new tool type is not evidence that local work has drained.
                _ => false,
            };
        let settled = self.items.entry(id.into()).or_default();
        *settled |= completed;
    }

    fn settled(&self) -> bool {
        self.terminal && !self.uncertain && self.items.values().all(|done| *done)
    }
}

impl WriteLeases {
    pub(super) fn reserve(
        &mut self,
        workspace: &str,
        native: &str,
        request: &str,
        access: Access,
        target: Option<&str>,
    ) -> Result<bool, String> {
        if self.closed {
            return Err("CODEX_CONTROL_CLOSED".into());
        }
        if !access.writable() {
            return Ok(false);
        }
        if self.held.is_some() {
            return Err("CODEX_WORKSPACE_WRITE_BUSY".into());
        }
        let identity = format!(
            "managed-codex:{:x}",
            Sha256::digest(
                serde_json::to_vec(&(native, request)).map_err(|_| "CODEX_COMMAND_INVALID")?
            )
        );
        let target = target
            .map(|id| format!("conversation:{id}"))
            .unwrap_or_default();
        let guard =
            RuntimeLeaseGuard::acquire_for_target(Path::new(workspace), &identity, &target, 900)
                .map_err(|_| "CODEX_WORKSPACE_WRITE_BUSY")?;
        self.held = Some(Held {
            guard,
            native: native.into(),
            turn: None,
            observations: HashMap::new(),
            uncertain: false,
        });
        Ok(true)
    }

    pub(super) fn bind(&mut self, native: &str, turn: &str) {
        if let Some(held) = self.held.as_mut().filter(|held| held.native == native) {
            held.turn = Some(turn.into());
            held.observations.retain(|id, _| id == turn);
        }
        self.release_settled();
    }

    pub(super) fn rejected(&mut self, native: &str) {
        // A native error accompanied by execution observations is not a clean
        // pre-dispatch rejection. Preserve that fence for reconciliation.
        if self.held.as_ref().is_some_and(|held| {
            held.native == native && held.turn.is_none() && held.observations.is_empty()
        }) {
            self.held.take();
        }
    }

    pub(super) fn observe(&mut self, message: &Value) {
        let Some(held) = self.held.as_mut() else {
            return;
        };
        let params = &message["params"];
        if params["threadId"].as_str() != Some(held.native.as_str()) {
            return;
        }
        let Some(turn) = params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str())
            .and_then(super::super::events::native_item_id)
        else {
            return;
        };
        if held
            .turn
            .as_deref()
            .is_some_and(|expected| expected != turn)
        {
            return;
        }
        let method = message["method"].as_str().unwrap_or_default();
        if !matches!(
            method,
            "turn/started" | "turn/completed" | "item/started" | "item/completed"
        ) {
            return;
        }
        if held.observations.len() >= 64 && !held.observations.contains_key(turn) {
            held.uncertain = true;
            return;
        }
        held.observations
            .entry(turn.into())
            .or_default()
            .observe(method, params);
        self.release_settled();
    }

    fn release_settled(&mut self) {
        if self.held.as_ref().is_some_and(|held| {
            !held.uncertain
                && held
                    .turn
                    .as_ref()
                    .is_some_and(|turn| held.observations.get(turn).is_some_and(Progress::settled))
        }) {
            self.held.take();
        }
    }

    /// The caller must have reaped the owned process tree, not just received a
    /// transport shutdown or turn-cancellation acknowledgement.
    pub(super) fn process_drained(&mut self) {
        self.closed = true;
        self.held.take();
    }
}

impl Drop for WriteLeases {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            // Unknown native work must not lose its OS-backed fence merely
            // because the controller or a handler is being dropped.
            std::mem::forget(held.guard);
            eprintln!(
                "Codex workspace fence retained: native settlement or process drain unproven"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::codex_policy::Sandbox;
    use serde_json::json;

    fn workspace() -> String {
        let path =
            std::env::temp_dir().join(format!("codex-write-lease-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&path).unwrap();
        crate::workspace_registry::normalize_path(&crate::extension_workspace::display_path(&path))
            .unwrap()
    }

    fn reserve(workspace: &str) -> WriteLeases {
        let mut leases = WriteLeases::default();
        assert!(leases
            .reserve(
                workspace,
                "native",
                "request",
                Access::Native(Sandbox::FullAccess),
                None,
            )
            .unwrap());
        leases
    }

    fn terminal(turn: &str, status: &str) -> Value {
        json!({"method":"turn/completed","params":{"threadId":"native","turn":{"id":turn,"status":status}}})
    }

    fn command(method: &str, turn: &str, exit: Value) -> Value {
        json!({"method":method,"params":{"threadId":"native","turnId":turn,"item":{"id":"command-1","type":"commandExecution","status":"completed","exitCode":exit}}})
    }

    #[test]
    fn readonly_modes_need_no_write_lease_and_all_writable_modes_respect_foreign_owners() {
        let root = workspace();
        let foreign = RuntimeLeaseGuard::acquire(Path::new(&root), "foreign", 60).unwrap();
        let mut leases = WriteLeases::default();
        for access in [Access::Text, Access::Native(Sandbox::ReadOnly)] {
            assert!(!leases
                .reserve(&root, "native", "request", access, None)
                .unwrap());
        }
        for access in [
            Access::Workspace,
            Access::Unelevated,
            Access::Native(Sandbox::WorkspaceWrite),
            Access::Native(Sandbox::FullAccess),
        ] {
            assert_eq!(
                leases
                    .reserve(&root, "native", "request", access, None)
                    .unwrap_err(),
                "CODEX_WORKSPACE_WRITE_BUSY"
            );
        }
        drop(foreign);
    }

    #[test]
    fn cancellation_keeps_the_fence_until_the_original_command_reports_an_exit() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.bind("native", "turn-1");
        leases.observe(&command("item/started", "turn-1", Value::Null));
        leases.observe(&terminal("turn-1", "interrupted"));
        assert!(RuntimeLeaseGuard::acquire(Path::new(&root), "other", 60).is_err());
        leases.observe(&command("item/completed", "turn-1", Value::Null));
        assert!(leases.held.is_some());
        leases.observe(&command("item/completed", "turn-1", json!(0)));
        assert!(leases.held.is_none());
        drop(RuntimeLeaseGuard::acquire(Path::new(&root), "other", 60).unwrap());
    }

    #[test]
    fn terminal_before_the_start_receipt_waits_for_exact_turn_binding() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.observe(&terminal("old-turn", "completed"));
        leases.observe(&terminal("turn-1", "completed"));
        assert!(leases.held.is_some());
        leases.bind("native", "turn-1");
        assert!(leases.held.is_none());
    }

    #[test]
    fn stale_turns_and_other_sessions_cannot_release_the_current_writer() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.bind("native", "turn-1");
        leases.observe(&terminal("old-turn", "completed"));
        let mut other = terminal("turn-1", "completed");
        other["params"]["threadId"] = json!("other-native");
        leases.observe(&other);
        assert!(leases.held.is_some());
        leases.observe(&terminal("turn-1", "completed"));
        assert!(leases.held.is_none());
    }

    #[test]
    fn unknown_start_receipt_cannot_be_settled_by_an_unbound_terminal_event() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.observe(&terminal("possible-turn", "completed"));
        assert!(leases.held.is_some());
        leases.process_drained();
        assert!(leases.held.is_none());
    }

    #[test]
    fn drained_controller_cannot_acquire_a_new_lease_from_an_inflight_handler() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.process_drained();
        for access in [Access::Workspace, Access::Text] {
            assert_eq!(
                leases.reserve(&root, "native", "late-request", access, None),
                Err("CODEX_CONTROL_CLOSED".into())
            );
        }
        assert!(leases.held.is_none());
        drop(RuntimeLeaseGuard::acquire(Path::new(&root), "other", 60).unwrap());
    }

    #[test]
    fn unrecognized_tool_completion_retains_the_fence_until_process_drain() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.bind("native", "turn-1");
        leases.observe(&json!({"method":"item/completed","params":{"threadId":"native","turnId":"turn-1","item":{"id":"future-tool","type":"unknownTool","status":"completed"}}}));
        leases.observe(&terminal("turn-1", "completed"));
        assert!(leases.held.is_some());
        leases.process_drained();
    }

    #[test]
    fn native_rejection_releases_only_without_execution_observations() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.rejected("native");
        assert!(leases.held.is_none());
        assert!(leases
            .reserve(&root, "native", "new-request", Access::Workspace, None)
            .unwrap());
        leases.observe(&command("item/started", "turn-1", Value::Null));
        leases.rejected("native");
        assert!(leases.held.is_some());
        leases.process_drained();
    }

    #[test]
    fn repeated_completion_and_start_frames_do_not_reopen_a_settled_item() {
        let root = workspace();
        let mut leases = reserve(&root);
        leases.bind("native", "turn-1");
        leases.observe(&command("item/completed", "turn-1", json!(0)));
        leases.observe(&command("item/started", "turn-1", Value::Null));
        leases.observe(&terminal("turn-1", "completed"));
        assert!(leases.held.is_none());
    }

    #[test]
    fn observation_limit_keeps_unknown_work_fenced() {
        let root = workspace();
        let mut leases = reserve(&root);
        for index in 0..65 {
            leases.observe(&terminal(&format!("turn-{index}"), "completed"));
        }
        leases.bind("native", "turn-1");
        assert!(leases.held.is_some());
        leases.process_drained();
    }
}
