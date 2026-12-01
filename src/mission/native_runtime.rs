//! Shared native permission contract, not an execution or recovery authority.
//! Provider support here does not admit a scheduled attempt: the existing
//! Mission claim, Runner reservation, lease and grant checks still apply.
use crate::runtime::deepseek_harness::WorkflowAccess;
use std::error::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provider {
    Codex,
    Claude,
    OpenCode,
    Harness,
}

impl Provider {
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "personal.codex" => Some(Self::Codex),
            "acp.claude" => Some(Self::Claude),
            "acp.opencode" => Some(Self::OpenCode),
            "acp.deepseek-harness" => Some(Self::Harness),
            _ => None,
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Codex => "personal.codex",
            Self::Claude => "acp.claude",
            Self::OpenCode => "acp.opencode",
            Self::Harness => "acp.deepseek-harness",
        }
    }

    /// Adapter support is only an entry check. The confirmed plan, prepared
    /// workspace, live lease and original Runner attempt remain authoritative.
    pub(crate) fn scheduled_admitted(self) -> bool {
        matches!(
            self,
            Self::Codex | Self::Claude | Self::OpenCode | Self::Harness
        )
    }

    /// Immutable policy identifiers pin the adapter semantics, not a local
    /// executable path or an authorization to launch it. ACP additionally
    /// verifies the exact agent name/version during its existing handshake.
    pub(crate) fn policy_profile(self) -> &'static str {
        match self {
            Self::Codex => "codex_cli.v1",
            Self::Claude => "claude_acp_0.78.0.v1",
            Self::OpenCode => crate::runtime::acp::opencode_policy::NativeProfile::CURRENT.id(),
            Self::Harness => "deepseek_harness_acp_launch.v1",
        }
    }

    pub(crate) fn from_policy_profile(profile: &str) -> Option<Self> {
        if crate::runtime::acp::opencode_policy::NativeProfile::from_id(profile).is_some() {
            return Some(Self::OpenCode);
        }
        [Self::Codex, Self::Claude, Self::Harness]
            .into_iter()
            .find(|provider| provider.policy_profile() == profile)
    }

    pub(crate) fn policy_approval(self, permission_mode: &str) -> &'static str {
        match self {
            Self::Codex => "never",
            _ if permission_mode == "read_only" => "deny",
            // run_session explicitly uses AllowOnce for Full Access and Deny
            // for read-only verification, rather than inheriting the profile.
            Self::Claude | Self::OpenCode => "allow_once",
            // Official Harness presets are launch-local, distinct from ACP
            // request approval (unexpected client requests remain denied).
            Self::Harness if permission_mode == "full_access" => "never",
            Self::Harness => "ask",
        }
    }

    pub(crate) fn permissions(
        self,
        execution_mode: &str,
        mission_permission: &str,
        runtime_permission: &str,
        review: bool,
        read_only: bool,
    ) -> Result<Option<WorkflowAccess>, Box<dyn Error>> {
        if self == Self::Codex {
            return codex_permissions(
                execution_mode,
                mission_permission,
                runtime_permission,
                review,
                read_only,
            );
        }
        match execution_mode {
            "" => return Ok(None), // Historical callers never gain native tools.
            "native_tools" => {}
            _ => return Err("native Mission execution mode is unsupported".into()),
        }
        if mission_permission == "read_only" {
            let access = explicit_read_only_permissions(runtime_permission, read_only)?;
            crate::runtime::acp::validate_native_workflow_access(self.id(), "read_only")?;
            return Ok(Some(access));
        }
        // Validate the plan's actual mode before any read-only projection. A
        // read-only task must not make an unsupported workspace sandbox appear
        // supported. Reuse the installed adapter's policy, not a second map.
        crate::runtime::acp::validate_native_workflow_access(self.id(), mission_permission)?;
        if review {
            // Mission VERIFY has no writable declaration. Do not reinterpret
            // a conflicting Full Access declaration as an approved reviewer.
            if !matches!(runtime_permission, "" | "read_only") {
                return Err("native ACP verification requires read-only access".into());
            }
        } else if runtime_permission != mission_permission {
            return Err("native ACP runtime permission differs from its plan".into());
        }
        let effective = if review || read_only {
            "read_only"
        } else {
            mission_permission
        };
        crate::runtime::acp::validate_native_workflow_access(self.id(), effective)?;
        Ok(Some(match effective {
            "read_only" => WorkflowAccess::Read,
            "full_access" => WorkflowAccess::Full,
            "workspace_write" if self == Self::Harness => WorkflowAccess::Write,
            _ => return Err("native ACP permission mode is unsupported".into()),
        }))
    }
}

fn explicit_read_only_permissions(
    runtime_permission: &str,
    read_only: bool,
) -> Result<WorkflowAccess, Box<dyn Error>> {
    if !read_only || !runtime_permission.is_empty() {
        return Err("native read-only runtime permission differs from its plan".into());
    }
    Ok(WorkflowAccess::Read)
}

/// Preserve the historical Codex contract byte-for-byte in meaning, including
/// empty legacy declarations and the separate read-only verification turn.
fn codex_permissions(
    execution_mode: &str,
    mission_permission: &str,
    runtime_permission: &str,
    review: bool,
    read_only: bool,
) -> Result<Option<WorkflowAccess>, Box<dyn Error>> {
    match execution_mode {
        "" => return Ok(None),
        "native_tools" => {}
        _ => return Err("scheduled Codex execution mode is unsupported".into()),
    }
    if mission_permission == "read_only" {
        return explicit_read_only_permissions(runtime_permission, read_only).map(Some);
    }
    let full_access = match mission_permission {
        "" | "workspace_write" => false,
        "full_access" => true,
        _ => return Err("scheduled native Codex permission mode is unsupported".into()),
    };
    if review {
        if !matches!(runtime_permission, "" | "workspace_write") {
            return Err("scheduled native Codex verification requires read-only access".into());
        }
        return Ok(Some(WorkflowAccess::Read));
    }
    if (full_access && runtime_permission != "full_access")
        || (!full_access && !matches!(runtime_permission, "" | "workspace_write"))
    {
        return Err("scheduled native Codex runtime permission differs from its plan".into());
    }
    Ok(Some(if read_only {
        WorkflowAccess::Read
    } else if full_access {
        WorkflowAccess::Full
    } else {
        WorkflowAccess::Write
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_supported_provider_identity_still_requires_entry_authority() {
        for p in [
            Provider::Codex,
            Provider::Claude,
            Provider::OpenCode,
            Provider::Harness,
        ] {
            assert_eq!(Provider::from_id(p.id()), Some(p));
            assert!(p.scheduled_admitted());
        }
        for id in [
            "",
            "auto",
            "personal.claude",
            "acp.other",
            "acp.claude ",
            "himind.builtin",
            "acp.deepseek-harness ",
        ] {
            assert_eq!(Provider::from_id(id), None, "{id}");
        }
    }

    #[test]
    fn opencode_policy_generation_changes_without_reinterpreting_legacy_records() {
        use crate::runtime::acp::opencode_policy::NativeProfile;
        assert_eq!(
            Provider::OpenCode.policy_profile(),
            NativeProfile::CURRENT.id()
        );
        for profile in [NativeProfile::Legacy240, NativeProfile::CURRENT] {
            assert_eq!(
                Provider::from_policy_profile(profile.id()),
                Some(Provider::OpenCode)
            );
        }
        for id in ["opencode_acp_2.4.2.v1", "opencode_acp_2.4.0.v1 ", "unknown"] {
            assert_eq!(Provider::from_policy_profile(id), None);
        }
    }

    #[test]
    fn acp_permissions_reuse_adapter_policy_and_never_claim_workspace_sandbox() {
        for p in [Provider::Claude, Provider::OpenCode] {
            assert_eq!(
                p.permissions("native_tools", "full_access", "full_access", false, false)
                    .unwrap(),
                Some(WorkflowAccess::Full)
            );
            assert_eq!(
                p.permissions("native_tools", "full_access", "full_access", false, true)
                    .unwrap(),
                Some(WorkflowAccess::Read)
            );
            assert_eq!(
                p.permissions("native_tools", "full_access", "", true, false)
                    .unwrap(),
                Some(WorkflowAccess::Read)
            );
            for review in [false, true] {
                let error = p
                    .permissions(
                        "native_tools",
                        "workspace_write",
                        "workspace_write",
                        review,
                        true,
                    )
                    .unwrap_err()
                    .to_string();
                let adapter =
                    crate::runtime::acp::validate_native_workflow_access(p.id(), "workspace_write")
                        .unwrap_err();
                assert_eq!(error, adapter);
                assert!(error.contains("WORKSPACE_SANDBOX_UNAVAILABLE"));
            }
        }
    }

    #[test]
    fn acp_contract_rejects_upgrade_conflicting_reviewer_and_unknown_modes() {
        for p in [Provider::Claude, Provider::OpenCode] {
            for mode in ["", "full_access", "unknown"] {
                assert_eq!(p.permissions("", mode, mode, false, false).unwrap(), None);
            }
            for mode in ["native_tools ", "other"] {
                assert!(p
                    .permissions(mode, "full_access", "full_access", false, false)
                    .is_err());
            }
            for mode in ["", "workspace_write", "full_access ", "unknown"] {
                assert!(p
                    .permissions("native_tools", mode, "full_access", false, false)
                    .is_err());
                assert!(p
                    .permissions("native_tools", "full_access", mode, false, false)
                    .is_err());
            }
            assert!(p
                .permissions("native_tools", "full_access", "full_access", true, true)
                .is_err());
        }
    }
    #[test]
    fn harness_native_policy_uses_official_modes_and_keeps_verification_readonly() {
        let provider = Provider::Harness;
        assert_eq!(
            Provider::from_policy_profile("deepseek_harness_acp_launch.v1"),
            Some(provider)
        );
        assert_eq!(
            Provider::from_policy_profile("deepseek_harness_acp_launch.v1 "),
            None
        );
        assert_eq!(provider.policy_approval("full_access"), "never");
        assert_eq!(provider.policy_approval("workspace_write"), "ask");
        assert_eq!(provider.policy_approval("read_only"), "deny");
        assert_eq!(
            provider
                .permissions("", "read_only", "read_only", false, false)
                .unwrap(),
            None
        );
        for review in [false, true] {
            assert_eq!(
                provider
                    .permissions("native_tools", "read_only", "", review, true)
                    .unwrap(),
                Some(WorkflowAccess::Read)
            );
            assert!(provider
                .permissions("native_tools", "read_only", "", review, false)
                .is_err());
            for declaration in ["read_only", "workspace_write", "full_access", "unknown"] {
                assert!(provider
                    .permissions("native_tools", "read_only", declaration, review, true)
                    .is_err());
            }
        }
        for (mode, expected) in [
            ("full_access", WorkflowAccess::Full),
            ("workspace_write", WorkflowAccess::Write),
        ] {
            assert_eq!(
                provider.permissions("", mode, mode, false, false).unwrap(),
                None
            );
            assert_eq!(
                provider
                    .permissions("native_tools", mode, mode, false, false)
                    .unwrap(),
                Some(expected)
            );
            assert_eq!(
                provider
                    .permissions("native_tools", mode, mode, false, true)
                    .unwrap(),
                Some(WorkflowAccess::Read)
            );
            assert_eq!(
                provider
                    .permissions("native_tools", mode, "read_only", true, false)
                    .unwrap(),
                Some(WorkflowAccess::Read)
            );
            assert!(provider
                .permissions("native_tools", mode, "full_access", true, false)
                .is_err());
            assert!(provider
                .permissions("native_tools", mode, "unknown", false, false)
                .is_err());
        }
        for mode in ["", "full_access ", "unknown"] {
            assert!(provider
                .permissions("native_tools", mode, mode, false, false)
                .is_err());
        }
        assert!(provider
            .permissions(
                "native_tools",
                "workspace_write",
                "full_access",
                false,
                false
            )
            .is_err());
    }
}
