//! Explicit, immutable managed-session tool access. Old bindings stay text-only.
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Access {
    #[default]
    Text,
    Workspace,
    Unelevated,
}

impl Access {
    pub(super) fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("text_suggestions") => Ok(Self::Text),
            Some("workspace_tools") => Ok(Self::Workspace),
            Some("workspace_tools_unelevated") if cfg!(windows) => Ok(Self::Unelevated),
            _ => Err("CODEX_EXECUTION_ACCESS_INVALID".into()),
        }
    }

    pub(super) fn sandbox(self) -> &'static str {
        match self {
            Self::Text => "read-only",
            _ => "workspace-write",
        }
    }

    pub(super) fn turn_policy(self, workspace: &str) -> Value {
        match self {
            Self::Text => json!({"type":"readOnly","networkAccess":false}),
            _ => json!({"type":"workspaceWrite","writableRoots":[workspace],
                "networkAccess":false,"excludeTmpdirEnvVar":true,"excludeSlashTmp":true}),
        }
    }

    pub(super) fn config(self, base: &Value) -> Value {
        let mut config = base.clone();
        config["features.shell_tool"] = json!(self != Self::Text);
        config["features.multi_agent"] = json!(false);
        config["features.hooks"] = json!(false);
        config["features.image_generation"] = json!(false);
        if self == Self::Unelevated {
            config["windows.sandbox"] = json!("unelevated");
        }
        config
    }

    pub(super) fn instructions(self) -> &'static str {
        match self {
            Self::Text => "This managed conversation provides text suggestions. Do not call tools, run commands, modify files, or contact external services. Return only user-visible text or the structured proposal the user requests.",
            _ => "This managed conversation has explicit workspace tool access. Use native file and shell tools only for the user's requested work inside this conversation's cwd. Do not modify files outside cwd, request elevated/full access, install software, change global configuration, read credentials, contact external services, or delegate to subagents. Network, MCP, plugins, hooks and generic approval/question handling are not provided by this integration. If a required operation is blocked, report the failure and stop; do not bypass the sandbox or retry through a different permission path. Distinguish actual native file changes and command exit codes from proposed changes and unexecuted checks.",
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
        for invalid in [
            "full_access",
            "danger-full-access",
            "",
            "workspace-write",
            "other",
        ] {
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
}
