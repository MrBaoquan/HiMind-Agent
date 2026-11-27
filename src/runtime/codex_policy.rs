//! Shared native Codex sandbox vocabulary; this owns no session or run state.
//!
//! Sandbox and approval are distinct. A local read-only sandbox does not make
//! external MCP/plugin operations read-only. Native configured capabilities are
//! inherited, not force-enabled. `never` does not implement interactive approval
//! or questions and may cause native integrations requiring them to be rejected.
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    FullAccess,
}

impl Sandbox {
    pub(crate) fn cli_sandbox(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::FullAccess => "danger-full-access",
        }
    }

    pub(crate) fn rpc_thread_sandbox(self) -> &'static str {
        self.cli_sandbox()
    }

    /// No additional network boolean is imposed. RPC sandbox defaults and CLI
    /// personal/project config defaults are distinct native inputs; this helper
    /// does not claim that they produce identical network authorization.
    pub(crate) fn rpc_turn_policy(self, workspace: &str) -> Value {
        match self {
            Self::ReadOnly => json!({"type":"readOnly"}),
            Self::WorkspaceWrite => {
                json!({"type":"workspaceWrite","writableRoots":[workspace]})
            }
            // cwd is context, never a filesystem boundary in Full Access.
            Self::FullAccess => json!({"type":"dangerFullAccess"}),
        }
    }
}

pub(crate) fn approval_policy() -> &'static str {
    "never"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_and_rpc_use_one_explicit_sandbox_mapping() {
        for (mode, expected) in [
            (Sandbox::ReadOnly, "read-only"),
            (Sandbox::WorkspaceWrite, "workspace-write"),
            (Sandbox::FullAccess, "danger-full-access"),
        ] {
            assert_eq!(mode.cli_sandbox(), expected);
            assert_eq!(mode.rpc_thread_sandbox(), expected);
        }
    }

    #[test]
    fn full_access_does_not_claim_a_cwd_or_network_sandbox() {
        assert_eq!(
            Sandbox::FullAccess.rpc_turn_policy("C:/context"),
            json!({"type":"dangerFullAccess"})
        );
        assert_eq!(approval_policy(), "never");
    }

    #[test]
    fn native_defaults_do_not_force_network_or_external_tools() {
        assert_eq!(
            Sandbox::ReadOnly.rpc_turn_policy("C:/context"),
            json!({"type":"readOnly"})
        );
        assert_eq!(
            Sandbox::WorkspaceWrite.rpc_turn_policy("C:/context"),
            json!({"type":"workspaceWrite","writableRoots":["C:/context"]})
        );
        for mode in [
            Sandbox::ReadOnly,
            Sandbox::WorkspaceWrite,
            Sandbox::FullAccess,
        ] {
            let policy = mode.rpc_turn_policy("C:/context");
            for absent in [
                "networkAccess",
                "mcp_servers",
                "plugins",
                "excludeTmpdirEnvVar",
            ] {
                assert!(policy.get(absent).is_none());
            }
        }
    }
}
