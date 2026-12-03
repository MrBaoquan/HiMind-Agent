//! Immutable native tool policy. Absence means the legacy selected-file bridge.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Access {
    #[default]
    Legacy,
    ReadOnly,
    Approval,
    Full,
}

impl Access {
    pub(super) fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None => Ok(Self::Legacy),
            Some("read_only") => Ok(Self::ReadOnly),
            Some("approval_required") => Ok(Self::Approval),
            Some("full_access") => Ok(Self::Full),
            // acceptEdits is an approval policy, not a filesystem sandbox.
            Some("workspace_write") => Err("CLAUDE_EXECUTION_ACCESS_UNAVAILABLE".into()),
            _ => Err("CLAUDE_EXECUTION_ACCESS_INVALID".into()),
        }
    }

    pub(super) fn persisted(self) -> Option<&'static str> {
        match self {
            Self::Legacy => None,
            Self::ReadOnly => Some("read_only"),
            Self::Approval => Some("approval_required"),
            Self::Full => Some("full_access"),
        }
    }

    pub(super) fn permission_mode(self) -> &'static str {
        match self {
            Self::Full => "bypassPermissions",
            Self::Approval => "default",
            _ => "dontAsk",
        }
    }

    pub(super) fn tools(self) -> &'static str {
        match self {
            Self::Legacy => "",
            Self::ReadOnly => "Read,Glob,Grep",
            Self::Full | Self::Approval => "default",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absence_never_upgrades_and_only_explicit_native_modes_are_accepted() {
        assert_eq!(Access::parse(None).unwrap(), Access::Legacy);
        assert_eq!(Access::Legacy.persisted(), None);
        assert_eq!(Access::Legacy.tools(), "");
        assert_eq!(
            Access::parse(Some("workspace_write")).unwrap_err(),
            "CLAUDE_EXECUTION_ACCESS_UNAVAILABLE"
        );
        for invalid in [
            "",
            "bypassPermissions",
            "selected_workspace_files",
            "full_access ",
            "workspace_tools",
        ] {
            assert!(Access::parse(Some(invalid)).is_err());
        }
        assert_eq!(Access::ReadOnly.tools(), "Read,Glob,Grep");
        assert_eq!(Access::ReadOnly.permission_mode(), "dontAsk");
        assert_eq!(Access::Full.tools(), "default");
        assert_eq!(Access::Full.permission_mode(), "bypassPermissions");
    }
}
