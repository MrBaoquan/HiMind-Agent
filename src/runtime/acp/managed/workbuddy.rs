//! The official WorkBuddy Code npm CLI. Desktop-internal launchers are separate.
use super::{resolve_executable, AcpProfile};
use crate::runtime::acp::launch::Executable;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub(super) const VERIFIED_VERSION: &str = "2.189.0";
const CONFIG_DIR: &str = "CODEBUDDY_CONFIG_DIR";

#[derive(Clone)]
pub(super) struct Installation {
    node: PathBuf,
    entry: PathBuf,
    package: PathBuf,
    profile: AcpProfile,
}

impl Installation {
    pub(super) fn discover(profile: AcpProfile) -> Result<Self, String> {
        let invalid = "WORKBUDDY_PROFILE_INVALID";
        let [entry, flag] = profile.args.as_slice() else {
            return Err(invalid.into());
        };
        if flag != "--acp" || profile.version != VERIFIED_VERSION || !Path::new(entry).is_absolute()
        {
            return Err(invalid.into());
        }
        let config = profile.env.get(CONFIG_DIR).map(Path::new).ok_or(invalid)?;
        if !config.is_absolute() || !config.is_dir() {
            return Err("WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE".into());
        }
        let node =
            resolve_executable(&profile.executable).map_err(|_| "WORKBUDDY_RUNTIME_UNAVAILABLE")?;
        if !node
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("node"))
        {
            return Err(invalid.into());
        }
        let entry = Path::new(entry)
            .canonicalize()
            .map_err(|_| "WORKBUDDY_RUNTIME_UNAVAILABLE")?;
        let package = entry
            .parent()
            .and_then(Path::parent)
            .ok_or(invalid)?
            .to_path_buf();
        if entry != package.join("bin/codebuddy") {
            return Err(invalid.into());
        }
        let manifest_path = package.join("package.json");
        let manifest = std::fs::read(&manifest_path).map_err(|_| invalid)?;
        if manifest.len() > 65_536 {
            return Err(invalid.into());
        }
        let metadata: Value = serde_json::from_slice(&manifest).map_err(|_| invalid)?;
        if metadata["name"] != "@tencent-ai/codebuddy-code"
            || metadata["version"] != VERIFIED_VERSION
            || !package.join("dist/codebuddy-headless.js").is_file()
        {
            return Err("WORKBUDDY_RELEASE_UNSUPPORTED".into());
        }
        Ok(Self {
            node,
            entry,
            package,
            profile,
        })
    }

    pub(super) fn identity_files(&self) -> Result<Vec<Executable>, String> {
        [
            &self.entry,
            &self.package.join("package.json"),
            &self.package.join("dist/codebuddy-headless.js"),
        ]
        .into_iter()
        .map(|path| {
            Executable::capture(path.to_str().ok_or("WORKBUDDY_PROFILE_INVALID")?)
                .map_err(|_| "WORKBUDDY_RUNTIME_UNAVAILABLE".into())
        })
        .collect()
    }

    pub(super) fn command(&self, workspace: &Path) -> Command {
        let mut command = Command::new(&self.node);
        command
            .args([self.entry.as_os_str(), std::ffi::OsStr::new("--acp")])
            .current_dir(workspace);
        crate::runtime::process::remove_himind_secret_environment(&mut command);
        for key in std::env::vars_os().map(|(key, _)| key) {
            let text = key.to_string_lossy().to_ascii_uppercase();
            if text.starts_with("CODEBUDDY_") || text.starts_with("ANTHROPIC_") {
                command.env_remove(key);
            }
        }
        command.env_remove("NODE_OPTIONS").env_remove("NODE_PATH");
        command
            .env(CONFIG_DIR, &self.profile.env[CONFIG_DIR])
            .env("CODEBUDDY_FORCE_HEADLESS_BUNDLE", "1")
            .env("CODEBUDDY_DISABLE_PLUGIN_INSTALLS", "1")
            .env("CODEBUDDY_DISABLE_AUTO_MEMORY", "1")
            .env("CODEBUDDY_CODE_ENABLE_TELEMETRY", "0")
            .env("DISABLE_AUTOUPDATER", "1");
        for key in ["CODEBUDDY_MODEL", "CODEBUDDY_BASE_URL", "CODEBUDDY_API_KEY"] {
            if let Some(value) = self.profile.env.get(key) {
                command.env(key, value);
            }
        }
        crate::runtime::process::configure_hidden_process(&mut command);
        command
    }
}
