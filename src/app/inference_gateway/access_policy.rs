//! Explicit, default-off legacy grants. Never restore an old grant from backup.
use super::{gateway_config_path, GatewayBinding};
use crate::store::{ai_registry, atomic_file};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;

const CONFIG_LIMIT: u64 = 128 * 1024;
const MAX_GRANTS: usize = 64;
fn schema_version() -> u32 {
    1
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GatewayConfig {
    #[serde(default = "schema_version")]
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    legacy_tokenless_bindings: BTreeMap<String, String>,
}

pub(crate) struct Snapshot {
    pub(crate) revision: String,
    config: GatewayConfig,
}

fn error(code: &str) -> String {
    format!("网关安全设置不可用，未更改设置，请检查文件或恢复已确认的安全配置（{code}）。")
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_client(client: &str) -> bool {
    !client.is_empty()
        && client.len() <= 64
        && client
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn read_locked(path: &Path) -> Result<Snapshot, String> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A dangling link or a primary created since open failed is not
            // an absent first-use configuration.
            match fs::symlink_metadata(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(error("gateway_policy_primary_uncertain")),
            }
            // A missing primary with an older backup is uncertain state, not
            // first use. Restoring a backup could resurrect a revoked grant.
            match fs::symlink_metadata(atomic_file::backup_path(path)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Snapshot {
                        revision: "missing".into(),
                        config: GatewayConfig {
                            schema_version: 1,
                            ..Default::default()
                        },
                    })
                }
                _ => return Err(error("gateway_policy_primary_missing")),
            }
        }
        Err(_) => return Err(error("gateway_policy_read_failed")),
    };
    if !file
        .metadata()
        .map_err(|_| error("gateway_policy_metadata_failed"))?
        .is_file()
    {
        return Err(error("gateway_policy_not_file"));
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error("gateway_policy_read_failed"))?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(error("gateway_policy_too_large"));
    }
    let config: GatewayConfig =
        serde_json::from_slice(&bytes).map_err(|_| error("gateway_policy_invalid_snapshot"))?;
    if config.schema_version != 1
        || config.port == Some(0)
        || config.legacy_tokenless_bindings.len() > MAX_GRANTS
        || config
            .legacy_tokenless_bindings
            .iter()
            .any(|(client, value)| !valid_client(client) || !valid_digest(value))
    {
        return Err(error("gateway_policy_unsupported_snapshot"));
    }
    Ok(Snapshot {
        revision: digest(&bytes),
        config,
    })
}

pub(crate) fn read(state_path: &Path) -> Result<Snapshot, String> {
    let _registry =
        ai_registry::lock().map_err(|_| error("gateway_policy_registry_unavailable"))?;
    let path = gateway_config_path(state_path);
    let _file = atomic_file::lock(&path).map_err(|_| error("gateway_policy_lock_unavailable"))?;
    read_locked(&path)
}

impl Snapshot {
    pub(crate) fn port(&self) -> Option<u16> {
        self.config.port
    }

    pub(crate) fn has_legacy_grant(&self, client: &str) -> bool {
        self.config.legacy_tokenless_bindings.contains_key(client)
    }

    pub(crate) fn legacy_clients(&self) -> Vec<String> {
        self.config
            .legacy_tokenless_bindings
            .keys()
            .cloned()
            .collect()
    }

    pub(crate) fn apply(&self, bindings: &mut [GatewayBinding]) {
        let scopes = bindings
            .iter()
            .map(|binding| binding.client.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter_map(|client| scope(bindings, &client).map(|scope| (client, scope)))
            .collect::<BTreeMap<_, _>>();
        for binding in bindings {
            binding.allow_legacy_tokenless = self
                .config
                .legacy_tokenless_bindings
                .get(&binding.client)
                .zip(scopes.get(&binding.client))
                .is_some_and(|(grant, current)| grant == current);
        }
    }
}

/// Bind a grant to the exact current token and route set. Health-based reordering
/// does not change it; re-enrollment, new aliases, endpoints or routes do.
pub(crate) fn scope(bindings: &[GatewayBinding], client: &str) -> Option<String> {
    let mut rows = bindings
        .iter()
        .filter(|binding| binding.client == client)
        .map(|binding| {
            serde_json::json!([
                &binding.client,
                digest(binding.token.as_bytes()),
                &binding.profile_id,
                &binding.entry_protocol,
                &binding.exposed_model,
                &binding.models,
                &binding.default_model,
                &binding.upstream_model,
                binding.is_default,
                &binding.service,
                &binding.protocol,
                &binding.base_url
            ])
            .to_string()
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    rows.sort();
    Some(digest(serde_json::to_string(&rows).ok()?.as_bytes()))
}

fn write_locked(path: &Path, config: &GatewayConfig) -> Result<(), String> {
    let bytes =
        serde_json::to_vec_pretty(config).map_err(|_| error("gateway_policy_serialize_failed"))?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(error("gateway_policy_too_large"));
    }
    atomic_file::atomic_write(path, &bytes).map_err(|_| error("gateway_policy_write_failed"))
}

pub(super) fn set_port(state_path: &Path, port: u16) -> Result<(), String> {
    if port == 0 {
        return Err("端口必须在 1-65535 之间。".into());
    }
    let _registry =
        ai_registry::lock().map_err(|_| error("gateway_policy_registry_unavailable"))?;
    let path = gateway_config_path(state_path);
    let _file = atomic_file::lock(&path).map_err(|_| error("gateway_policy_lock_unavailable"))?;
    let mut current = read_locked(&path)?;
    current.config.port = Some(port);
    write_locked(&path, &current.config)
}

pub(crate) fn set_legacy_scope(
    state_path: &Path,
    client: &str,
    grant: Option<&str>,
    expected_revision: &str,
) -> Result<(), String> {
    if !valid_client(client) || grant.is_some_and(|value| !valid_digest(value)) {
        return Err(error("gateway_policy_invalid_input"));
    }
    let _registry =
        ai_registry::lock().map_err(|_| error("gateway_policy_registry_unavailable"))?;
    let path = gateway_config_path(state_path);
    let _file = atomic_file::lock(&path).map_err(|_| error("gateway_policy_lock_unavailable"))?;
    let mut current = read_locked(&path)?;
    if current.revision != expected_revision {
        return Err(error("gateway_policy_revision_conflict"));
    }
    if let Some(grant) = grant {
        if !current
            .config
            .legacy_tokenless_bindings
            .contains_key(client)
            && current.config.legacy_tokenless_bindings.len() >= MAX_GRANTS
        {
            return Err(error("gateway_policy_grant_limit"));
        }
        current
            .config
            .legacy_tokenless_bindings
            .insert(client.into(), grant.into());
    } else {
        current.config.legacy_tokenless_bindings.remove(client);
    }
    write_locked(&path, &current.config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Fixture(
        PathBuf,
        Option<std::ffi::OsString>,
        std::sync::MutexGuard<'static, ()>,
    );
    impl Fixture {
        fn new() -> Self {
            let guard = crate::store::paths::test_env_lock();
            let dir = std::env::temp_dir().join(format!(
                "gateway-policy-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&dir).unwrap();
            let prior = std::env::var_os("HIMIND_AGENT_HOME");
            std::env::set_var("HIMIND_AGENT_HOME", dir.join("agent"));
            Self(dir, prior, guard)
        }
        fn state(&self) -> PathBuf {
            self.0.join("state.json")
        }
        fn path(&self) -> PathBuf {
            gateway_config_path(&self.state())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(prior) = &self.1 {
                std::env::set_var("HIMIND_AGENT_HOME", prior);
            } else {
                std::env::remove_var("HIMIND_AGENT_HOME");
            }
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    const GRANT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn old_port_only_and_missing_policy_default_to_no_grants() {
        let f = Fixture::new();
        let missing = read(&f.state()).unwrap();
        assert_eq!(missing.revision, "missing");
        assert!(missing.config.legacy_tokenless_bindings.is_empty());
        fs::write(f.path(), br#"{"port":18150}"#).unwrap();
        let old = read(&f.state()).unwrap();
        assert_eq!(old.port(), Some(18150));
        assert!(old.config.legacy_tokenless_bindings.is_empty());
        set_legacy_scope(&f.state(), "codex", Some(GRANT), &old.revision).unwrap();
        set_port(&f.state(), 19250).unwrap();
        let current = read(&f.state()).unwrap();
        assert_eq!(current.port(), Some(19250));
        assert_eq!(current.config.legacy_tokenless_bindings["codex"], GRANT);
        // The previous binary's shape ignores additional policy fields.
        #[derive(Deserialize)]
        struct OldConfig {
            port: Option<u16>,
        }
        assert_eq!(
            serde_json::from_slice::<OldConfig>(&fs::read(f.path()).unwrap())
                .unwrap()
                .port,
            Some(19250)
        );
    }

    #[test]
    fn stale_policy_revision_never_loses_another_clients_update() {
        let f = Fixture::new();
        let revision = read(&f.state()).unwrap().revision;
        set_legacy_scope(&f.state(), "codex", Some(GRANT), &revision).unwrap();
        let bytes = fs::read(f.path()).unwrap();
        assert!(
            set_legacy_scope(&f.state(), "claude", Some(GRANT), &revision)
                .unwrap_err()
                .contains("revision_conflict")
        );
        assert_eq!(fs::read(f.path()).unwrap(), bytes);
        let revision = read(&f.state()).unwrap().revision;
        set_legacy_scope(&f.state(), "claude", Some(GRANT), &revision).unwrap();
        let current = read(&f.state()).unwrap();
        assert_eq!(current.config.legacy_tokenless_bindings.len(), 2);
    }

    #[test]
    fn corrupt_future_directory_and_missing_primary_never_restore_a_grant_or_overwrite() {
        for content in [
            "private-invalid-policy",
            r#"{"port":18150,"schema_version":2}"#,
            r#"{"port":18150,"future":true}"#,
            r#"{"legacy_tokenless_bindings":{"codex":"bad-private-grant"}}"#,
        ] {
            let f = Fixture::new();
            fs::write(f.path(), content).unwrap();
            fs::write(
                atomic_file::backup_path(&f.path()),
                format!(r#"{{"port":18150,"legacy_tokenless_bindings":{{"codex":"{GRANT}"}}}}"#),
            )
            .unwrap();
            assert!(read(&f.state()).is_err());
            assert!(set_port(&f.state(), 19250).is_err());
            assert!(set_legacy_scope(&f.state(), "codex", None, "missing").is_err());
            assert_eq!(fs::read_to_string(f.path()).unwrap(), content);
        }
        let f = Fixture::new();
        fs::create_dir(f.path()).unwrap();
        assert!(read(&f.state()).is_err());
        assert!(set_port(&f.state(), 19250).is_err());
        assert!(f.path().is_dir());
        drop(f);
        let f = Fixture::new();
        fs::write(atomic_file::backup_path(&f.path()), b"{}").unwrap();
        assert!(read(&f.state()).err().unwrap().contains("primary_missing"));
        assert!(!f.path().exists());
    }

    #[test]
    fn policy_input_and_file_size_limits_are_fail_closed() {
        let f = Fixture::new();
        assert!(set_legacy_scope(&f.state(), "../codex", Some(GRANT), "missing").is_err());
        assert!(set_legacy_scope(&f.state(), "codex", Some("bad"), "missing").is_err());
        assert!(!f.path().exists());
        fs::write(f.path(), vec![b' '; CONFIG_LIMIT as usize + 1]).unwrap();
        assert!(read(&f.state()).is_err());
        assert!(set_port(&f.state(), 19250).is_err());
        assert_eq!(fs::metadata(f.path()).unwrap().len(), CONFIG_LIMIT + 1);
    }

    #[cfg(windows)]
    #[test]
    fn real_sharing_violation_never_downgrades_or_overwrites_policy() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = Fixture::new();
        set_legacy_scope(&f.state(), "codex", Some(GRANT), "missing").unwrap();
        let before = fs::read(f.path()).unwrap();
        let revision = read(&f.state()).unwrap().revision;
        {
            let _exclusive = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(f.path())
                .unwrap();
            let message = read(&f.state()).err().unwrap();
            assert!(!message.contains(GRANT));
            assert!(set_port(&f.state(), 19250).is_err());
        }
        {
            let _deny_replace = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(f.path())
                .unwrap();
            assert!(set_legacy_scope(&f.state(), "codex", None, &revision).is_err());
        }
        assert_eq!(fs::read(f.path()).unwrap(), before);
    }

    #[test]
    fn policy_process_cas_helper() {
        let Some(root) = std::env::var_os("HIMIND_POLICY_CAS_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let client = std::env::var("HIMIND_POLICY_CAS_CLIENT").unwrap();
        let revision = read(&root.join("state.json")).unwrap().revision;
        fs::write(root.join(format!("ready-{client}")), &revision).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !root.join("start").is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "parent did not release CAS barrier"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let result = set_legacy_scope(&root.join("state.json"), &client, Some(GRANT), &revision);
        let outcome = match result {
            Ok(()) => "updated",
            Err(error) => {
                assert!(error.contains("revision_conflict"), "{error}");
                "conflict"
            }
        };
        fs::write(root.join(format!("result-{client}")), outcome).unwrap();
    }

    #[test]
    fn two_real_processes_compete_on_one_revision_then_refresh_without_losing_grants() {
        let f = Fixture::new();
        let mut children = ["codex", "opencode"].map(|client| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::inference_gateway::access_policy::tests::policy_process_cas_helper",
                    "--test-threads=1",
                ])
                .env("HIMIND_AGENT_HOME", f.0.join("agent"))
                .env("HIMIND_POLICY_CAS_ROOT", &f.0)
                .env("HIMIND_POLICY_CAS_CLIENT", client)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !["codex", "opencode"]
            .iter()
            .all(|client| f.0.join(format!("ready-{client}")).is_file())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "CAS children did not reach barrier"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        for client in ["codex", "opencode"] {
            assert_eq!(
                fs::read_to_string(f.0.join(format!("ready-{client}"))).unwrap(),
                "missing"
            );
        }
        fs::write(f.0.join("start"), b"go").unwrap();
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let outcomes = ["codex", "opencode"]
            .map(|client| fs::read_to_string(f.0.join(format!("result-{client}"))).unwrap());
        assert_eq!(
            outcomes.iter().filter(|s| s.as_str() == "updated").count(),
            1
        );
        assert_eq!(
            outcomes.iter().filter(|s| s.as_str() == "conflict").count(),
            1
        );
        assert_eq!(
            read(&f.state())
                .unwrap()
                .config
                .legacy_tokenless_bindings
                .len(),
            1
        );
        let loser = if outcomes[0] == "conflict" {
            "codex"
        } else {
            "opencode"
        };
        set_legacy_scope(
            &f.state(),
            loser,
            Some(GRANT),
            &read(&f.state()).unwrap().revision,
        )
        .unwrap();
        let snapshot = read(&f.state()).unwrap();
        assert_eq!(snapshot.config.legacy_tokenless_bindings.len(), 2);
        assert_eq!(snapshot.config.legacy_tokenless_bindings["codex"], GRANT);
        assert_eq!(snapshot.config.legacy_tokenless_bindings["opencode"], GRANT);
    }
}
