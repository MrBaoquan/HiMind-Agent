//! Audited native permission mappings, not executable discovery or launch grants.
//! The 2.4.0/2.4.1 permission and ACP sources are byte-identical at the fixed
//! upstream commits recorded in R442. Other releases require a separate audit.
use agent_client_protocol::schema::v1::Implementation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeProfile {
    Legacy240,
    Audited240241,
}

impl NativeProfile {
    pub(crate) const CURRENT: Self = Self::Audited240241;

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Legacy240 => "opencode_acp_2.4.0.v1",
            Self::Audited240241 => "opencode_acp_2.4.0_2.4.1.v1",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        [Self::Legacy240, Self::Audited240241]
            .into_iter()
            .find(|profile| profile.id() == id)
    }

    pub(super) fn matches_agent(self, info: Option<&Implementation>) -> bool {
        info.is_some_and(|info| {
            info.name == "OpenCode"
                && match self {
                    Self::Legacy240 => info.version == "2.4.0",
                    Self::Audited240241 => matches!(info.version.as_str(), "2.4.0" | "2.4.1"),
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
    }
}
