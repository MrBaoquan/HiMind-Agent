//! Audited native permission mappings for an already selected OpenCode instance.
//! The 2.4.0/2.4.1 permission and ACP sources are byte-identical at the fixed
//! upstream commits recorded in R442. R582 audited the 2.4.2 session API.
use agent_client_protocol::schema::v1::Implementation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeProfile {
    Legacy240,
    Audited240241,
    Session242,
}

impl NativeProfile {
    pub(crate) const CURRENT: Self = Self::Audited240241;

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Legacy240 => "opencode_acp_2.4.0.v1",
            Self::Audited240241 => "opencode_acp_2.4.0_2.4.1.v1",
            Self::Session242 => "opencode_acp_2.4.2_session.v1",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        [Self::Legacy240, Self::Audited240241, Self::Session242]
            .into_iter()
            .find(|profile| profile.id() == id)
    }

    /// Observe the selected launcher without creating a session or prompting.
    /// The eventual launch independently checks the frozen profile.
    pub(crate) fn for_mission_instance(instance: &str) -> Result<Self, String> {
        let profile = super::managed::Installation::discover_instance(
            super::managed::Backend::OpenCode,
            Some(instance),
        )?
        .workflow_profile()?;
        let receipt = super::installation::probe_selected_profile(
            super::managed::OPENCODE_PROVIDER,
            &profile,
        )?;
        Self::for_installation(&receipt)
    }

    fn for_installation(receipt: &serde_json::Value) -> Result<Self, String> {
        if receipt
            .pointer("/checks/protocol/status")
            .and_then(serde_json::Value::as_str)
            != Some("passed")
            || receipt
                .pointer("/checks/cleanup/status")
                .and_then(serde_json::Value::as_str)
                != Some("finished")
            || receipt
                .pointer("/initialization/agent_name")
                .and_then(serde_json::Value::as_str)
                != Some("OpenCode")
            || receipt["detected_version_source"] != "acp_initialize"
        {
            return Err("ACP_OPENCODE_ADAPTER_UNSUPPORTED".into());
        }
        match receipt["detected_version"].as_str() {
            Some("2.4.0" | "2.4.1") => Ok(Self::CURRENT),
            Some("2.4.2") => Ok(Self::Session242),
            _ => Err("ACP_OPENCODE_ADAPTER_UNSUPPORTED".into()),
        }
    }

    pub(super) fn matches_agent(self, info: Option<&Implementation>) -> bool {
        info.is_some_and(|info| {
            info.name == "OpenCode"
                && match self {
                    Self::Legacy240 => info.version == "2.4.0",
                    Self::Audited240241 => matches!(info.version.as_str(), "2.4.0" | "2.4.1"),
                    Self::Session242 => info.version == "2.4.2",
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immutable_profiles_keep_the_legacy_version_and_list_only_audited_releases() {
        assert_eq!(NativeProfile::Legacy240.id(), "opencode_acp_2.4.0.v1");
        assert_eq!(NativeProfile::CURRENT.id(), "opencode_acp_2.4.0_2.4.1.v1");
        for profile in [NativeProfile::Legacy240, NativeProfile::CURRENT] {
            assert_eq!(NativeProfile::from_id(profile.id()), Some(profile));
            assert!(profile.matches_agent(Some(&Implementation::new("OpenCode", "2.4.0"))));
            assert_eq!(
                profile.matches_agent(Some(&Implementation::new("OpenCode", "2.4.1"))),
                profile == NativeProfile::CURRENT
            );
            for version in [
                "",
                "2.3.9",
                "2.4.2",
                "2.5.0",
                "v2.4.1",
                "2.4.1-beta.1",
                "2.4.1+local",
                "2.4.1 ",
            ] {
                assert!(!profile.matches_agent(Some(&Implementation::new("OpenCode", version))));
            }
            for name in ["other", "opencode", "OpenCode "] {
                assert!(!profile.matches_agent(Some(&Implementation::new(name, "2.4.0"))));
            }
            assert!(!profile.matches_agent(None));
        }
        for id in [
            "",
            "opencode_acp_2.4.1.v1",
            "opencode_acp_2.4.x.v1",
            "opencode_acp_2.4.0.v1 ",
        ] {
            assert_eq!(NativeProfile::from_id(id), None);
        }
        assert_eq!(
            NativeProfile::from_id("opencode_acp_2.4.2_session.v1"),
            Some(NativeProfile::Session242)
        );
    }

    #[test]
    fn only_exact_observed_versions_select_new_open_code_permissions() {
        use serde_json::json;
        let mut receipt = json!({
            "checks": {"protocol":{"status":"passed"},"cleanup":{"status":"finished"}},
            "initialization":{"agent_name":"OpenCode"},
            "detected_version_source":"acp_initialize",
            "configured_version":"2.4.0",
        });
        for (release, profile) in [
            ("2.4.0", Some(NativeProfile::CURRENT)),
            ("2.4.1", Some(NativeProfile::CURRENT)),
            ("2.4.2", Some(NativeProfile::Session242)),
            ("2.4.2-beta.1", None),
            ("2.4.3", None),
        ] {
            receipt["detected_version"] = json!(release);
            assert_eq!(NativeProfile::for_installation(&receipt).ok(), profile);
        }
        receipt["detected_version"] = json!("2.4.2");
        for path in [
            "/checks/protocol/status",
            "/checks/cleanup/status",
            "/initialization/agent_name",
            "/detected_version_source",
        ] {
            let mut changed = receipt.clone();
            *changed.pointer_mut(path).unwrap() = json!("unconfirmed");
            assert!(NativeProfile::for_installation(&changed).is_err(), "{path}");
        }
    }
}
