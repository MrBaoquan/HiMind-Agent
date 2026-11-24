//! Provider registration validates declared limits before the host accepts events.
use super::contracts::{
    require_identifier, ContentKind, ProviderDefinition, CHANNEL_PROTOCOL_VERSION,
};
use super::provider_settings::{ProviderSettings, ProviderSettingsView};
use std::collections::BTreeMap;

const MAX_PROVIDER_ID_BYTES: usize = 128;

#[derive(Debug, Default)]
pub(crate) struct ProviderRegistry {
    providers: BTreeMap<String, RegisteredProvider>,
}

#[derive(Debug)]
struct RegisteredProvider {
    definition: ProviderDefinition,
    settings: Option<ProviderSettings>,
}

impl ProviderRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Registration is atomic with respect to validation: a rejected descriptor
    /// cannot replace a previously registered implementation or leave a partial entry.
    pub(crate) fn register(&mut self, provider: ProviderDefinition) -> Result<(), String> {
        self.register_inner(provider, None)
    }

    pub(crate) fn register_with_settings(
        &mut self,
        provider: ProviderDefinition,
        settings: ProviderSettings,
    ) -> Result<(), String> {
        settings.validate()?;
        self.register_inner(provider, Some(settings))
    }

    fn register_inner(
        &mut self,
        provider: ProviderDefinition,
        settings: Option<ProviderSettings>,
    ) -> Result<(), String> {
        validate_provider(&provider)?;
        if self.providers.contains_key(&provider.provider_id) {
            return Err("CHANNEL_PROVIDER_ALREADY_REGISTERED".into());
        }
        self.providers.insert(
            provider.provider_id.clone(),
            RegisteredProvider {
                definition: provider,
                settings,
            },
        );
        Ok(())
    }

    pub(crate) fn get(&self, provider_id: &str) -> Option<&ProviderDefinition> {
        self.providers
            .get(provider_id)
            .map(|entry| &entry.definition)
    }

    /// Stable provider ordering makes discovery independent of registration order.
    pub(crate) fn list(&self) -> Vec<&ProviderDefinition> {
        self.providers
            .values()
            .map(|entry| &entry.definition)
            .collect()
    }

    pub(crate) fn settings_catalog(&self) -> Vec<ProviderSettingsView<'_>> {
        self.providers
            .iter()
            .filter_map(|(id, entry)| entry.settings.map(|settings| settings.public_view(id)))
            .collect()
    }
}

pub(crate) fn validate_provider(provider: &ProviderDefinition) -> Result<(), String> {
    validate_provider_id(&provider.provider_id)?;
    require_identifier("ADAPTER_VERSION", &provider.adapter_version)?;
    if provider.protocol_version != CHANNEL_PROTOCOL_VERSION {
        return Err("CHANNEL_PROVIDER_PROTOCOL_UNSUPPORTED".into());
    }
    let capabilities = &provider.capabilities;
    if capabilities.content_kinds.is_empty() {
        return Err("CHANNEL_PROVIDER_CONTENT_REQUIRED".into());
    }
    for (index, kind) in capabilities.content_kinds.iter().enumerate() {
        if capabilities.content_kinds[..index].contains(kind) {
            return Err("CHANNEL_PROVIDER_CONTENT_DUPLICATE".into());
        }
        match kind {
            ContentKind::Text if capabilities.max_text_chars == 0 => {
                return Err("CHANNEL_PROVIDER_TEXT_LIMIT_REQUIRED".into());
            }
            ContentKind::Image | ContentKind::File | ContentKind::Audio | ContentKind::Video
                if capabilities.max_attachment_bytes == 0 =>
            {
                return Err("CHANNEL_PROVIDER_ATTACHMENT_LIMIT_REQUIRED".into());
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_provider_id(value: &str) -> Result<(), String> {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    if value.is_empty()
        || value.len() > MAX_PROVIDER_ID_BYTES
        || !value
            .bytes()
            .all(|byte| alphanumeric(byte) || b"._-".contains(&byte))
        || !value.bytes().next().is_some_and(alphanumeric)
        || !value.bytes().last().is_some_and(alphanumeric)
        || value.contains("..")
    {
        return Err("CHANNEL_PROVIDER_INVALID_ID".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{ChannelCapabilities, ProactiveSend, ReceiptCapability};
    use crate::channels::provider_settings::{SettingsField, SettingsFieldType, SettingsSetup};
    use serde_json::json;

    #[test]
    fn settings_discovery_only_exposes_successfully_registered_descriptors() {
        const MANAGED: ProviderSettings = ProviderSettings {
            display_name: "个人微信",
            setup: SettingsSetup::Managed,
        };
        const FORM: ProviderSettings = ProviderSettings {
            display_name: "回环夹具",
            setup: SettingsSetup::Form {
                fields: &[SettingsField {
                    key: "display_name",
                    label: "显示名称",
                    required: true,
                    field: SettingsFieldType::Text { max_chars: 32 },
                }],
            },
        };
        let mut registry = ProviderRegistry::new();
        registry
            .register_with_settings(provider("weixin"), MANAGED)
            .unwrap();
        registry.register(provider("core.internal")).unwrap();
        assert!(registry
            .register_with_settings(provider("weixin"), FORM)
            .is_err());
        assert!(registry
            .register_with_settings(
                provider("not-registered"),
                ProviderSettings {
                    display_name: "",
                    ..FORM
                }
            )
            .is_err());
        assert!(registry.get("not-registered").is_none());
        assert_eq!(
            serde_json::to_value(registry.settings_catalog()).unwrap(),
            json!([
                {"provider_id":"weixin","schema_version":1,"display_name":"个人微信","setup":{"kind":"managed"}}
            ])
        );
        registry
            .register_with_settings(provider("fixture.loopback"), FORM)
            .unwrap();
        let catalog = serde_json::to_value(registry.settings_catalog()).unwrap();
        assert_eq!(catalog[0]["provider_id"], "fixture.loopback");
        assert_eq!(catalog[0]["setup"]["fields"][0]["key"], "display_name");
        assert_eq!(catalog[1]["provider_id"], "weixin");
    }

    fn provider(id: &str) -> ProviderDefinition {
        ProviderDefinition {
            provider_id: id.into(),
            adapter_version: "1.0.0".into(),
            protocol_version: CHANNEL_PROTOCOL_VERSION,
            capabilities: ChannelCapabilities {
                direct_messages: true,
                groups: false,
                topics: false,
                content_kinds: vec![ContentKind::Text],
                native_actions: false,
                editing: false,
                streaming: false,
                proactive_send: ProactiveSend::RequiresContext,
                receipts: ReceiptCapability::Accepted,
                max_text_chars: 2000,
                max_attachment_bytes: 0,
            },
        }
    }

    #[test]
    fn registration_and_lookup_preserve_the_declared_contract() {
        let descriptor = provider("org.example.chat");
        let mut registry = ProviderRegistry::new();
        registry.register(descriptor.clone()).unwrap();
        assert_eq!(registry.get("org.example.chat"), Some(&descriptor));
        assert!(registry.get("org.example.unknown").is_none());
    }

    #[test]
    fn duplicate_registration_does_not_replace_the_first_provider() {
        let original = provider("org.example.chat");
        let mut replacement = original.clone();
        replacement.adapter_version = "2.0.0".into();
        let mut registry = ProviderRegistry::new();
        registry.register(original.clone()).unwrap();
        assert_eq!(
            registry.register(replacement),
            Err("CHANNEL_PROVIDER_ALREADY_REGISTERED".into())
        );
        assert_eq!(registry.get("org.example.chat"), Some(&original));
        assert_eq!(registry.list().len(), 1);
    }

    #[test]
    fn stable_provider_ids_reject_unbounded_or_ambiguous_names() {
        for id in [
            "", ".", "-a", "_a", ".a", "a-", "a_", "a.", "a..b", "A.b", "a b", "a/b", "a:b",
            "a\\b", "a\nb", "微信", " a", "a ",
        ] {
            assert_eq!(
                validate_provider_id(id),
                Err("CHANNEL_PROVIDER_INVALID_ID".into()),
                "unexpected valid provider ID: {id:?}"
            );
        }
        assert!(validate_provider_id(&"a".repeat(MAX_PROVIDER_ID_BYTES)).is_ok());
        assert!(validate_provider_id(&"a".repeat(MAX_PROVIDER_ID_BYTES + 1)).is_err());
        for id in ["a", "1", "org.example.provider-v2", "x_y.z9"] {
            assert!(validate_provider_id(id).is_ok(), "{id}");
        }
    }

    #[test]
    fn incompatible_protocols_leave_no_registry_entry() {
        for version in [0, CHANNEL_PROTOCOL_VERSION + 1, u16::MAX] {
            let mut descriptor = provider("org.example.chat");
            descriptor.protocol_version = version;
            let mut registry = ProviderRegistry::new();
            assert_eq!(
                registry.register(descriptor),
                Err("CHANNEL_PROVIDER_PROTOCOL_UNSUPPORTED".into())
            );
            assert!(registry.list().is_empty());
        }
    }

    #[test]
    fn empty_or_duplicate_content_capabilities_are_rejected() {
        let mut descriptor = provider("org.example.chat");
        descriptor.capabilities.content_kinds.clear();
        assert_eq!(
            validate_provider(&descriptor),
            Err("CHANNEL_PROVIDER_CONTENT_REQUIRED".into())
        );
        descriptor.capabilities.max_attachment_bytes = 1;
        for kind in [
            ContentKind::Text,
            ContentKind::Image,
            ContentKind::File,
            ContentKind::Audio,
            ContentKind::Video,
        ] {
            descriptor.capabilities.content_kinds = vec![kind, kind];
            assert_eq!(
                validate_provider(&descriptor),
                Err("CHANNEL_PROVIDER_CONTENT_DUPLICATE".into())
            );
        }
    }

    #[test]
    fn text_and_media_require_their_respective_nonzero_limits() {
        let mut descriptor = provider("org.example.chat");
        descriptor.capabilities.max_text_chars = 0;
        assert_eq!(
            validate_provider(&descriptor),
            Err("CHANNEL_PROVIDER_TEXT_LIMIT_REQUIRED".into())
        );
        for kind in [
            ContentKind::Image,
            ContentKind::File,
            ContentKind::Audio,
            ContentKind::Video,
        ] {
            descriptor.capabilities.content_kinds = vec![kind];
            assert_eq!(
                validate_provider(&descriptor),
                Err("CHANNEL_PROVIDER_ATTACHMENT_LIMIT_REQUIRED".into())
            );
        }
        descriptor.capabilities.max_attachment_bytes = 1;
        assert!(validate_provider(&descriptor).is_ok());
    }

    #[test]
    fn adapter_version_must_be_a_bounded_nonempty_identifier() {
        let mut descriptor = provider("org.example.chat");
        for version in ["", " 1.0.0", "1.0.0 ", "1\n0"] {
            descriptor.adapter_version = version.into();
            assert!(validate_provider(&descriptor).is_err());
        }
        descriptor.adapter_version = "a".repeat(513);
        assert!(validate_provider(&descriptor).is_err());
    }

    #[test]
    fn a_second_provider_uses_the_same_registry_without_platform_branches() {
        let mut registry = ProviderRegistry::new();
        let first = provider("org.example.zeta");
        let mut second = provider("org.example.alpha");
        second.capabilities.content_kinds.push(ContentKind::Image);
        second.capabilities.max_attachment_bytes = 1024;
        second.capabilities.proactive_send = ProactiveSend::Unsupported;
        registry.register(first.clone()).unwrap();
        registry.register(second.clone()).unwrap();
        assert_eq!(registry.list(), vec![&second, &first]);
        assert_eq!(registry.get(&first.provider_id), Some(&first));
        assert_eq!(registry.get(&second.provider_id), Some(&second));
    }
}
