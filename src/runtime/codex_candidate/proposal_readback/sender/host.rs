//! Source attestation is constructed by host discovery, never business JSON.
//! This is the native source half of the launcher. Durable attempt allocation
//! and the production send/recovery entry points must still qualify its use.
use super::{catalog, policy};
use crate::runtime::{codex, owned_tree::OwnedTree, process};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const REJECTED: &str = "CODEX_PROPOSAL_NATIVE_SOURCE_REJECTED";
const CANCELED: &str = "CODEX_PROPOSAL_NATIVE_PROBE_CANCELED";
const DEADLINE: &str = "CODEX_PROPOSAL_NATIVE_PROBE_DEADLINE";
const STOP: &str = "CODEX_PROPOSAL_NATIVE_PROBE_STOP_FAILED";
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_VERSION: usize = 256;
const MAX_CATALOG: usize = 2 * 1024 * 1024;

mod launch;
pub(in crate::runtime::codex_candidate) use launch::HostLaunch;

/// Serializable only for sanitized evidence; there is no deserializing or
/// public-field constructor that could turn stored metadata into authority.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub(super) struct NativeProvenance {
    contract: &'static str,
    executable: PathBuf,
    executable_sha256: String,
    companion: PathBuf,
    companion_sha256: String,
    bundled_sha256: String,
    model: String,
    catalog_sha256: String,
}

struct PinnedInstallation {
    executable: PathBuf,
    executable_sha256: String,
    companion: PathBuf,
    companion_sha256: String,
    _pins: Vec<File>,
}

impl PinnedInstallation {
    fn capture(executable: &Path) -> Result<Self, &'static str> {
        if !executable.is_absolute()
            || !executable
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("codex.exe"))
        {
            return Err(REJECTED);
        }
        let companion = executable
            .parent()
            .ok_or(REJECTED)?
            .join("codex-code-mode-host.exe");
        // Literal local-disk ordinary paths only; hold the complete directory
        // chain before reading either image or starting the fixed executable.
        let mut pins = policy::pin_catalog(executable).ok_or(REJECTED)?;
        pins.extend(policy::pin_catalog(&companion).ok_or(REJECTED)?);
        let executable_sha256 = image_hash(executable)?;
        let companion_sha256 = image_hash(&companion)?;
        Ok(Self {
            executable: executable.to_owned(),
            executable_sha256,
            companion,
            companion_sha256,
            _pins: pins,
        })
    }

    fn repin(&self) -> Result<Vec<File>, &'static str> {
        let mut pins = policy::pin_catalog(&self.executable).ok_or(REJECTED)?;
        pins.extend(policy::pin_catalog(&self.companion).ok_or(REJECTED)?);
        if image_hash(&self.executable)? != self.executable_sha256
            || image_hash(&self.companion)? != self.companion_sha256
        {
            return Err(REJECTED);
        }
        Ok(pins)
    }
}

/// Keeps source images pinned while deriving any model catalog. This uses the
/// native home/auth owner in place: no credential reads, copies or new home.
pub(super) struct NativeSource {
    installation: PinnedInstallation,
    version: String,
    bundled: Vec<u8>,
}

impl NativeSource {
    pub(super) fn discover(
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        if canceled()? {
            return Err(CANCELED.into());
        }
        if !quarantined_installations()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
        {
            return Err(STOP.into());
        }
        // Selection (including its version probe) is discovery, not proof.
        // Derive attestation only from the fixed, pinned installation below.
        let (selected, _) = codex::resolve_codex_executable_with_cancel(canceled)?;
        Self::from_executable(Path::new(&selected), canceled)
    }

    fn from_executable(
        executable: &Path,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        if !quarantined_installations()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
        {
            return Err(STOP.into());
        }
        let installation = PinnedInstallation::capture(executable)?;
        Self::from_pinned(installation, canceled)
    }

    fn recover_source(
        executable: &Path,
        proof: &serde_json::Value,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let installation = PinnedInstallation::capture(executable)?;
        if proof["contract"] != "codex_proposal_native_source.v1"
            || proof["executable"] != serde_json::to_value(&installation.executable)?
            || proof["companion"] != serde_json::to_value(&installation.companion)?
            || proof["executable_sha256"].as_str() != Some(installation.executable_sha256.as_str())
            || proof["companion_sha256"].as_str() != Some(installation.companion_sha256.as_str())
        {
            return Err(REJECTED.into());
        }
        Self::from_pinned(installation, canceled)
    }

    fn from_pinned(
        installation: PinnedInstallation,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::from_pinned_with_probe(installation, |command, limit| {
            bounded_probe(command, canceled, PROBE_TIMEOUT, limit)
        })
    }

    fn from_pinned_with_probe(
        installation: PinnedInstallation,
        mut probe: impl FnMut(&mut Command, usize) -> Result<Vec<u8>, Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        if !quarantined_installations()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
        {
            return Err(STOP.into());
        }
        // Discovery's version preceded these pins and cannot qualify this
        // installation. Probe this same fixed image again before any catalog
        // or configuration command, keeping both images pinned throughout.
        let result = (|| {
            let directory = installation.executable.parent().ok_or(REJECTED)?;
            let mut command = process::hidden_command(&installation.executable);
            command.current_dir(directory).arg("--version");
            let version = parse_native_version(&probe(&mut command, MAX_VERSION)?)?;
            let mut command = process::hidden_command(&installation.executable);
            command
                .current_dir(directory)
                .args(["debug", "models", "--bundled"]);
            let bundled = probe(&mut command, MAX_CATALOG)?;
            Ok((version, bundled))
        })();
        Self::from_probe_result(installation, result)
    }

    fn from_probe_result(
        installation: PinnedInstallation,
        result: Result<(String, Vec<u8>), Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let (version, bundled) = match result {
            Ok(values) => values,
            Err(error) => {
                if error.to_string() == STOP {
                    // An unproven shutdown cannot release the native image
                    // pins. Retain them for this host's lifetime and refuse
                    // further launches instead of racing an updater/retry.
                    quarantined_installations()
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(installation);
                }
                return Err(error);
            }
        };
        Ok(Self {
            installation,
            version,
            bundled,
        })
    }

    fn probe_config(
        self,
        workspace: &Path,
        overrides: &[String],
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<(Self, crate::runtime::codex_candidate::ProbedConfig), Box<dyn Error>> {
        let result = crate::runtime::codex_candidate::probe_config(
            self.installation.executable.as_os_str(),
            workspace,
            overrides,
            canceled,
        );
        self.finish_config_probe(result)
    }

    fn disabled_features(
        self,
        canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    ) -> Result<(Self, std::collections::BTreeSet<String>), Box<dyn Error>> {
        let mut command = process::hidden_command(&self.installation.executable);
        command
            .current_dir(self.installation.executable.parent().ok_or(REJECTED)?)
            .args(["features", "list"]);
        let bytes = match bounded_probe(&mut command, canceled, PROBE_TIMEOUT, MAX_CATALOG) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.to_string() == STOP {
                    quarantined_installations()
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(self.installation);
                }
                return Err(error);
            }
        };
        let inventory = std::str::from_utf8(&bytes).map_err(|_| REJECTED)?;
        if !inventory
            .lines()
            .any(|line| line.split_whitespace().next() == Some("code_mode_host"))
        {
            return Err(REJECTED.into());
        }
        let disabled = crate::runtime::codex_candidate::disabled_features(inventory)?;
        Ok((self, disabled))
    }

    fn finish_config_probe(
        self,
        result: Result<crate::runtime::codex_candidate::ProbedConfig, Box<dyn Error>>,
    ) -> Result<(Self, crate::runtime::codex_candidate::ProbedConfig), Box<dyn Error>> {
        match result {
            Ok(config) => Ok((self, config)),
            Err(error) => {
                if error.to_string() == crate::runtime::codex_candidate::CONFIG_PROBE_STOP_FAILED {
                    quarantined_installations()
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(self.installation);
                }
                Err(error)
            }
        }
    }

    pub(super) fn project(&self, model: &str) -> Result<NativeCatalog<'_>, &'static str> {
        let bytes = catalog::project(&self.bundled, model)?;
        let provenance = NativeProvenance {
            contract: "codex_proposal_native_source.v1",
            executable: self.installation.executable.clone(),
            executable_sha256: self.installation.executable_sha256.clone(),
            companion: self.installation.companion.clone(),
            companion_sha256: self.installation.companion_sha256.clone(),
            bundled_sha256: digest(&self.bundled),
            model: model.to_owned(),
            catalog_sha256: digest(&bytes),
        };
        Ok(NativeCatalog {
            source: self,
            bytes,
            provenance,
        })
    }
}

fn quarantined_installations() -> &'static std::sync::Mutex<Vec<PinnedInstallation>> {
    static PINS: std::sync::OnceLock<std::sync::Mutex<Vec<PinnedInstallation>>> =
        std::sync::OnceLock::new();
    PINS.get_or_init(Default::default)
}

/// Borrowing the source retains its pins; possession alone grants no ability
/// to deliver a turn, create a workspace or apply a proposal.
pub(super) struct NativeCatalog<'a> {
    source: &'a NativeSource,
    bytes: Vec<u8>,
    provenance: NativeProvenance,
}

impl NativeCatalog<'_> {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(super) fn version(&self) -> &str {
        &self.source.version
    }

    pub(super) fn catalog_sha256(&self) -> &str {
        &self.provenance.catalog_sha256
    }

    pub(super) fn provenance(&self) -> NativeProvenance {
        self.provenance.clone()
    }

    pub(super) fn pin_command(
        &self,
        command: &Command,
        model: &str,
    ) -> Result<Vec<File>, &'static str> {
        if Path::new(command.get_program()) != self.provenance.executable
            || model != self.provenance.model
        {
            return Err(REJECTED);
        }
        self.source.installation.repin()
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn parse_native_version(bytes: &[u8]) -> Result<String, &'static str> {
    if bytes.len() > MAX_VERSION {
        return Err(REJECTED);
    }
    let raw = std::str::from_utf8(bytes).map_err(|_| REJECTED)?;
    let output = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    let version = output.strip_prefix("codex-cli ").ok_or(REJECTED)?;
    let version = semver::Version::parse(version).map_err(|_| REJECTED)?;
    // Match the resolver's compatibility floor, but only after pinning the
    // selected image and parsing its own single-line native CLI identity.
    if cfg!(windows) && version.major == 0 && version.minor < 167 {
        return Err(REJECTED);
    }
    Ok(output.to_owned())
}

fn image_hash(path: &Path) -> Result<String, &'static str> {
    let mut file = File::open(path).map_err(|_| REJECTED)?;
    if file.metadata().map_err(|_| REJECTED)?.len() > 512 * 1024 * 1024 {
        return Err(REJECTED);
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let size = file.read(&mut buffer).map_err(|_| REJECTED)?;
        if size == 0 {
            break;
        }
        hasher.update(&buffer[..size]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// No model inference or thread creation. Stop/reap the owned tree and join
/// its reader before returning; an unproven shutdown returns STOP so discovery
/// retains its image pins and refuses further launches. Raw diagnostics never
/// propagate or persist.
fn bounded_probe(
    command: &mut Command,
    canceled: &dyn Fn() -> Result<bool, Box<dyn Error>>,
    timeout: Duration,
    limit: usize,
) -> Result<Vec<u8>, Box<dyn Error>> {
    if canceled()? {
        return Err(CANCELED.into());
    }
    if timeout.is_zero() || limit == 0 || limit > MAX_CATALOG {
        return Err(REJECTED.into());
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::remove_himind_secret_environment(command);
    let (mut child, tree) = OwnedTree::spawn(command).map_err(|_| REJECTED)?;
    let mut reader = None;
    let result = (|| -> Result<Vec<u8>, Box<dyn Error>> {
        let pipe = child.stdout.take().ok_or(REJECTED)?;
        let (tx, rx) = mpsc::sync_channel(1);
        reader = Some(
            std::thread::Builder::new()
                .name("codex-bundled-models".into())
                .spawn(move || {
                    let mut bytes = Vec::new();
                    let result = pipe
                        .take(limit as u64 + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|_| REJECTED)
                        .and_then(|_| (bytes.len() <= limit).then_some(bytes).ok_or(REJECTED));
                    let _ = tx.send(result);
                })
                .map_err(|_| REJECTED)?,
        );
        let started = Instant::now();
        let mut payload = None;
        loop {
            if canceled()? {
                return Err(CANCELED.into());
            }
            if started.elapsed() >= timeout {
                return Err(DEADLINE.into());
            }
            if payload.is_none() {
                match rx.try_recv() {
                    Ok(bytes) => payload = Some(bytes?),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => return Err(REJECTED.into()),
                }
            }
            match child.try_wait().map_err(|_| REJECTED)? {
                Some(status) if !status.success() => return Err(REJECTED.into()),
                // The root exit signal can precede Job accounting convergence.
                // Wait within the same deadline, never mistake it for proof of
                // an empty tree or retry the native command.
                Some(_)
                    if payload.is_some()
                        && !tree.has_active_processes().map_err(|_| REJECTED)? =>
                {
                    return payload.take().ok_or_else(|| REJECTED.into());
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    tree.terminate(&mut child).map_err(|_| STOP)?;
    let stopped = Instant::now();
    while tree.has_active_processes().map_err(|_| STOP)? {
        if stopped.elapsed() >= Duration::from_secs(2) {
            return Err(STOP.into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if let Some(reader) = reader {
        reader.join().map_err(|_| REJECTED)?;
    }
    result
}

#[cfg(test)]
mod tests;
