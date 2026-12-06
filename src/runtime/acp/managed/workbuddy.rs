//! The official WorkBuddy Code npm CLI. Desktop-internal launchers are separate.
use super::{resolve_executable, AcpProfile, Backend, WORKBUDDY_PROVIDER};
use crate::runtime::acp::launch::Executable;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

pub(super) const VERIFIED_VERSION: &str = "2.189.0";
const CONFIG_DIR: &str = "CODEBUDDY_CONFIG_DIR";
const PACKAGE: &str = "@tencent-ai/codebuddy-code";
const PACKAGE_PATH: &str = "node_modules/@tencent-ai/codebuddy-code";
const ENTRY: &str = "bin/codebuddy";
const PACKAGE_URL: &str =
    "https://registry.npmjs.org/@tencent-ai/codebuddy-code/-/codebuddy-code-2.189.0.tgz";
const PACKAGE_SHA512: &str =
    "D4Dyb6oL2hV1FnjGnn60b7XWuD4CccqRfEvx8jqsn5uboAaRBC73jMI9KjFLT3Cs/5xSVkIhHdFZMbSKSudAFg==";
static SETUP: Mutex<()> = Mutex::new(());
static CHECK: Mutex<Option<AccountCheck>> = Mutex::new(None);
const ACCOUNT_CHECK_TTL: Duration = Duration::from_secs(90);

struct AccountCheck {
    identity: [u8; 64],
    observed_at: Instant,
    state: &'static str,
}

fn root() -> PathBuf {
    crate::store::paths::agent_home().join("executors/workbuddy")
}

fn managed_package() -> PathBuf {
    root().join(VERIFIED_VERSION).join(PACKAGE_PATH)
}

fn local_packages() -> impl Iterator<Item = PathBuf> {
    let cli = ["codebuddy", "codebuddy-code", "cbc"]
        .into_iter()
        .filter_map(crate::runtime::process::resolve_local_executable)
        .filter(|path| path.is_absolute())
        .flat_map(|path| {
            let mut candidates = Vec::new();
            if let Some(parent) = path.parent() {
                candidates.push(parent.join(PACKAGE_PATH));
            }
            if let Ok(real) = path.canonicalize() {
                if let Some(package) = real.parent().and_then(Path::parent) {
                    candidates.push(package.to_path_buf());
                }
            }
            candidates
        });
    cli.chain(
        std::env::var_os("APPDATA").map(|path| PathBuf::from(path).join("npm").join(PACKAGE_PATH)),
    )
}

fn compact_path(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "WORKBUDDY_PROFILE_INVALID".into())
}

fn implicit_profile(package: &Path, config: &Path, source: &str) -> Result<AcpProfile, String> {
    let node = local_node()?;
    Ok(AcpProfile {
        executable: compact_path(&node)?,
        args: vec![compact_path(&package.join(ENTRY))?, "--acp".into()],
        env: [(CONFIG_DIR.into(), compact_path(config)?)].into(),
        version: VERIFIED_VERSION.into(),
        permission_policy: "deny".into(),
        source: source.into(),
    })
}

fn local_node() -> Result<PathBuf, String> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    crate::runtime::process::resolve_local_executable(name)
        .filter(|path| {
            path.file_stem()
                .is_some_and(|stem| stem.eq_ignore_ascii_case("node"))
        })
        .ok_or_else(|| "WORKBUDDY_NODE_REQUIRED".into())
}

fn explicit_profile() -> Result<Option<AcpProfile>, String> {
    let records = crate::store::acp_profiles::list().map_err(|_| "WORKBUDDY_PROFILE_INVALID")?;
    if records
        .iter()
        .any(|record| record.provider_id == WORKBUDDY_PROVIDER && !record.enabled)
    {
        return Err("WORKBUDDY_DISABLED".into());
    }
    super::super::configured_profiles()
        .map(|mut profiles| profiles.remove(WORKBUDDY_PROVIDER))
        .map_err(|_| "WORKBUDDY_PROFILE_INVALID".into())
}

fn user_config() -> Option<PathBuf> {
    super::super::home_directory().map(|home| home.join(".codebuddy"))
}

pub(super) fn resolve() -> Result<Installation, String> {
    let installation = resolve_candidate()?;
    if !installation.config().is_dir() {
        return Err("WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE".into());
    }
    Ok(installation)
}

fn resolve_candidate() -> Result<Installation, String> {
    if let Some(profile) = explicit_profile()? {
        return Installation::discover_candidate(profile);
    }
    let managed = managed_package();
    if managed.is_dir() {
        return Installation::discover_candidate(implicit_profile(
            &managed,
            &root().join("config"),
            "managed",
        )?);
    }
    let config = user_config().ok_or("WORKBUDDY_PROFILE_UNAVAILABLE")?;
    let mut unavailable = "WORKBUDDY_PROFILE_UNAVAILABLE".to_string();
    for package in local_packages().filter(|path| path.join("package.json").is_file()) {
        match implicit_profile(&package, &config, "local")
            .and_then(Installation::discover_candidate)
        {
            Ok(installation) => return Ok(installation),
            Err(error) => unavailable = error,
        }
    }
    Err(unavailable)
}

pub(crate) fn status() -> Value {
    match resolve_candidate() {
        Ok(runtime) => {
            let state = if !runtime.config().is_dir() {
                if runtime.is_discovered() {
                    "sign_in"
                } else {
                    "repair"
                }
            } else {
                let identity = runtime.account_identity();
                CHECK
                    .lock()
                    .ok()
                    .and_then(|check| {
                        let check = check.as_ref()?;
                        (check.observed_at.elapsed() < ACCOUNT_CHECK_TTL
                            && identity == check.identity)
                            .then_some(check.state)
                    })
                    .unwrap_or("check_account")
            };
            json!({
                "provider_id": WORKBUDDY_PROVIDER, "state":state, "version":VERIFIED_VERSION,
                "source":match runtime.profile.source.as_str() { "managed" => "managed", "local" => "local", _ => "custom" }
            })
        }
        Err(error) => json!({
            "provider_id": WORKBUDDY_PROVIDER, "state":match error.as_str() {
                "WORKBUDDY_DISABLED" => "disabled",
                "WORKBUDDY_PROFILE_UNAVAILABLE" => if local_node().is_ok() { "missing" } else { "needs_node" },
                "WORKBUDDY_NODE_REQUIRED" => "needs_node",
                "WORKBUDDY_RELEASE_UNSUPPORTED" => "incompatible",
                _ => "repair"
            },
            "reason":error
        }),
    }
}

pub(crate) fn setup(action: &str) -> Result<Value, String> {
    let _guard = SETUP
        .try_lock()
        .map_err(|_| "WORKBUDDY_SETUP_IN_PROGRESS")?;
    match action {
        "install" => install()?,
        "check" => check_account()?,
        "login" => {
            open_login()?;
            remember_check(None);
            return Ok(
                json!({"provider_id":WORKBUDDY_PROVIDER,"state":"check_account","version":VERIFIED_VERSION}),
            );
        }
        _ => return Err("EXECUTOR_SETUP_INVALID_ACTION".into()),
    }
    Ok(status())
}

fn remember_check(value: Option<AccountCheck>) {
    if let Ok(mut check) = CHECK.lock() {
        *check = value;
    }
}

fn check_account() -> Result<(), String> {
    let installation = resolve_candidate()?;
    if !installation.config().is_dir() {
        return if installation.is_discovered() {
            Ok(())
        } else {
            Err("WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE".into())
        };
    }
    let workspace = setup_workspace()?;
    let identity = installation.launch_identity();
    let models = crate::session_service::runtime::deepseek_harness::discover_models(
        Backend::WorkBuddy,
        &compact_path(&workspace)?,
        None,
    );
    let state = match models {
        Ok(models) if models.as_array().is_some_and(|models| !models.is_empty()) => "ready",
        Ok(_) => "no_models",
        Err(error) if error == "WORKBUDDY_AUTH_REQUIRED" => "sign_in",
        Err(error) => return Err(error),
    };
    let current = resolve_candidate()?;
    if current.launch_identity() != identity {
        return Err("WORKBUDDY_INSTALLATION_CHANGED".into());
    }
    remember_check(Some(AccountCheck {
        identity: current.account_identity(),
        observed_at: Instant::now(),
        state,
    }));
    Ok(())
}

fn setup_workspace() -> Result<PathBuf, String> {
    let workspace = root().join("check");
    fs::create_dir_all(&workspace).map_err(|_| "WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE")?;
    Ok(workspace)
}

fn open_login() -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let runtime = resolve_candidate()?;
        if runtime.is_discovered() && !runtime.config().is_dir() {
            fs::create_dir_all(runtime.config())
                .map_err(|_| "WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE")?;
        }
        let workspace = setup_workspace()?;
        runtime
            .command_for(&workspace, false)
            .creation_flags(0x00000010)
            .spawn()
            .map_err(|_| "WORKBUDDY_LOGIN_WINDOW_UNAVAILABLE".to_string())
            .map(|mut child| {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            })
    }
    #[cfg(not(windows))]
    Err("WORKBUDDY_LOGIN_WINDOW_UNAVAILABLE".into())
}

fn install() -> Result<(), String> {
    match resolve_candidate() {
        Ok(_) => return Ok(()),
        Err(error) if error == "WORKBUDDY_PROFILE_UNAVAILABLE" => {}
        Err(error) => return Err(error),
    }
    let root = root();
    let destination = root.join(VERIFIED_VERSION);
    if destination.exists() {
        return Err("WORKBUDDY_INSTALL_INCOMPLETE".into());
    }
    let node = local_node()?;
    let npm_paths = node.parent().into_iter().flat_map(|bin| {
        [
            bin.join("node_modules/npm/bin/npm-cli.js"),
            bin.join("../lib/node_modules/npm/bin/npm-cli.js"),
        ]
    });
    let npm = npm_paths
        .filter(|path| path.is_absolute())
        .find(|path| path.is_file())
        .ok_or("WORKBUDDY_NPM_REQUIRED")?;
    let staging = root.join(format!("setup-{:032x}", rand::random::<u128>()));
    fs::create_dir_all(&root).map_err(|_| "WORKBUDDY_INSTALL_DIRECTORY_UNAVAILABLE")?;
    fs::create_dir(&staging).map_err(|_| "WORKBUDDY_INSTALL_DIRECTORY_UNAVAILABLE")?;
    let result = (|| -> Result<(), String> {
        let archive = staging.join("workbuddy.tgz");
        download_package(&archive)?;
        let mut command = crate::runtime::process::hidden_command(&node);
        command
            .arg(npm)
            .args([
                "install",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
                "--no-package-lock",
                "--registry=https://registry.npmjs.org",
                "--userconfig",
                "empty.npmrc",
                "--globalconfig",
                "empty-global.npmrc",
            ])
            .arg(&archive)
            .current_dir(&staging)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::runtime::process::remove_himind_secret_environment(&mut command);
        for key in std::env::vars_os().map(|(key, _)| key) {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if name.starts_with("NPM_CONFIG_")
                || name.starts_with("CODEBUDDY_")
                || matches!(
                    name.as_str(),
                    "NPM_TOKEN" | "NODE_AUTH_TOKEN" | "NODE_OPTIONS" | "NODE_PATH"
                )
            {
                command.env_remove(key);
            }
        }
        let (mut child, tree) = crate::runtime::owned_tree::OwnedTree::spawn(&mut command)
            .map_err(|_| "WORKBUDDY_INSTALL_START_FAILED")?;
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            if let Some(status) = child.try_wait().map_err(|_| "WORKBUDDY_INSTALL_FAILED")? {
                if !status.success() || tree.has_active_processes().unwrap_or(true) {
                    return Err("WORKBUDDY_INSTALL_FAILED".into());
                }
                break;
            }
            if Instant::now() >= deadline {
                let _ = tree.terminate(&mut child);
                return Err("WORKBUDDY_INSTALL_TIMEOUT".into());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        fs::remove_file(archive).map_err(|_| "WORKBUDDY_INSTALL_FAILED")?;
        let check_profile = staging.join("check-profile");
        fs::create_dir(&check_profile).map_err(|_| "WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE")?;
        let candidate = Installation::discover_candidate(implicit_profile(
            &staging.join(PACKAGE_PATH),
            &check_profile,
            "managed",
        )?)?;
        // Verify executable identity before publishing the versioned install.
        let output = crate::runtime::process::verify_command_with_cancel(
            candidate.node.as_os_str(),
            &["--version"],
            Duration::from_secs(5),
            &|| Ok(false),
        )
        .map_err(|_| "WORKBUDDY_NODE_REQUIRED")?;
        if output
            .trim()
            .strip_prefix('v')
            .and_then(|version| semver::Version::parse(version).ok())
            .is_none_or(|version| version < semver::Version::new(18, 20, 8))
        {
            return Err("WORKBUDDY_NODE_REQUIRED".into());
        }
        crate::session_service::runtime::deepseek_harness::probe_workbuddy_installation(
            &super::Installation::staging_workbuddy(candidate),
            &staging,
        )?;
        fs::remove_dir_all(check_profile).map_err(|_| "WORKBUDDY_INSTALL_FAILED")?;
        if resolve_candidate().err().as_deref() != Some("WORKBUDDY_PROFILE_UNAVAILABLE") {
            return Err("WORKBUDDY_INSTALLATION_CHANGED".into());
        }
        fs::rename(&staging, destination).map_err(|_| "WORKBUDDY_INSTALL_ACTIVATION_FAILED".into())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn download_package(path: &Path) -> Result<(), String> {
    let mut response = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(240))
        .build()
        .and_then(|client| client.get(PACKAGE_URL).send())
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|_| "WORKBUDDY_DOWNLOAD_FAILED")?;
    if !response.status().is_success() {
        return Err("WORKBUDDY_DOWNLOAD_FAILED".into());
    }
    let mut digest = Sha512::new();
    let mut output =
        fs::File::create(path).map_err(|_| "WORKBUDDY_INSTALL_DIRECTORY_UNAVAILABLE")?;
    let mut buffer = vec![0; 64 * 1024];
    let mut bytes = 0;
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|_| "WORKBUDDY_DOWNLOAD_FAILED")?;
        if read == 0 {
            break;
        }
        bytes += read;
        if bytes > 256 * 1024 * 1024 {
            return Err("WORKBUDDY_DOWNLOAD_INVALID".into());
        }
        digest.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(|_| "WORKBUDDY_DOWNLOAD_FAILED")?;
    }
    if STANDARD.encode(digest.finalize()) != PACKAGE_SHA512 {
        return Err("WORKBUDDY_DOWNLOAD_INVALID".into());
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Installation {
    node: PathBuf,
    entry: PathBuf,
    package: PathBuf,
    profile: AcpProfile,
}

impl Installation {
    fn discover_candidate(profile: AcpProfile) -> Result<Self, String> {
        let invalid = "WORKBUDDY_PROFILE_INVALID";
        let [entry, flag] = profile.args.as_slice() else {
            return Err(invalid.into());
        };
        if flag != "--acp" || profile.version != VERIFIED_VERSION || !Path::new(entry).is_absolute()
        {
            return Err(invalid.into());
        }
        let config = profile.env.get(CONFIG_DIR).map(Path::new).ok_or(invalid)?;
        let node =
            resolve_executable(&profile.executable).map_err(|_| "WORKBUDDY_RUNTIME_UNAVAILABLE")?;
        if !node.is_absolute()
            || !node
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
        if entry != package.join(ENTRY) {
            return Err(invalid.into());
        }
        let manifest_path = package.join("package.json");
        let mut manifest = Vec::new();
        fs::File::open(&manifest_path)
            .map_err(|_| invalid)?
            .take(65_537)
            .read_to_end(&mut manifest)
            .map_err(|_| invalid)?;
        if manifest.len() > 65_536 {
            return Err(invalid.into());
        }
        let metadata: Value = serde_json::from_slice(&manifest).map_err(|_| invalid)?;
        if metadata["name"] != PACKAGE
            || metadata["version"] != VERIFIED_VERSION
            || !package.join("dist/codebuddy-headless.js").is_file()
        {
            return Err("WORKBUDDY_RELEASE_UNSUPPORTED".into());
        }
        if !config.is_absolute() {
            return Err("WORKBUDDY_CONFIG_DIRECTORY_UNAVAILABLE".into());
        }
        Ok(Self {
            node,
            entry,
            package,
            profile,
        })
    }

    fn config(&self) -> &Path {
        Path::new(&self.profile.env[CONFIG_DIR])
    }

    fn is_discovered(&self) -> bool {
        matches!(self.profile.source.as_str(), "managed" | "local")
    }

    fn launch_identity(&self) -> [u8; 64] {
        let mut digest = Sha512::new();
        digest.update(serde_json::to_vec(&self.profile).unwrap_or_default());
        for path in [
            &self.node,
            &self.entry,
            &self.package.join("package.json"),
            &self.package.join("dist/codebuddy-headless.js"),
        ] {
            update_file_stamp(&mut digest, path);
        }
        digest.finalize().into()
    }

    fn account_identity(&self) -> [u8; 64] {
        let mut digest = Sha512::new();
        digest.update(self.launch_identity());
        for path in [
            self.config(),
            &self.config().join("settings.json"),
            &self.config().join("auth.json"),
        ] {
            update_file_stamp(&mut digest, path);
        }
        digest.finalize().into()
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
        self.command_for(workspace, true)
    }

    fn command_for(&self, workspace: &Path, acp: bool) -> Command {
        let mut command = Command::new(&self.node);
        command.arg(&self.entry).current_dir(workspace);
        if acp {
            command.arg("--acp");
        }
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
            .env("CODEBUDDY_DISABLE_PLUGIN_INSTALLS", "1")
            .env("CODEBUDDY_DISABLE_AUTO_MEMORY", "1")
            .env("CODEBUDDY_CODE_ENABLE_TELEMETRY", "0")
            .env("DISABLE_AUTOUPDATER", "1");
        for key in ["CODEBUDDY_MODEL", "CODEBUDDY_BASE_URL", "CODEBUDDY_API_KEY"] {
            if let Some(value) = self.profile.env.get(key) {
                command.env(key, value);
            }
        }
        if acp {
            command.env("CODEBUDDY_FORCE_HEADLESS_BUNDLE", "1");
            crate::runtime::process::configure_hidden_process(&mut command);
        }
        command
    }
}

fn update_file_stamp(digest: &mut Sha512, path: &Path) {
    digest.update(path.as_os_str().as_encoded_bytes());
    if let Ok(info) = fs::metadata(path) {
        digest.update(info.len().to_le_bytes());
        if let Some(modified) = info
            .modified()
            .ok()
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        {
            digest.update(modified.as_nanos().to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "downloads the official WorkBuddy package into an explicitly provided isolated folder"]
    fn workbuddy_setup_installs_and_checks_official_cli_without_credentials() {
        let _lock = crate::store::paths::test_env_lock();
        let base = PathBuf::from(
            std::env::var_os("HIMIND_WORKBUDDY_SETUP_TEST_ROOT")
                .expect("isolated test root is required"),
        );
        assert!(base.is_absolute() && base.is_dir());
        let test_home = base.join(format!("wb-{:016x}", rand::random::<u64>()));
        fs::create_dir(&test_home).unwrap();
        let changes = [
            ("HIMIND_AGENT_HOME", test_home.join("agent")),
            ("USERPROFILE", test_home.join("user")),
            ("APPDATA", test_home.join("roaming")),
        ];
        let previous: Vec<_> = changes
            .iter()
            .map(|(name, _)| (*name, std::env::var_os(name)))
            .collect();
        let profiles = std::env::var_os("HIMIND_ACP_STDIO_PROFILES_JSON");
        for (name, path) in &changes {
            fs::create_dir(path).unwrap();
            std::env::set_var(name, path);
        }
        std::env::remove_var("HIMIND_ACP_STDIO_PROFILES_JSON");
        let result = (|| -> Result<Value, String> {
            assert_eq!(status()["state"], "missing");
            let installed = setup("install")?;
            assert_eq!(installed["state"], "sign_in");
            assert_eq!(installed["source"], "managed");
            assert!(
                !root().join("config").exists(),
                "Installation must leave account setup to the user"
            );
            let runtime = resolve_candidate()?;
            fs::create_dir(runtime.config()).map_err(|error| error.to_string())?;
            let checked = setup("check")?;
            assert_eq!(checked["state"], "sign_in");
            assert_eq!(status()["state"], "sign_in");
            assert_eq!(runtime.profile.version, VERIFIED_VERSION);
            Ok(json!({"directory":test_home, "installed":installed, "account_check":checked}))
        })();
        for (name, value) in previous
            .into_iter()
            .chain([("HIMIND_ACP_STDIO_PROFILES_JSON", profiles)])
        {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
        }
        println!(
            "WorkBuddy native setup evidence at {}: {}",
            test_home.display(),
            result.unwrap()
        );
    }

    #[test]
    fn workbuddy_setup_reuses_verified_local_package_and_keeps_login_interactive() {
        let dir = std::env::temp_dir().join(format!(
            "himind-workbuddy-setup-{:032x}",
            rand::random::<u128>()
        ));
        let package = dir.join(PACKAGE_PATH);
        fs::create_dir_all(package.join("bin")).unwrap();
        fs::create_dir_all(package.join("dist")).unwrap();
        fs::write(package.join(ENTRY), "").unwrap();
        fs::write(package.join("dist/codebuddy-headless.js"), "").unwrap();
        fs::write(
            package.join("package.json"),
            json!({"name": PACKAGE, "version": VERIFIED_VERSION}).to_string(),
        )
        .unwrap();
        let node = dir.join(if cfg!(windows) { "node.exe" } else { "node" });
        fs::write(&node, "").unwrap();
        let profile = AcpProfile {
            executable: node.to_string_lossy().into_owned(),
            args: vec![
                package.join(ENTRY).to_string_lossy().into_owned(),
                "--acp".into(),
            ],
            env: [(
                CONFIG_DIR.into(),
                dir.join("unused-account").to_string_lossy().into_owned(),
            )]
            .into(),
            version: VERIFIED_VERSION.into(),
            permission_policy: "deny".into(),
            source: "local".into(),
        };
        let install = Installation::discover_candidate(profile.clone()).unwrap();
        assert!(
            !install.config().exists(),
            "Discovery must never create an account directory"
        );
        let login = install.command_for(&dir, false);
        assert!(!login.get_args().any(|arg| arg == "--acp"));
        assert!(!login
            .get_envs()
            .any(|(key, value)| key == "CODEBUDDY_FORCE_HEADLESS_BUNDLE" && value.is_some()));
        let acp = install.command(&dir);
        assert!(acp.get_args().any(|arg| arg == "--acp"));
        assert!(acp
            .get_envs()
            .any(|(key, value)| key == "CODEBUDDY_FORCE_HEADLESS_BUNDLE" && value.is_some()));
        fs::create_dir(install.config()).unwrap();
        let previous = install.account_identity();
        fs::write(install.config().join("settings.json"), "{}").unwrap();
        assert_ne!(install.account_identity(), previous);
        fs::write(
            package.join("package.json"),
            json!({"name": PACKAGE, "version": "999.0.0"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            Installation::discover_candidate(profile).err().as_deref(),
            Some("WORKBUDDY_RELEASE_UNSUPPORTED")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
