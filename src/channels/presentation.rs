//! Render host-approved replies using the registered channel's capabilities.

use super::contracts::{require_identifier, ContentKind, ProviderDefinition};

#[derive(Clone, Copy)]
pub(crate) enum TextUnits {
    Scalars,
    Utf16,
}

#[derive(Clone, Copy)]
pub(crate) struct ReplyTextLimit {
    pub max_units: usize,
    pub units: TextUnits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplyAction<'a> {
    pub id: &'a str,
    pub label: &'a str,
}

pub(crate) enum ReplyBody<'a> {
    Text(&'a str),
    WithAction {
        text: &'a str,
        action: ReplyAction<'a>,
        text_fallback: &'a str,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReplyPart<'a> {
    pub text: &'a str,
    pub action: Option<ReplyAction<'a>>,
}

pub(crate) fn render_reply<'a>(
    provider: &ProviderDefinition,
    limit: ReplyTextLimit,
    body: ReplyBody<'a>,
) -> Result<Vec<ReplyPart<'a>>, &'static str> {
    if !provider
        .capabilities
        .content_kinds
        .contains(&ContentKind::Text)
    {
        return Err("CHANNEL_REPLY_TEXT_UNSUPPORTED");
    }
    let (text, action) = match body {
        ReplyBody::Text(text) => (text, None),
        ReplyBody::WithAction { text, action, .. } if provider.capabilities.native_actions => {
            require_identifier("REPLY_ACTION_ID", action.id)
                .and_then(|()| require_identifier("REPLY_ACTION_LABEL", action.label))
                .map_err(|_| "CHANNEL_REPLY_ACTION_INVALID")?;
            (text, Some(action))
        }
        ReplyBody::WithAction { text_fallback, .. } => (text_fallback, None),
    };

    let mut parts = split_text(text, limit)?;
    if let Some(last) = parts.last_mut() {
        last.action = action;
    }
    Ok(parts)
}

fn split_text(text: &str, limit: ReplyTextLimit) -> Result<Vec<ReplyPart<'_>>, &'static str> {
    if limit.max_units == 0 || text.trim().is_empty() || text.contains('\0') {
        return Err("CHANNEL_REPLY_TEXT_INVALID");
    }

    let mut parts = Vec::new();
    let mut start = 0;
    let mut units = 0;
    for (offset, character) in text.char_indices() {
        let width = match limit.units {
            TextUnits::Scalars => 1,
            TextUnits::Utf16 => character.len_utf16(),
        };
        if width > limit.max_units {
            return Err("CHANNEL_REPLY_TEXT_LIMIT");
        }
        if width > limit.max_units - units {
            push_text(&mut parts, &text[start..offset]);
            start = offset;
            units = 0;
        }
        units += width;
    }
    push_text(&mut parts, &text[start..]);
    Ok(parts)
}

fn push_text<'a>(parts: &mut Vec<ReplyPart<'a>>, text: &'a str) {
    // A part carrying only whitespace is not accepted by some transports.
    if !text.trim().is_empty() {
        parts.push(ReplyPart { text, action: None });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::contracts::{
        ChannelCapabilities, ProactiveSend, ReceiptCapability, CHANNEL_PROTOCOL_VERSION,
    };
    use crate::channels::registry::ProviderRegistry;

    fn listed_channels() -> ProviderRegistry {
        let mut registry = ProviderRegistry::new();
        for (id, native_actions) in [("fixture.rich", true), ("fixture.text", false)] {
            registry
                .register(ProviderDefinition {
                    provider_id: id.into(),
                    adapter_version: "1.0.0".into(),
                    protocol_version: CHANNEL_PROTOCOL_VERSION,
                    capabilities: ChannelCapabilities {
                        direct_messages: true,
                        groups: false,
                        topics: false,
                        content_kinds: vec![ContentKind::Text],
                        native_actions,
                        editing: false,
                        streaming: false,
                        proactive_send: ProactiveSend::Unsupported,
                        receipts: ReceiptCapability::Accepted,
                        max_text_chars: 90,
                        max_attachment_bytes: 0,
                    },
                })
                .unwrap();
        }
        registry
    }

    #[test]
    fn registered_capability_selects_native_action_or_bounded_text_fallback() {
        let registry = listed_channels();
        let limit = ReplyTextLimit {
            max_units: 6,
            units: TextUnits::Scalars,
        };
        let action = ReplyAction {
            id: "check-status",
            label: "查看状态",
        };
        let body = || ReplyBody::WithAction {
            text: "任务已完成",
            action,
            text_fallback: "任务已完成。可回复状态查询",
        };
        assert_eq!(
            render_reply(registry.get("fixture.rich").unwrap(), limit, body()).unwrap(),
            vec![ReplyPart {
                text: "任务已完成",
                action: Some(action)
            }],
        );
        assert_eq!(
            render_reply(registry.get("fixture.text").unwrap(), limit, body()).unwrap(),
            vec![
                ReplyPart {
                    text: "任务已完成。",
                    action: None
                },
                ReplyPart {
                    text: "可回复状态查",
                    action: None
                },
                ReplyPart {
                    text: "询",
                    action: None
                },
            ],
        );
    }

    #[test]
    fn preserves_utf16_boundaries_and_rejects_an_unrepresentable_scalar() {
        let registry = listed_channels();
        let provider = registry.get("fixture.text").unwrap();
        let text = "文😀  文";
        let utf16_limit = |max_units| ReplyTextLimit {
            max_units,
            units: TextUnits::Utf16,
        };
        let parts = render_reply(provider, utf16_limit(2), ReplyBody::Text(text)).unwrap();
        assert_eq!(
            parts.iter().map(|part| part.text).collect::<Vec<_>>(),
            ["文", "😀", "文"],
        );
        assert_eq!(
            render_reply(provider, utf16_limit(1), ReplyBody::Text(text)),
            Err("CHANNEL_REPLY_TEXT_LIMIT"),
        );
        assert_eq!(
            render_reply(provider, utf16_limit(2), ReplyBody::Text(" \0")),
            Err("CHANNEL_REPLY_TEXT_INVALID"),
        );
    }
}
