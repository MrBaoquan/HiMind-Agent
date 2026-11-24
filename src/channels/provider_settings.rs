//! Public configuration shape declared by a bundled channel adapter.

use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) const PROVIDER_SETTINGS_VERSION: u16 = 1;
const MAX_FIELDS: usize = 16;
const MAX_CHOICES: usize = 16;
const MAX_TEXT_CHARS: u16 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProviderSettings {
    pub(crate) display_name: &'static str,
    pub(crate) setup: SettingsSetup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SettingsSetup {
    Managed,
    Form { fields: &'static [SettingsField] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct SettingsField {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) required: bool,
    pub(crate) field: SettingsFieldType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SettingsFieldType {
    Text { max_chars: u16 },
    Boolean,
    Choice { options: &'static [SettingsChoice] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct SettingsChoice {
    pub(crate) value: &'static str,
    pub(crate) label: &'static str,
}

/// Only descriptor metadata enters this DTO. Stored values are not an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct ProviderSettingsView<'a> {
    provider_id: &'a str,
    schema_version: u16,
    display_name: &'static str,
    setup: SettingsSetup,
}

impl ProviderSettings {
    pub(crate) fn validate(self) -> Result<(), &'static str> {
        if !valid_text(self.display_name, 64) {
            return Err("CHANNEL_SETTINGS_PROVIDER_LABEL_INVALID");
        }
        let SettingsSetup::Form { fields } = self.setup else {
            return Ok(());
        };
        if !(1..=MAX_FIELDS).contains(&fields.len()) {
            return Err("CHANNEL_SETTINGS_FIELDS_INVALID");
        }
        let mut names = BTreeSet::new();
        for field in fields {
            if !valid_key(field.key) || !valid_text(field.label, 64) || !names.insert(field.key) {
                return Err("CHANNEL_SETTINGS_FIELD_INVALID");
            }
            match field.field {
                SettingsFieldType::Text { max_chars }
                    if max_chars == 0 || max_chars > MAX_TEXT_CHARS =>
                {
                    return Err("CHANNEL_SETTINGS_TEXT_LIMIT_INVALID");
                }
                SettingsFieldType::Choice { options } => {
                    let mut values = BTreeSet::new();
                    if !(1..=MAX_CHOICES).contains(&options.len())
                        || options.iter().any(|option| {
                            !valid_key(option.value)
                                || !valid_text(option.label, 64)
                                || !values.insert(option.value)
                        })
                    {
                        return Err("CHANNEL_SETTINGS_OPTIONS_INVALID");
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Use before a host operation persists non-secret form values.
    pub(crate) fn validate_values(self, values: &Value) -> Result<(), &'static str> {
        self.validate()?;
        let SettingsSetup::Form { fields } = self.setup else {
            return Err("CHANNEL_SETTINGS_MANAGED_REQUIRED");
        };
        let values = values
            .as_object()
            .ok_or("CHANNEL_SETTINGS_VALUES_INVALID")?;
        if values.len() > fields.len()
            || values
                .keys()
                .any(|key| !fields.iter().any(|field| field.key == key))
        {
            return Err("CHANNEL_SETTINGS_UNKNOWN_VALUE");
        }
        for field in fields {
            let Some(value) = values.get(field.key) else {
                if field.required {
                    return Err("CHANNEL_SETTINGS_REQUIRED_VALUE");
                }
                continue;
            };
            let valid = match field.field {
                SettingsFieldType::Text { max_chars } => value
                    .as_str()
                    .is_some_and(|text| valid_text(text, max_chars)),
                SettingsFieldType::Boolean => value.is_boolean(),
                SettingsFieldType::Choice { options } => value
                    .as_str()
                    .is_some_and(|text| options.iter().any(|option| option.value == text)),
            };
            if !valid {
                return Err("CHANNEL_SETTINGS_VALUE_INVALID");
            }
        }
        Ok(())
    }

    /// The registry supplies its already validated provider ID.
    pub(crate) fn public_view(self, provider_id: &str) -> ProviderSettingsView<'_> {
        ProviderSettingsView {
            provider_id,
            schema_version: PROVIDER_SETTINGS_VERSION,
            display_name: self.display_name,
            setup: self.setup,
        }
    }
}

fn valid_key(text: &str) -> bool {
    text.len() <= 32
        && text.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_text(text: &str, max_chars: u16) -> bool {
    text.len() <= usize::from(max_chars) * 4
        && !text.trim().is_empty()
        && text.encode_utf16().count() <= usize::from(max_chars)
        && !text.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const OPTIONS: &[SettingsChoice] = &[
        SettingsChoice {
            value: "quiet",
            label: "安静",
        },
        SettingsChoice {
            value: "normal",
            label: "正常",
        },
    ];
    const NAME: SettingsField = SettingsField {
        key: "connection_name",
        label: "连接名称",
        required: true,
        field: SettingsFieldType::Text { max_chars: 8 },
    };
    const SETTINGS: ProviderSettings = ProviderSettings {
        display_name: "回环夹具",
        setup: SettingsSetup::Form {
            fields: &[
                NAME,
                SettingsField {
                    key: "delivery_style",
                    label: "投递样式",
                    required: true,
                    field: SettingsFieldType::Choice { options: OPTIONS },
                },
                SettingsField {
                    key: "use_preview",
                    label: "预览",
                    required: false,
                    field: SettingsFieldType::Boolean,
                },
            ],
        },
    };

    #[test]
    fn projects_two_setup_shapes_with_no_stored_values() {
        const MANAGED: ProviderSettings = ProviderSettings {
            display_name: "个人微信",
            setup: SettingsSetup::Managed,
        };
        assert_eq!(
            serde_json::to_value(MANAGED.public_view("weixin")).unwrap(),
            json!({
                "provider_id": "weixin", "schema_version": 1, "display_name": "个人微信", "setup": {"kind": "managed"},
            })
        );
        let supplied = json!({"connection_name": "测1234567", "delivery_style": "quiet", "use_preview": false});
        assert!(SETTINGS.validate_values(&supplied).is_ok());
        assert_eq!(
            serde_json::to_value(SETTINGS.public_view("fixture.loopback")).unwrap(),
            json!({
                "provider_id": "fixture.loopback", "schema_version": 1, "display_name": "回环夹具",
                "setup": {"kind": "form", "fields": [
                    {"key": "connection_name", "label": "连接名称", "required": true, "field": {"kind": "text", "max_chars": 8}},
                    {"key": "delivery_style", "label": "投递样式", "required": true, "field": {"kind": "choice", "options": [
                        {"value": "quiet", "label": "安静"}, {"value": "normal", "label": "正常"}
                    ]}},
                    {"key": "use_preview", "label": "预览", "required": false, "field": {"kind": "boolean"}}
                ]},
            })
        );
        assert_eq!(
            MANAGED.validate_values(&json!({})),
            Err("CHANNEL_SETTINGS_MANAGED_REQUIRED")
        );
    }

    #[test]
    fn rejects_invalid_fields_and_enum_definitions() {
        const DUPLICATE: &[SettingsField] = &[NAME, NAME];
        const ZERO: &[SettingsField] = &[SettingsField {
            field: SettingsFieldType::Text { max_chars: 0 },
            ..NAME
        }];
        const REPEATED_OPTIONS: &[SettingsChoice] = &[OPTIONS[0], OPTIONS[0]];
        const REPEATED: &[SettingsField] = &[SettingsField {
            field: SettingsFieldType::Choice {
                options: REPEATED_OPTIONS,
            },
            ..NAME
        }];
        for (fields, error) in [
            (DUPLICATE, "CHANNEL_SETTINGS_FIELD_INVALID"),
            (ZERO, "CHANNEL_SETTINGS_TEXT_LIMIT_INVALID"),
            (REPEATED, "CHANNEL_SETTINGS_OPTIONS_INVALID"),
        ] {
            let invalid = ProviderSettings {
                setup: SettingsSetup::Form { fields },
                ..SETTINGS
            };
            assert_eq!(invalid.validate(), Err(error));
        }
    }

    #[test]
    fn form_accepts_only_declared_types_limits_and_required_values() {
        assert!(SETTINGS
            .validate_values(&json!({"connection_name": "Owner", "delivery_style": "quiet"}))
            .is_ok());
        for (values, error) in [
            (
                json!({"delivery_style": "quiet"}),
                "CHANNEL_SETTINGS_REQUIRED_VALUE",
            ),
            (
                json!({"connection_name": "Owner", "delivery_style": "quiet", "account_token": "fixture"}),
                "CHANNEL_SETTINGS_UNKNOWN_VALUE",
            ),
            (
                json!({"connection_name": "123456789", "delivery_style": "quiet"}),
                "CHANNEL_SETTINGS_VALUE_INVALID",
            ),
            (
                json!({"connection_name": "Owner", "delivery_style": "undeclared"}),
                "CHANNEL_SETTINGS_VALUE_INVALID",
            ),
            (
                json!({"connection_name": "Owner", "delivery_style": "quiet", "use_preview": "false"}),
                "CHANNEL_SETTINGS_VALUE_INVALID",
            ),
            (
                json!({"connection_name": "   ", "delivery_style": "quiet"}),
                "CHANNEL_SETTINGS_VALUE_INVALID",
            ),
        ] {
            assert_eq!(SETTINGS.validate_values(&values), Err(error));
        }
    }
}
