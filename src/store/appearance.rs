//! Profile-scoped appearance preferences. Patch under the existing cross-process
//! file lock so two windows cannot overwrite unrelated preferences.
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum VisualStyle {
    Graphite,
    Paper,
    #[default]
    #[serde(other)]
    Himind,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ColorMode {
    Light,
    Dark,
    #[default]
    #[serde(other)]
    System,
}
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Density {
    Comfortable,
    #[default]
    #[serde(other)]
    Compact,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct AppearancePreferences {
    pub schema_version: u8,
    pub style_id: VisualStyle,
    pub color_mode: ColorMode,
    pub density: Density,
    pub conversation_font_size: u8,
    pub revision: u64,
}
impl Default for AppearancePreferences {
    fn default() -> Self {
        Self {
            schema_version: 2,
            style_id: VisualStyle::Himind,
            color_mode: ColorMode::System,
            density: Density::Compact,
            conversation_font_size: 16,
            revision: 0,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AppearancePatch {
    initialize_if_missing: bool,
    schema_version: Option<u8>,
    style_id: Option<VisualStyle>,
    color_mode: Option<ColorMode>,
    density: Option<Density>,
    conversation_font_size: Option<u8>,
}

fn store_path() -> PathBuf {
    super::paths::agent_home().join("appearance.json")
}
fn load_at(path: &Path) -> Result<Option<AppearancePreferences>, Box<dyn Error>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut value: AppearancePreferences = serde_json::from_slice(&bytes)?;
    if value.schema_version != 2 {
        return Err("外观配置版本不受支持".into());
    }
    if ![14, 16, 18].contains(&value.conversation_font_size) {
        value.conversation_font_size = 16;
    }
    Ok(Some(value))
}
fn save_at(path: &Path, patch: AppearancePatch) -> Result<AppearancePreferences, Box<dyn Error>> {
    if patch.schema_version.is_some_and(|version| version != 2)
        || patch
            .conversation_font_size
            .is_some_and(|size| ![14, 16, 18].contains(&size))
    {
        return Err("外观设置值不受支持".into());
    }
    let _lock = super::atomic_file::lock(path)?;
    let previous = load_at(path)?;
    if patch.initialize_if_missing {
        if let Some(value) = previous.as_ref() {
            return Ok(value.clone());
        }
    }
    let mut value = previous.clone().unwrap_or_default();
    if let Some(style) = patch.style_id {
        value.style_id = style;
    }
    if let Some(mode) = patch.color_mode {
        value.color_mode = mode;
    }
    if let Some(density) = patch.density {
        value.density = density;
    }
    if let Some(size) = patch.conversation_font_size {
        value.conversation_font_size = size;
    }
    if previous.as_ref() == Some(&value) {
        return Ok(value);
    }
    value.revision = value
        .revision
        .checked_add(1)
        .ok_or("外观配置修订超出范围")?;
    super::atomic_file::atomic_write(path, &serde_json::to_vec_pretty(&value)?)?;
    Ok(value)
}
pub(crate) fn load() -> Result<Option<AppearancePreferences>, Box<dyn Error>> {
    load_at(&store_path())
}
pub(crate) fn save(patch: AppearancePatch) -> Result<AppearancePreferences, Box<dyn Error>> {
    save_at(&store_path(), patch)
}
pub(crate) fn initialization_script() -> String {
    let value = load().ok().flatten();
    format!(
        "window.__HIMIND_APPEARANCE__ = {};",
        serde_json::to_string(&value).unwrap_or_else(|_| "null".into())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    struct TemporaryRoot(PathBuf);
    impl TemporaryRoot {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(
                std::env::temp_dir()
                    .join(format!("himind-appearance-{}-{nonce}", std::process::id())),
            )
        }
        fn file(&self) -> PathBuf {
            self.0.join("appearance.json")
        }
    }
    impl Drop for TemporaryRoot {
        fn drop(&mut self) {
            if self.0.starts_with(std::env::temp_dir())
                && self
                    .0
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("himind-appearance-")
            {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
    fn patch(value: serde_json::Value) -> AppearancePatch {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn missing_read_does_not_create_a_preferences_directory() {
        let root = TemporaryRoot::new();
        assert!(load_at(&root.file()).unwrap().is_none());
        assert!(!root.0.exists());
    }
    #[test]
    fn partial_updates_preserve_unrelated_preferences_and_are_idempotent() {
        let root = TemporaryRoot::new();
        save_at(
            &root.file(),
            patch(json!({"colorMode":"dark","styleId":"paper"})),
        )
        .unwrap();
        let updated = save_at(&root.file(), patch(json!({"density":"comfortable"}))).unwrap();
        assert_eq!(updated.color_mode, ColorMode::Dark);
        assert_eq!(updated.style_id, VisualStyle::Paper);
        assert_eq!(updated.revision, 2);
        assert_eq!(
            save_at(&root.file(), patch(json!({"density":"comfortable"}))).unwrap(),
            updated
        );
    }
    #[test]
    fn concurrent_windows_merge_disjoint_patches() {
        let root = TemporaryRoot::new();
        save_at(&root.file(), patch(json!({"colorMode":"dark"}))).unwrap();
        let first_path = root.file();
        let second_path = root.file();
        let first = std::thread::spawn(move || {
            save_at(&first_path, patch(json!({"styleId":"graphite"}))).unwrap()
        });
        let second = std::thread::spawn(move || {
            save_at(&second_path, patch(json!({"conversationFontSize":18}))).unwrap()
        });
        first.join().unwrap();
        second.join().unwrap();
        let value = load_at(&root.file()).unwrap().unwrap();
        assert_eq!(value.style_id, VisualStyle::Graphite);
        assert_eq!(value.conversation_font_size, 18);
        assert_eq!(value.color_mode, ColorMode::Dark);
        assert_eq!(value.revision, 3);
    }
    #[test]
    fn invalid_patches_and_corrupt_documents_are_not_written_through() {
        let root = TemporaryRoot::new();
        save_at(&root.file(), patch(json!({"styleId":"paper"}))).unwrap();
        let original = fs::read(root.file()).unwrap();
        assert!(save_at(&root.file(), patch(json!({"conversationFontSize":15}))).is_err());
        assert_eq!(fs::read(root.file()).unwrap(), original);
        assert!(
            serde_json::from_value::<AppearancePatch>(json!({"unrelatedPolicy":true})).is_err()
        );
        fs::write(root.file(), b"{broken").unwrap();
        assert!(save_at(&root.file(), patch(json!({"density":"comfortable"}))).is_err());
        assert_eq!(fs::read(root.file()).unwrap(), b"{broken");
    }
    #[test]
    fn unsupported_style_falls_back_without_losing_valid_fields() {
        let root = TemporaryRoot::new();
        fs::create_dir_all(&root.0).unwrap();
        fs::write(root.file(), br#"{"schemaVersion":2,"styleId":"retired","colorMode":"dark","density":"comfortable","conversationFontSize":18}"#).unwrap();
        let value = load_at(&root.file()).unwrap().unwrap();
        assert_eq!(value.style_id, VisualStyle::Himind);
        assert_eq!(value.color_mode, ColorMode::Dark);
        assert_eq!(value.density, Density::Comfortable);
        assert_eq!(value.conversation_font_size, 18);
    }
    #[test]
    fn a_late_window_migration_cannot_overwrite_host_preferences() {
        let root = TemporaryRoot::new();
        save_at(&root.file(), patch(json!({"styleId":"paper"}))).unwrap();
        let value = save_at(
            &root.file(),
            patch(json!({"initializeIfMissing":true,"styleId":"himind","colorMode":"dark"})),
        )
        .unwrap();
        assert_eq!(value.style_id, VisualStyle::Paper);
        assert_eq!(value.color_mode, ColorMode::System);
        assert_eq!(value.revision, 1);
    }
}
