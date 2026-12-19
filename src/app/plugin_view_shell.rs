//! Host-owned chrome for plugin documents. No plugin receives arbitrary window labels.
use base64::Engine;
use serde_json::json;
use tauri::{Manager, Webview};

use crate::capability::plugin::{PluginRegistryItem, PluginViewContribution};

pub(crate) fn initialization_script(
    plugin: &PluginRegistryItem,
    view: &PluginViewContribution,
) -> String {
    let engine = base64::engine::general_purpose::STANDARD;
    let brand = format!(
        "data:image/png;base64,{}",
        engine.encode(include_bytes!("../../icons/himind-signature.png"))
    );
    let icon = plugin
        .icon
        .as_ref()
        .and_then(|icon| {
            let url = url::Url::parse(&icon.url).ok()?;
            let name = url.path().trim_start_matches('/');
            super::extension_icons::read_cached_icon(name).ok()
        })
        .map(|(bytes, mime)| format!("data:{mime};base64,{}", engine.encode(bytes)))
        .unwrap_or_else(|| {
            format!(
                "data:image/png;base64,{}",
                engine.encode(include_bytes!("../../icons/himind-tray.png"))
            )
        });
    let metadata = json!({
        "title": if view.short_title.trim().is_empty() { &view.title } else { &view.short_title },
        "description": plugin.description,
        "icon": icon,
        "brand": brand,
        "conversation": plugin.permissions.iter().any(|permission| permission == super::plugin_conversation::PERMISSION),
        "hosted": view.presentation.is_some(),
        "media_base": super::media_stream::base_url(),
    });
    format!(
        "(() => {{ const metadata = {metadata}; const stylesheet = {}; {} }})();\n{}",
        serde_json::to_string(include_str!("../../integrations/plugin-view/shell.css")).unwrap(),
        include_str!("../../integrations/plugin-view/shell.js"),
        if metadata["conversation"] == true {
            include_str!("../../integrations/plugin-view/conversation.js")
        } else {
            ""
        }
    )
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PluginWindowAction {
    State,
    Minimize,
    ToggleMaximize,
    Drag,
    Close,
}

pub(super) fn matches_view(label: &str, url: &url::Url, plugin_id: &str, view_id: &str) -> bool {
    crate::capability::plugin::is_plugin_ui_origin(url)
        && label == super::ui::plugin_view_window_label(plugin_id, view_id)
        && url
            .path_segments()
            .map(|mut path| path.next() == Some(plugin_id) && path.next() == Some(view_id))
            .unwrap_or(false)
}

#[tauri::command]
pub(crate) async fn plugin_view_window_action(
    view: Webview,
    action: PluginWindowAction,
) -> Result<serde_json::Value, String> {
    let url = view.url().map_err(|error| error.to_string())?;
    let mut segments = url
        .path_segments()
        .ok_or("plugin document path is missing")?;
    let plugin_id = segments.next().ok_or("plugin identity is missing")?;
    let view_id = segments.next().ok_or("plugin view identity is missing")?;
    // Only the calling window is acted on. Keep its controls usable even when
    // the plugin is disabled or its registry entry disappears after opening.
    let valid = !plugin_id.is_empty()
        && !view_id.is_empty()
        && matches_view(view.label(), &url, plugin_id, view_id);
    if !valid {
        return Err("plugin window identity does not match its document".into());
    }
    let window = view.window();
    let embedded = window.label() != view.label();
    if embedded
        && !matches!(
            action,
            PluginWindowAction::State | PluginWindowAction::Close
        )
    {
        return Err("PLUGIN_VIEW_PRESENTATION_UNSUPPORTED".into());
    }
    match action {
        PluginWindowAction::State => {}
        PluginWindowAction::Minimize => window.minimize().map_err(|error| error.to_string())?,
        PluginWindowAction::ToggleMaximize => {
            if window.is_maximized().map_err(|error| error.to_string())? {
                window.unmaximize().map_err(|error| error.to_string())?;
            } else {
                window.maximize().map_err(|error| error.to_string())?;
            }
        }
        PluginWindowAction::Drag => window.start_dragging().map_err(|error| error.to_string())?,
        PluginWindowAction::Close => {
            if embedded {
                let app = view.app_handle().clone();
                super::plugin_view_host::plugin_view_self(
                    view,
                    app,
                    super::plugin_view_host::SelfRequest::Close {},
                )
                .await?;
                return Ok(json!({"closing":true}));
            }
            if super::plugin_view_host::close_container(
                view.app_handle().clone(),
                view.label().to_string(),
            ) {
                return Ok(json!({"closing": true}));
            }
            // Match native plugin close, including the existing reopen/recreate path.
            // Run off the IPC callback to avoid WebView2 destruction deadlocks.
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let _ = window.close();
            });
            return Ok(json!({"closing": true}));
        }
    }
    Ok(json!({
        "maximized": window.is_maximized().map_err(|error| error.to_string())?,
        "focused": window.is_focused().map_err(|error| error.to_string())?,
        "embedded": embedded,
    }))
}

/// A plugin's viewport starts below the persistent host titlebar. Remap full
/// viewport CSS dimensions so existing fixed-height workbenches keep their footer.
pub(crate) fn adapt_stylesheet(bytes: Vec<u8>) -> Vec<u8> {
    match String::from_utf8(bytes) {
        Ok(css) => adapt_css_dimensions(&css).into_bytes(),
        Err(error) => error.into_bytes(),
    }
}

fn adapt_css_dimensions(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut result = String::with_capacity(css.len());
    let (mut index, mut copied, mut depth) = (0, 0, 0_usize);
    let (mut value, mut at_rule) = (false, false);
    let token_byte =
        |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte) || !byte.is_ascii();
    while index < bytes.len() {
        if bytes[index..].starts_with(b"/*") {
            index = css[index + 2..]
                .find("*/")
                .map_or(bytes.len(), |end| index + end + 4);
            continue;
        }
        if matches!(bytes[index], b'\'' | b'"') {
            let quote = bytes[index];
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == quote {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            continue;
        }
        // URLs and already adapted var() fallbacks are opaque CSS tokens.
        let opaque = ["url(", "var(--himind-viewport-height,"]
            .iter()
            .any(|prefix| {
                bytes[index..]
                    .get(..prefix.len())
                    .is_some_and(|text| text.eq_ignore_ascii_case(prefix.as_bytes()))
            });
        if opaque {
            index = css[index..]
                .find(')')
                .map_or(bytes.len(), |end| index + end + 1);
            continue;
        }
        match bytes[index] {
            b'@' => at_rule = true,
            b'{' => {
                depth += 1;
                value = false;
                at_rule = false;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                value = false;
                at_rule = false;
            }
            b';' => {
                value = false;
                at_rule = false;
            }
            b':' if depth > 0 && !at_rule => value = true,
            _ => {}
        }
        if value && !at_rule && (index == 0 || !token_byte(bytes[index - 1])) {
            let length = [6, 5].into_iter().find(|length| {
                bytes[index..].get(..*length).is_some_and(|text| {
                    text.eq_ignore_ascii_case(if *length == 6 { b"100dvh" } else { b"100vh" })
                }) && bytes
                    .get(index + *length)
                    .is_none_or(|next| !token_byte(*next))
            });
            if let Some(length) = length {
                result.push_str(&css[copied..index]);
                result.push_str("var(--himind-viewport-height, ");
                result.push_str(&css[index..index + length]);
                result.push(')');
                index += length;
                copied = index;
                continue;
            }
        }
        index += 1;
    }
    result.push_str(&css[copied..]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_identity_rejects_cross_view_and_foreign_origins() {
        let label = super::super::ui::plugin_view_window_label("com.test", "main");
        let own =
            url::Url::parse("http://plugin-ui.localhost/com.test/main/ui/index.html").unwrap();
        assert!(matches_view(&label, &own, "com.test", "main"));
        assert!(!matches_view("main", &own, "com.test", "main"));
        assert!(!matches_view(&label, &own, "com.test", "other"));
        let foreign = url::Url::parse("https://example.com/com.test/main/ui/index.html").unwrap();
        assert!(!matches_view(&label, &foreign, "com.test", "main"));
        let other =
            url::Url::parse("http://plugin-ui.localhost/com.other/main/ui/index.html").unwrap();
        assert!(!matches_view(&label, &other, "com.test", "main"));
    }

    #[test]
    fn viewport_adaptation_preserves_widths_and_other_dimensions() {
        let css = adapt_stylesheet(
            b".app{height:calc(100dvh - 16px);min-height:100vh;width:100vw;height:50vh}".to_vec(),
        );
        let text = String::from_utf8(css).unwrap();
        assert!(text.contains("calc(var(--himind-viewport-height, 100dvh) - 16px)"));
        assert!(text.contains("min-height:var(--himind-viewport-height, 100vh)"));
        assert!(text.contains("width:100vw;height:50vh"));
    }

    #[test]
    fn viewport_adaptation_preserves_opaque_tokens_and_is_idempotent() {
        let source = r#"/* 100vh */ @media (max-height:100vh){.app{content:'100vh';background:url(/100vh);--尺寸:100vh;max-height:1100vh;min-height:100VH}}"#;
        let actual = adapt_css_dimensions(source);
        assert!(actual.contains("/* 100vh */ @media (max-height:100vh)"));
        assert!(actual.contains("content:'100vh';background:url(/100vh)"));
        assert!(actual.contains("max-height:1100vh"));
        assert!(actual.contains("min-height:var(--himind-viewport-height, 100VH)"));
        assert!(actual.contains("--尺寸:var(--himind-viewport-height, 100vh)"));
        assert_eq!(actual, adapt_css_dimensions(&actual));
    }

    #[test]
    fn unsupported_window_actions_are_rejected() {
        assert!(serde_json::from_str::<PluginWindowAction>("\"quit_agent\"").is_err());
        assert!(serde_json::from_str::<PluginWindowAction>("\"close\"").is_ok());
    }
}
