//! Builds the isolated official ACP launch for an authorized personal ChatOnly session.
use super::deepseek_harness::{Installation, CREDENTIAL_REF, ROUTE};
use crate::app::ai_provider_import::deepseek_harness::LaunchSource;
use rand::{rngs::OsRng, RngCore};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) const POLICY_VERSION: u16 = 1;
const POLICY: &[u8] = include_bytes!("../../session_service/runtime/deepseek_chat_only.mjs");
const VERIFIED_ASARS: &[&str] = &[
    "5ec8acd9e72b93b6680c953c1be44a729fd3a5170e472e8025690a1713d20f69",
    // DeepSeek Harness 0.2.2-rc.5, verified against the signed installer.
    "83056cd15d2bd3d42c076362dfb07d2c4b920d579f1c374680dd34bbf2a2877d",
];
pub(crate) const HARNESS_UNVERIFIED: &str = "DEEPSEEK_CHAT_ONLY_HARNESS_UNVERIFIED";
const DISABLED: &[&str] = &[
    "tool-executor-native",
    "tool-executor-ptc",
    "agent-instructions",
    "skill-filesystem",
    "tool-skill",
    "tool-bash",
    "tool-pwsh",
    "tool-jobs",
    "tool-fs",
    "tool-fs-search",
    "tool-plugin-manager",
    "plugin-manager",
    "tool-agent-team",
    "tool-subagent",
    "tool-subagent-fork",
    "tool-subagent-control",
    "tool-workflow",
    "tool-web",
    "remote-access",
    "typert-gateway",
    "typert-loader",
    "mcp-resources",
    "web-search-deepseek",
    "web-fetch-http",
    "hmr",
    "config-editor",
    "settings",
];
const PROFILE_FILES: &[(&str, &str)] = &[
    (
        "cordis.patch.yml",
        "ef189a8c27db6d63930aa3046a3040482e952eafcb7487c644d508e8d461f027",
    ),
    (
        "cordis.yml",
        "c300dcf2ebc5f02062d6591268d29d3db6fe45e0cb138f5467276fe2ba06076e",
    ),
    (
        "package.json",
        "d6511d00d6e12e0a83115fe34a71425d736f7cea71fb50fe3ebf4c35e602ccf2",
    ),
    (
        "pnpm-workspace.yaml",
        "ae7c5b68e2f157528e62885804e69e88583897b775e03c86fcbe52feaf498aba",
    ),
];

pub(crate) struct ChatOnlyLaunch {
    pub(crate) command: Command,
    pub(crate) ready_line: String,
    pub(crate) launch_directory: LaunchDirectory,
}

pub(crate) struct LaunchDirectory(PathBuf);

impl LaunchDirectory {
    fn new(runtime: &Path, nonce: &str) -> Result<Self, String> {
        let parent =
            fs::canonicalize(runtime).map_err(|_| "DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
        let path = parent.join(format!("launch-{nonce}"));
        fs::create_dir(&path).map_err(|_| "DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
        Ok(Self(path))
    }
}

impl Drop for LaunchDirectory {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.0).is_ok_and(|meta| {
            meta.is_dir()
                && !crate::session_service::runtime::personal_chat_scope::is_reparse_point(&meta)
        }) && fs::canonicalize(&self.0).is_ok_and(|resolved| resolved == self.0)
        {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// Child output is never logged by this reader. A malformed or overlong status
/// line closes the startup channel so the caller can terminate the child.
pub(crate) fn watch_ready(mut stderr: impl BufRead, expected: String, on_ready: impl FnOnce()) {
    let mut callback = Some(on_ready);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = io::Read::take(&mut stderr, 8193).read_until(b'\n', &mut line);
        if !matches!(read, Ok(1..=8192)) || line.last() != Some(&b'\n') {
            break;
        }
        let body = &line[..line.len() - 1];
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        if body == expected.as_bytes() {
            if let Some(callback) = callback.take() {
                callback();
            }
        }
    }
}

pub(crate) fn policy_hash() -> String {
    format!("{:x}", Sha256::digest(POLICY))
}

pub(crate) fn require_verified_harness(installation: &Installation) -> Result<(), String> {
    let digest = file_hash(installation.asar_path())?;
    if !VERIFIED_ASARS.contains(&digest.as_str()) {
        return Err(HARNESS_UNVERIFIED.into());
    }
    Ok(())
}

pub(crate) fn prepare(
    installation: &Installation,
    workspace: &Path,
    version: u16,
    expected_policy: &str,
) -> Result<ChatOnlyLaunch, String> {
    let hash = policy_hash();
    if version != POLICY_VERSION || expected_policy != hash {
        return Err("DEEPSEEK_CHAT_ONLY_POLICY_MISMATCH".into());
    }
    require_verified_harness(installation)?;
    let source = crate::app::ai_provider_import::deepseek_harness::launch_source()
        .map_err(|_| "DEEPSEEK_HARNESS_SOURCE_UNAVAILABLE")?
        .ok_or("DEEPSEEK_CHAT_ONLY_MODEL_SOURCE_REQUIRED")?;
    compose(installation, workspace, &hash, source)
}

fn compose(
    installation: &Installation,
    workspace: &Path,
    hash: &str,
    source: LaunchSource,
) -> Result<ChatOnlyLaunch, String> {
    let marker = workspace
        .parent()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name == "conversation-scratch")
        })
        .ok_or("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
    let ledger_root = marker
        .parent()
        .ok_or("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
    let session = workspace
        .file_name()
        .ok_or("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
    let ledger_root =
        fs::canonicalize(ledger_root).map_err(|_| "DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
    let scratch_root =
        crate::session_service::runtime::personal_chat_scope::validate_scratch_root_at(
            &ledger_root,
        )?;
    let scratch = crate::session_service::runtime::personal_chat_scope::prepare_scratch_directory(
        &scratch_root,
        session,
    )?;
    let runtime = directory(&directory(&ledger_root, "conversation-runtime")?, session)?;
    let dsh_home = directory(&runtime, "dsh-home")?;
    check_profiles(&dsh_home)?;
    let mut nonce_bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut nonce_bytes)
        .map_err(|_| "DEEPSEEK_CHAT_ONLY_ENTROPY_UNAVAILABLE")?;
    let nonce: String = nonce_bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // The native runtime extracts code into LOCALAPPDATA on each startup.
    // Use fresh directories for executable caches and profile discovery while
    // retaining the ACP session history in DSH_HOME.
    let launch_directory = LaunchDirectory::new(&runtime, &nonce[..32])?;
    let user_dir = directory(&launch_directory.0, "user")?;
    let agents_dir = directory(&launch_directory.0, "agents")?;
    let temp_dir = directory(&launch_directory.0, "tmp")?;
    let module = runtime.join(format!("policy-{hash}.mjs"));
    write_checked_file(&module, POLICY)?;
    let overlay = launch_directory.0.join("overlay.json");
    let module_path = for_node(&module)?;
    let cwd = for_node(&scratch)?;
    let content = overlay_bytes(&module_path, &cwd, &nonce, hash, &source);
    write_checked_file(&overlay, &content)?;

    let user_path = for_node(&user_dir)?;
    let mut command = installation.command();
    command.env_clear().current_dir(&scratch);
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
    command
        .args(["--profile", "acp", "--patch"])
        .arg(for_node(&overlay)?)
        .env("ELECTRON_RUN_AS_NODE", "1")
        .env("DSH_HOME", for_node(&dsh_home)?)
        .env("DSH_AGENTS_HOME", for_node(&agents_dir)?)
        .env("DSH_PERMISSION_MODE", "read-only")
        .env("DSH_TELEMETRY_DISABLED", "1")
        .env(
            "HOMEDRIVE",
            user_path
                .get(..2)
                .ok_or("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?,
        )
        .env(
            "HOMEPATH",
            user_path
                .get(2..)
                .ok_or("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?,
        )
        .env("USERPROFILE", &user_path)
        .env("APPDATA", &user_path)
        .env("LOCALAPPDATA", &user_path)
        .env("TEMP", for_node(&temp_dir)?)
        .env("TMP", for_node(&temp_dir)?)
        .env(CREDENTIAL_REF, source.token);
    crate::runtime::process::configure_hidden_process(&mut command);
    Ok(ChatOnlyLaunch {
        command,
        ready_line: format!("HIMIND_DSH_CHAT_ONLY_READY {POLICY_VERSION} {nonce} {hash}"),
        launch_directory,
    })
}

fn overlay_bytes(
    module: &str,
    cwd: &str,
    nonce: &str,
    hash: &str,
    source: &LaunchSource,
) -> Vec<u8> {
    let mut rows: Vec<_> = DISABLED
        .iter()
        .map(|id| json!({"id":id,"disabled":true}))
        .collect();
    rows.extend([
        json!({"id":"sandbox-policy","config":{"mode":"read-only","workspaceRoot":cwd}}),
        json!({"id":"approval","config":{"policy":"ask"}}),
        json!({"id":"llm-pi-ai","config":{"providers":{(ROUTE):source.route}}}),
        json!({"id":"acp","config":{"provider":ROUTE,"model":source.default_model}}),
        json!({"insert":[{"id":"himind-chat-only","name":module,
            "config":{"nonce":nonce,"policySha256":hash}}]}),
    ]);
    serde_json::to_vec(&rows).expect("the ChatOnly profile consists of bounded JSON values")
}

fn directory(parent: &Path, name: impl AsRef<Path>) -> Result<PathBuf, String> {
    crate::session_service::runtime::personal_chat_scope::ensure_directory(
        parent,
        name,
        "DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID",
    )
}

fn for_node(path: &Path) -> Result<String, String> {
    let path = path
        .to_str()
        .ok_or("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID")?;
    let display = path.strip_prefix("\\\\?\\").unwrap_or(path);
    if cfg!(windows) && !(display.as_bytes().get(1) == Some(&b':') && !display.starts_with("UNC\\"))
    {
        return Err("DEEPSEEK_CHAT_ONLY_WORKSPACE_INVALID".into());
    }
    Ok(display.into())
}

fn write_checked_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if !meta.is_file()
                || crate::session_service::runtime::personal_chat_scope::is_reparse_point(
                    &meta,
                ) =>
        {
            return Err("DEEPSEEK_CHAT_ONLY_PROFILE_UNAVAILABLE".into())
        }
        Ok(meta)
            if meta.len() == bytes.len() as u64
                && fs::read(path).ok().as_deref() == Some(bytes) =>
        {
            return Ok(())
        }
        Ok(_) => return Err("DEEPSEEK_CHAT_ONLY_PROFILE_UNAVAILABLE".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err("DEEPSEEK_CHAT_ONLY_PROFILE_UNAVAILABLE".into()),
    }
    crate::store::atomic_file::write_without_backup(path, bytes)
        .map_err(|_| "DEEPSEEK_CHAT_ONLY_PROFILE_UNAVAILABLE".into())
}

fn file_hash(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|_| "DEEPSEEK_CHAT_ONLY_PROFILE_UNAVAILABLE")?;
    let mut sha = Sha256::new();
    io::copy(&mut file, &mut sha).map_err(|_| "DEEPSEEK_CHAT_ONLY_PROFILE_UNAVAILABLE")?;
    Ok(format!("{:x}", sha.finalize()))
}

fn check_profiles(home: &Path) -> Result<(), String> {
    const BAD: &str = "DEEPSEEK_CHAT_ONLY_PROFILE_CHANGED";
    for entry in [
        "cordis.patch.yml",
        "node_modules",
        "compatibility.json",
        ".dsh-module-fallback",
        ".env",
    ] {
        match fs::symlink_metadata(home.join(entry)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(BAD.into()),
        }
    }
    let profiles = home.join("profiles");
    let profiles_meta = match fs::symlink_metadata(&profiles) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        value => value.map_err(|_| BAD)?,
    };
    if !profiles_meta.is_dir()
        || crate::session_service::runtime::personal_chat_scope::is_reparse_point(&profiles_meta)
    {
        return Err(BAD.into());
    }
    let mut entries = fs::read_dir(profiles).map_err(|_| BAD)?;
    let Some(entry) = entries.next().transpose().map_err(|_| BAD)? else {
        return Ok(());
    };
    if entry.file_name() != "acp" || entries.next().is_some() {
        return Err(BAD.into());
    }
    let profile = entry.path();
    let profile_meta = fs::symlink_metadata(&profile).map_err(|_| BAD)?;
    if !profile_meta.is_dir()
        || crate::session_service::runtime::personal_chat_scope::is_reparse_point(&profile_meta)
    {
        return Err(BAD.into());
    }
    let actual = fs::read_dir(&profile)
        .map_err(|_| BAD)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| BAD)?;
    if actual.len() != PROFILE_FILES.len() {
        return Err(BAD.into());
    }
    for (file, sha) in PROFILE_FILES {
        let path = profile.join(file);
        let meta = fs::symlink_metadata(&path).map_err(|_| BAD)?;
        if !meta.is_file()
            || crate::session_service::runtime::personal_chat_scope::is_reparse_point(&meta)
            || meta.len() > 32_768
            || file_hash(&path)? != *sha
        {
            return Err(BAD.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_cache_is_not_reused_and_cleanup_keeps_session_data() {
        let fixture = format!(
            "test-chat-only-launch-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        );
        let runtime = LaunchDirectory::new(&std::env::temp_dir(), &fixture).unwrap();
        let persistent = directory(&runtime.0, "dsh-home").unwrap();
        let legacy_user = directory(&runtime.0, "user").unwrap();
        fs::write(legacy_user.join("existing-cache"), b"old cache").unwrap();
        fs::write(persistent.join("session"), b"conversation history").unwrap();

        let first = LaunchDirectory::new(&runtime.0, "first").unwrap();
        let first_path = first.0.clone();
        fs::write(first_path.join("native-cache"), b"generated cache").unwrap();
        let second = LaunchDirectory::new(&runtime.0, "second").unwrap();
        assert_eq!(fs::read_dir(&second.0).unwrap().count(), 0);

        drop(first);
        assert!(!first_path.exists());
        assert!(second.0.is_dir());
        assert!(legacy_user.join("existing-cache").is_file());
        assert_eq!(
            fs::read(persistent.join("session")).unwrap(),
            b"conversation history"
        );
    }

    #[test]
    fn startup_accepts_only_the_full_matching_readiness_line() {
        let line = format!(
            "HIMIND_DSH_CHAT_ONLY_READY 1 {} {}",
            "a".repeat(64),
            policy_hash()
        );
        let accepted = std::cell::Cell::new(0);
        let input = format!("native diagnostics\n{line} extra\n{line}\r\n{line}\n");
        watch_ready(io::Cursor::new(input), line.clone(), || {
            accepted.set(accepted.get() + 1)
        });
        assert_eq!(accepted.get(), 1);
        let oversized = format!("{}\n{line}\n", "x".repeat(8192));
        watch_ready(io::Cursor::new(oversized), line, || {
            panic!("overlong status admitted")
        });
    }
}
