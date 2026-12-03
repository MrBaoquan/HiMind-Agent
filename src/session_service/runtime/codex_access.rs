//! Explicit, immutable managed-session tool access. Old bindings stay text-only.
use crate::runtime::codex_policy::Sandbox;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Access {
    #[default]
    Text,
    Workspace,
    Unelevated,
    Native(Sandbox),
}

impl Access {
    pub(super) fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("text_suggestions") => Ok(Self::Text),
            Some("workspace_tools") => Ok(Self::Workspace),
            Some("workspace_tools_unelevated") if cfg!(windows) => Ok(Self::Unelevated),
            Some("read_only") => Ok(Self::Native(Sandbox::ReadOnly)),
            Some("workspace_write") => Ok(Self::Native(Sandbox::WorkspaceWrite)),
            Some("full_access") => Ok(Self::Native(Sandbox::FullAccess)),
            _ => Err("CODEX_EXECUTION_ACCESS_INVALID".into()),
        }
    }

    pub(super) fn is_native(self) -> bool {
        matches!(self, Self::Native(_))
    }

    pub(super) fn writable(self) -> bool {
        !matches!(self, Self::Text | Self::Native(Sandbox::ReadOnly))
    }

    pub(super) fn approval_policy(self) -> &'static str {
        match self {
            Self::Native(Sandbox::WorkspaceWrite) => "on-request",
            _ => crate::runtime::codex_policy::approval_policy(),
        }
    }

    pub(super) fn persisted_value(self) -> Option<&'static str> {
        match self {
            Self::Text => None,
            Self::Workspace => Some("workspace_tools"),
            Self::Unelevated => Some("workspace_tools_unelevated"),
            Self::Native(Sandbox::ReadOnly) => Some("read_only"),
            Self::Native(Sandbox::WorkspaceWrite) => Some("workspace_write"),
            Self::Native(Sandbox::FullAccess) => Some("full_access"),
        }
    }

    pub(super) fn sandbox(self) -> &'static str {
        match self {
            Self::Text => "read-only",
            Self::Workspace | Self::Unelevated => "workspace-write",
            Self::Native(mode) => mode.rpc_thread_sandbox(),
        }
    }

    pub(super) fn turn_policy(self, workspace: &str) -> Value {
        match self {
            Self::Text => json!({"type":"readOnly","networkAccess":false}),
            Self::Workspace | Self::Unelevated => {
                json!({"type":"workspaceWrite","writableRoots":[workspace],
                "networkAccess":false,"excludeTmpdirEnvVar":true,"excludeSlashTmp":true})
            }
            Self::Native(mode) => mode.rpc_turn_policy(workspace),
        }
    }

    pub(super) fn config(self, base: &Value) -> Value {
        if self.is_native() {
            // Inherit native configuration; do not reuse legacy disable
            // overrides and do not force configured integrations on.
            return json!({"features.default_mode_request_user_input":true});
        }
        let mut config = base.clone();
        config["features.apps"] = json!(false);
        config["features.shell_tool"] = json!(self != Self::Text);
        config["features.multi_agent"] = json!(false);
        config["features.hooks"] = json!(false);
        config["features.image_generation"] = json!(false);
        if self != Self::Text {
            config["features.default_mode_request_user_input"] = json!(true);
        }
        if self == Self::Unelevated {
            config["windows.sandbox"] = json!("unelevated");
        }
        config
    }

    pub(super) fn instructions(self) -> &'static str {
        match self {
            Self::Text => "This managed conversation provides text suggestions. Do not call tools, run commands, modify files, or contact external services. Return only user-visible text or the structured proposal the user requests.",
            Self::Workspace | Self::Unelevated => "This managed conversation has explicit workspace tool access. Use native file and shell tools only for the user's requested work inside this conversation's cwd. Do not modify files outside cwd, request elevated/full access, install software, change global configuration, read credentials, contact external services, or delegate to subagents. Network, MCP, plugins, hooks and generic approval/question handling are not provided by this integration. If a required operation is blocked, report the failure and stop; do not bypass the sandbox or retry through a different permission path. Distinguish actual native file changes and command exit codes from proposed changes and unexecuted checks.",
            Self::Native(Sandbox::ReadOnly) => "Use configured native Codex capabilities for the user's requested analysis. Local filesystem access is read-only; do not claim this constrains external MCP or plugin side effects. Report a native permission rejection honestly rather than bypassing it. Distinguish observed actions and tests from proposals.",
            Self::Native(Sandbox::WorkspaceWrite) => "Use configured native Codex tools to perform the user's requested development within the native workspace sandbox. External MCP and plugins have their own authorization and side-effect boundaries; the local sandbox does not constrain them all. Report actual edits, command exits and tests; do not bypass a rejection.",
            Self::Native(Sandbox::FullAccess) => "The user explicitly selected native Codex Full Access. Use configured native capabilities for the requested task. cwd is working context, not a filesystem sandbox, and this mode does not grant OS elevation. Report actual edits, commands and tests honestly; do not force-enable integrations or bypass a native rejection.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_unknown_access_never_enable_tools() {
        assert_eq!(Access::parse(None).unwrap(), Access::Text);
        assert_eq!(
            Access::parse(Some("text_suggestions")).unwrap(),
            Access::Text
        );
        for invalid in ["danger-full-access", "", "workspace-write", "other"] {
            assert!(Access::parse(Some(invalid)).is_err());
        }
        let text = Access::Text.config(&json!({"mcp_servers.private.enabled":false}));
        assert_eq!(text["features.shell_tool"], false);
        assert!(text.get("windows.sandbox").is_none());
        assert_eq!(text["mcp_servers.private.enabled"], false);
    }

    #[test]
    fn workspace_access_has_explicit_narrow_turn_policy_and_no_implicit_backend_fallback() {
        let policy = Access::Workspace.turn_policy("C:/synthetic workspace");
        assert_eq!(policy["type"], "workspaceWrite");
        assert_eq!(policy["writableRoots"], json!(["C:/synthetic workspace"]));
        assert_eq!(policy["networkAccess"], false);
        assert_eq!(policy["excludeTmpdirEnvVar"], true);
        assert_eq!(policy["excludeSlashTmp"], true);
        assert!(Access::Workspace
            .config(&json!({}))
            .get("windows.sandbox")
            .is_none());
        assert_eq!(Access::Text.turn_policy("C:/ignored")["type"], "readOnly");
    }

    #[test]
    fn compatibility_backend_is_explicit_and_windows_only() {
        let access = Access::parse(Some("workspace_tools_unelevated"));
        if cfg!(windows) {
            assert_eq!(
                access.unwrap().config(&json!({}))["windows.sandbox"],
                "unelevated"
            );
        } else {
            assert!(access.is_err());
        }
    }

    #[test]
    fn explicit_native_modes_are_persisted_and_inherit_configuration_without_force_enabling() {
        for (value, mode) in [
            ("read_only", Sandbox::ReadOnly),
            ("workspace_write", Sandbox::WorkspaceWrite),
            ("full_access", Sandbox::FullAccess),
        ] {
            let access = Access::parse(Some(value)).unwrap();
            assert_eq!(access, Access::Native(mode));
            assert_eq!(access.persisted_value(), Some(value));
            assert_eq!(access.sandbox(), mode.rpc_thread_sandbox());
            assert_eq!(
                access.turn_policy("C:/work"),
                mode.rpc_turn_policy("C:/work")
            );
            assert_eq!(
                access.config(&json!({"mcp_servers.private.enabled":false,
                "features.shell_tool":false})),
                json!({"features.default_mode_request_user_input":true})
            );
        }
        assert_eq!(Access::parse(None).unwrap().persisted_value(), None);
        assert!(!Access::Workspace.is_native());
    }
}
