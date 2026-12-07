use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LEASE_SECONDS: u64 = 3_600;
const MAX_LEASE_SECONDS: u64 = 86_400;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceLease {
    pub schema_version: String,
    pub lease_id: String,
    pub workspace_root: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub target_id: String,
    pub mode: String,
    pub owner_client: String,
    #[serde(default)]
    pub owner_session: String,
    pub created_at_unix: u64,
    pub heartbeat_at_unix: u64,
    pub expires_at_unix: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub runtime_managed: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub(crate) fn acquire(input: &Value) -> Result<Value, Box<dyn Error>> {
    acquire_inner(input, false).map(|(value, _)| value)
}

fn acquire_inner(
    input: &Value,
    runtime_managed: bool,
) -> Result<(Value, Option<fs::File>), Box<dyn Error>> {
    let workspace = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("workspace lease requires workspace_root")?;
    let workspace = PathBuf::from(workspace).canonicalize()?;
    let owner_client = input
        .get("owner_client")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("workspace lease requires owner_client")?;
    let owner_session = input
        .get("owner_session")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mode = input
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("write")
        .trim()
        .to_ascii_lowercase();
    if !matches!(mode.as_str(), "read" | "write") {
        return Err("workspace lease mode must be read or write".into());
    }
    let ttl = input
        .get("ttl_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_LEASE_SECONDS)
        .clamp(60, MAX_LEASE_SECONDS);
    let now = unix_now();
    let path = lease_path();
    let _lock = crate::store::atomic_file::lock(&path)?;
    let mut leases = load_leases(&path)?;
    // Revocation/expiry removes execution authority immediately, but an owned
    // process may still be draining. Its live OS lock keeps the write fence.
    leases.retain(|lease| lease_blocks_writer(lease, now));

    for existing in &leases {
        if existing.mode != "write" || existing.workspace_root != display_path(&workspace) {
            continue;
        }
        if existing.runtime_managed {
            return Err(format!(
                "workspace runtime owner has not drained: {}",
                existing.lease_id
            )
            .into());
        }
        if existing.owner_client == owner_client && existing.owner_session == owner_session {
            if !runtime_managed && existing.mode == mode {
                return Ok((json!({"ok": true, "lease": existing}), None));
            }
            continue;
        }
        if mode == "write" {
            return Err(format!(
                "workspace is already leased for write by {}: {}",
                existing.owner_client, existing.lease_id
            )
            .into());
        }
        return Err(format!(
            "workspace has an active write lease; read lease is allowed only through the owner session: {}",
            existing.lease_id
        )
        .into());
    }

    let lease_id = format!(
        "lease_{:x}",
        Sha256::digest(
            format!(
                "{}:{}:{}:{}",
                workspace.to_string_lossy(),
                owner_client,
                owner_session,
                now
            )
            .as_bytes()
        )
    );
    let lease = WorkspaceLease {
        schema_version: "workspace_lease.v1".to_string(),
        lease_id: lease_id.clone(),
        workspace_root: display_path(&workspace),
        project_id: input
            .get("project_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        target_id: input
            .get("target_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        mode,
        owner_client: owner_client.to_string(),
        owner_session: owner_session.to_string(),
        created_at_unix: now,
        heartbeat_at_unix: now,
        expires_at_unix: now.saturating_add(ttl),
        runtime_managed,
    };
    let lifetime_lock = if runtime_managed {
        let lock_path = runtime_lock_path(&lease_id);
        fs::create_dir_all(lock_path.parent().ok_or("missing lease lock parent")?)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        if !file.try_lock_exclusive()? {
            return Err("runtime lease is already held by another invocation".into());
        }
        Some(file)
    } else {
        None
    };
    leases.push(lease.clone());
    persist_leases(&path, &leases)?;
    Ok((
        json!({
            "ok": true,
            "lease": lease,
        }),
        lifetime_lock,
    ))
}

/// The host holds an OS lock for the entire invocation. Process termination
/// releases it even when destructors cannot run, so a dead run cannot reserve
/// a workspace until its TTL expires.
pub(crate) struct RuntimeLeaseGuard {
    lease: WorkspaceLease,
    _lifetime_lock: fs::File,
}

impl RuntimeLeaseGuard {
    pub(crate) fn acquire(
        workspace: &Path,
        session: &str,
        ttl: u64,
    ) -> Result<Self, Box<dyn Error>> {
        Self::acquire_for_target(workspace, session, "", ttl)
    }

    pub(crate) fn acquire_for_target(
        workspace: &Path,
        session: &str,
        target: &str,
        ttl: u64,
    ) -> Result<Self, Box<dyn Error>> {
        Self::acquire_for_scope(workspace, session, "", target, ttl)
    }

    pub(crate) fn acquire_for_scope(
        workspace: &Path,
        session: &str,
        project: &str,
        target: &str,
        ttl: u64,
    ) -> Result<Self, Box<dyn Error>> {
        let (value, lock) = acquire_inner(
            &json!({"workspace_root": workspace,
            "owner_client": "himind-runtime", "owner_session": session,
            "project_id":project, "target_id":target,
            "mode": "write", "ttl_seconds": ttl.saturating_add(60)}),
            true,
        )?;
        Ok(Self {
            lease: serde_json::from_value(value["lease"].clone())?,
            _lifetime_lock: lock.ok_or("runtime lease requires a lifetime lock")?,
        })
    }

    pub(crate) fn configure_child(&self, command: &mut std::process::Command) {
        command.env("HIMIND_RUNTIME_WORKSPACE_LEASE", &self.lease.lease_id);
        command.env("HIMIND_RUNTIME_LEASE_WORKSPACE", &self.lease.workspace_root);
    }

    pub(crate) fn lease_id(&self) -> &str {
        &self.lease.lease_id
    }
}

impl Drop for RuntimeLeaseGuard {
    fn drop(&mut self) {
        if let Err(error) = release(&json!({"lease_id": self.lease.lease_id})) {
            eprintln!("runtime lease cleanup deferred: {error}");
        }
    }
}

fn runtime_lock_path(id: &str) -> PathBuf {
    lease_path()
        .with_file_name("runtime-lease-locks")
        .join(format!("{id}.lock"))
}

fn lease_is_active(lease: &WorkspaceLease, now: u64) -> Result<bool, Box<dyn Error>> {
    if lease.expires_at_unix <= now {
        return Ok(false);
    }
    if !lease.runtime_managed {
        return Ok(true);
    }
    runtime_owner_is_live(lease)
}

fn runtime_owner_is_live(lease: &WorkspaceLease) -> Result<bool, Box<dyn Error>> {
    // Missing or unlocked means the owner has exited. Other IO errors remain
    // conservative: never clear a potentially live owner due to an ACL error.
    match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(runtime_lock_path(&lease.lease_id))
    {
        Ok(file) => Ok(!file.try_lock_exclusive()?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn lease_blocks_writer(lease: &WorkspaceLease, now: u64) -> bool {
    if lease.runtime_managed {
        // An unknown lock state withholds authority but cannot establish that
        // the previous writer exited. Keep the fence until that is known.
        runtime_owner_is_live(lease).unwrap_or(true)
    } else {
        lease.expires_at_unix > now
    }
}

/// Runtime children borrow the host lease. Their release detaches only; the
/// host remains the owner until the invocation terminates.
pub(crate) fn inherited_call(
    id: &str,
    input: &Value,
    inherited: Option<&(String, String)>,
) -> Option<Result<Value, Box<dyn Error>>> {
    if !matches!(
        id,
        "engineering.workspace.lease.acquire" | "engineering.workspace.lease.release"
    ) {
        return None;
    }
    let (lease_id, workspace) = inherited?;
    Some((|| {
        let lease = validate_active(&lease_id, Path::new(&workspace), "write")?;
        if id.ends_with(".acquire") {
            let requested = input
                .get("workspace_root")
                .and_then(Value::as_str)
                .ok_or("workspace_root is required")?;
            if display_path(&Path::new(requested).canonicalize()?) != lease.workspace_root {
                return Err("runtime lease may only be borrowed for its assigned workspace".into());
            }
            Ok(json!({"ok":true,"lease":lease,"inherited":true}))
        } else {
            if input.get("lease_id").and_then(Value::as_str) != Some(lease_id.as_str()) {
                return Err("runtime child cannot release another workspace lease".into());
            }
            Ok(
                json!({"ok":true,"released":false,"lease_id":lease_id,"inherited":true,"owner":"runtime_host"}),
            )
        }
    })())
}

pub(crate) fn release(input: &Value) -> Result<Value, Box<dyn Error>> {
    let lease_id = input
        .get("lease_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("workspace lease release requires lease_id")?;
    let path = lease_path();
    let _lock = crate::store::atomic_file::lock(&path)?;
    let mut leases = load_leases(&path)?;
    let mut released = false;
    let mut pending_runtime_drain = false;
    leases.retain_mut(|lease| {
        if lease.lease_id != lease_id {
            return true;
        }
        released = true;
        if lease.runtime_managed && runtime_owner_is_live(lease).unwrap_or(true) {
            // Reuse the existing expiry field; no new grant or renewable
            // authority is created. validate_active rejects this tombstone.
            lease.expires_at_unix = 0;
            pending_runtime_drain = true;
            return true;
        }
        false
    });
    persist_leases(&path, &leases)?;
    Ok(json!({
        "ok": true,
        "released": released,
        "lease_id": lease_id,
        "pending_runtime_drain": pending_runtime_drain,
    }))
}

pub(crate) fn list(input: &Value) -> Result<Value, Box<dyn Error>> {
    let workspace_filter = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            PathBuf::from(value)
                .canonicalize()
                .map(|path| display_path(&path))
                .unwrap_or_else(|_| value.to_string())
        });
    let now = unix_now();
    let leases = load_leases(&lease_path())?
        .into_iter()
        .filter(|lease| lease_blocks_writer(lease, now))
        .filter(|lease| {
            workspace_filter
                .as_ref()
                .is_none_or(|workspace| lease.workspace_root == *workspace)
        })
        .collect::<Vec<_>>();
    let mut execution_authorized_lease_ids = Vec::new();
    let mut release_pending_lease_ids = Vec::new();
    for lease in &leases {
        // Probe once per listed lease: an owner exiting between two passes
        // must not put the same identity in both observation categories.
        if lease_is_active(lease, now).unwrap_or(false) {
            execution_authorized_lease_ids.push(lease.lease_id.as_str());
        } else {
            release_pending_lease_ids.push(lease.lease_id.as_str());
        }
    }
    Ok(json!({
        "ok": true,
        "leases": leases,
        "execution_authorized_lease_ids": execution_authorized_lease_ids,
        "release_pending_lease_ids": release_pending_lease_ids,
    }))
}

pub(crate) fn validate_active(
    lease_id: &str,
    workspace_root: &Path,
    mode: &str,
) -> Result<WorkspaceLease, Box<dyn Error>> {
    let now = unix_now();
    let workspace = display_path(&workspace_root.canonicalize()?);
    let lease = load_leases(&lease_path())?
        .into_iter()
        .find(|lease| lease.lease_id == lease_id.trim())
        .ok_or_else(|| format!("workspace lease was not found: {lease_id}"))?;
    if !lease_is_active(&lease, now)? {
        return Err(format!("workspace lease has expired: {lease_id}").into());
    }
    if lease.workspace_root != workspace {
        return Err("workspace lease does not belong to the requested workspace".into());
    }
    if mode == "write" && lease.mode != "write" {
        return Err("write operation requires a write workspace lease".into());
    }
    Ok(lease)
}

#[cfg(not(test))]
fn lease_path() -> PathBuf {
    crate::store::paths::agent_home()
        .join("data")
        .join("workspace-leases.json")
}

/// Tests run in parallel inside one process, and `HIMIND_AGENT_HOME` is
/// process-global: resolving the production path would let another test's
/// temporary home move this file between `acquire` and the `validate_active`
/// that follows it, which surfaces as "workspace lease was not found". Keep a
/// stable per-process file under the temp directory instead — parallel tests
/// share it deterministically, and access is already serialized by the file
/// lock, so leases for different workspaces never collide.
#[cfg(test)]
fn lease_path() -> PathBuf {
    std::env::temp_dir()
        .join(format!(
            "himind-agent-test-lease-home-{}",
            std::process::id()
        ))
        .join("data")
        .join("workspace-leases.json")
}

fn load_leases(path: &Path) -> Result<Vec<WorkspaceLease>, Box<dyn Error>> {
    match fs::read(path) {
        Ok(content) => Ok(serde_json::from_slice(&content)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn persist_leases(path: &Path, leases: &[WorkspaceLease]) -> Result<(), Box<dyn Error>> {
    let content = serde_json::to_vec_pretty(leases)?;
    crate::store::atomic_file::atomic_write(path, &content)?;
    Ok(())
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::{acquire, list, release};
    use serde_json::json;

    #[test]
    fn expired_runtime_lease_keeps_new_and_existing_owners_out_until_drain() {
        let workspace =
            std::env::temp_dir().join(format!("expired-runtime-lease-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&workspace).unwrap();
        let guard = super::RuntimeLeaseGuard::acquire(&workspace, "expired/run", 60).unwrap();
        let expired_at = super::unix_now().saturating_sub(1);
        assert!(
            expired_at > 0,
            "exercise expiry separately from explicit revocation"
        );
        {
            let path = super::lease_path();
            let _lock = crate::store::atomic_file::lock(&path).unwrap();
            let mut leases = super::load_leases(&path).unwrap();
            let lease = leases
                .iter_mut()
                .find(|lease| lease.lease_id == guard.lease_id())
                .unwrap();
            lease.expires_at_unix = expired_at;
            super::persist_leases(&path, &leases).unwrap();
        }
        assert!(super::runtime_owner_is_live(&guard.lease).unwrap());
        assert!(super::validate_active(guard.lease_id(), &workspace, "write").is_err());
        assert!(super::RuntimeLeaseGuard::acquire(&workspace, "expired/run", 60).is_err());
        for (owner, session) in [
            ("himind-runtime", "expired/run"),
            ("replacement", "new/run"),
        ] {
            for mode in ["read", "write"] {
                assert!(
                    acquire(&json!({"workspace_root":workspace,"owner_client":owner,
                    "owner_session":session,"mode":mode}))
                    .is_err(),
                    "{owner}/{session}/{mode}"
                );
            }
        }
        let listed = list(&json!({"workspace_root":workspace})).unwrap();
        assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
        assert_eq!(listed["leases"][0]["expires_at_unix"], expired_at);
        assert_eq!(listed["execution_authorized_lease_ids"], json!([]));
        assert_eq!(
            listed["release_pending_lease_ids"],
            json!([guard.lease_id()])
        );
        drop(guard);
        let replacement = acquire(&json!({"workspace_root":workspace,
            "owner_client":"replacement","mode":"write"}))
        .unwrap();
        release(&json!({"lease_id":replacement["lease"]["lease_id"]})).unwrap();
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn revoked_runtime_lease_rejects_inherited_borrow_and_detach_without_fallback() {
        let workspace =
            std::env::temp_dir().join(format!("revoked-inherited-lease-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&workspace).unwrap();
        let guard = super::RuntimeLeaseGuard::acquire(&workspace, "inherited/run", 60).unwrap();
        let inherited = (
            guard.lease.lease_id.clone(),
            guard.lease.workspace_root.clone(),
        );
        assert!(super::inherited_call(
            "engineering.workspace.lease.acquire",
            &json!({"workspace_root":workspace}),
            Some(&inherited)
        )
        .unwrap()
        .is_ok());
        release(&json!({"lease_id":guard.lease_id()})).unwrap();
        for (capability, input) in [
            (
                "engineering.workspace.lease.acquire",
                json!({"workspace_root":workspace}),
            ),
            (
                "engineering.workspace.lease.release",
                json!({"lease_id":guard.lease_id()}),
            ),
        ] {
            assert!(super::inherited_call(capability, &input, Some(&inherited))
                .expect("a revoked inherited lease must not fall through to ordinary lease handling")
                .is_err(), "{capability}");
        }
        let listed = list(&json!({"workspace_root":workspace})).unwrap();
        assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
        assert_eq!(listed["leases"][0]["expires_at_unix"], 0);
        assert_eq!(listed["execution_authorized_lease_ids"], json!([]));
        assert_eq!(
            listed["release_pending_lease_ids"],
            json!([guard.lease_id()])
        );
        let lease_id = guard.lease.lease_id.clone();
        drop(guard);
        release(&json!({"lease_id":lease_id})).unwrap();
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn repeated_runtime_release_is_idempotent_and_never_recreates_authority() {
        let workspace = std::env::temp_dir().join(format!(
            "repeated-runtime-release-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let guard = super::RuntimeLeaseGuard::acquire(&workspace, "repeat/run", 60).unwrap();
        let input = json!({"lease_id":guard.lease_id()});
        let first = release(&input).unwrap();
        let revoked_ledger = std::fs::read(super::lease_path()).unwrap();
        assert_eq!(first["released"], true);
        assert_eq!(first["pending_runtime_drain"], true);
        assert_eq!(release(&input).unwrap(), first);
        assert_eq!(std::fs::read(super::lease_path()).unwrap(), revoked_ledger);
        let listed = list(&json!({"workspace_root":workspace})).unwrap();
        assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
        assert_eq!(listed["leases"][0]["expires_at_unix"], 0);
        assert_eq!(listed["execution_authorized_lease_ids"], json!([]));
        assert!(super::validate_active(guard.lease_id(), &workspace, "write").is_err());
        drop(guard);
        assert_eq!(release(&input).unwrap()["pending_runtime_drain"], false);
        let absent = release(&input).unwrap();
        assert_eq!(absent["released"], false);
        assert_eq!(absent["pending_runtime_drain"], false);
        assert_eq!(release(&input).unwrap(), absent);
        assert!(
            list(&json!({"workspace_root":workspace})).unwrap()["leases"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn unknown_runtime_lock_io_withholds_authority_but_preserves_the_write_fence() {
        let workspace =
            std::env::temp_dir().join(format!("unknown-runtime-lock-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&workspace).unwrap();
        let now = super::unix_now();
        let lease = super::WorkspaceLease {
            schema_version: "workspace_lease.v1".to_string(),
            lease_id: format!("lease_unknown_{}", rand::random::<u64>()),
            workspace_root: super::display_path(&workspace.canonicalize().unwrap()),
            project_id: String::new(),
            target_id: String::new(),
            mode: "write".to_string(),
            owner_client: "himind-runtime".to_string(),
            owner_session: "unknown/run".to_string(),
            created_at_unix: now,
            heartbeat_at_unix: now,
            expires_at_unix: now.saturating_add(600),
            runtime_managed: true,
        };
        // Opening a directory for read+write deterministically fails without
        // changing ACLs, global configuration or another invocation's lock.
        let lock_path = super::runtime_lock_path(&lease.lease_id);
        std::fs::create_dir_all(&lock_path).unwrap();
        {
            let path = super::lease_path();
            let _lock = crate::store::atomic_file::lock(&path).unwrap();
            let mut leases = super::load_leases(&path).unwrap();
            leases.push(lease.clone());
            super::persist_leases(&path, &leases).unwrap();
        }
        assert!(super::runtime_owner_is_live(&lease).is_err());
        assert!(super::lease_is_active(&lease, now).is_err());
        assert!(super::lease_blocks_writer(&lease, now));
        assert!(super::validate_active(&lease.lease_id, &workspace, "write").is_err());
        for (owner, session) in [
            ("himind-runtime", "unknown/run"),
            ("replacement", "new/run"),
        ] {
            assert!(
                acquire(&json!({"workspace_root":workspace,"owner_client":owner,
                "owner_session":session,"mode":"write"}))
                .is_err(),
                "{owner}/{session}"
            );
        }
        assert!(super::RuntimeLeaseGuard::acquire(&workspace, "unknown/run", 60).is_err());
        let listed = list(&json!({"workspace_root":workspace})).unwrap();
        assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
        assert_eq!(listed["execution_authorized_lease_ids"], json!([]));
        assert_eq!(listed["release_pending_lease_ids"], json!([lease.lease_id]));
        let revoked = release(&json!({"lease_id":lease.lease_id})).unwrap();
        assert_eq!(revoked["pending_runtime_drain"], true);
        let listed = list(&json!({"workspace_root":workspace})).unwrap();
        assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
        assert_eq!(listed["leases"][0]["expires_at_unix"], 0);
        std::fs::remove_dir(&lock_path).unwrap();
        let cleared = release(&json!({"lease_id":lease.lease_id})).unwrap();
        assert_eq!(cleared["released"], true);
        assert_eq!(cleared["pending_runtime_drain"], false);
        let replacement = acquire(&json!({"workspace_root":workspace,
            "owner_client":"replacement","mode":"write"}))
        .unwrap();
        release(&json!({"lease_id":replacement["lease"]["lease_id"]})).unwrap();
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn revoked_runtime_lease_keeps_the_write_fence_until_its_owner_drains() {
        let workspace =
            std::env::temp_dir().join(format!("revoked-runtime-lease-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&workspace).unwrap();
        let guard = super::RuntimeLeaseGuard::acquire(&workspace, "original/run", 60).unwrap();
        let released = release(&json!({"lease_id":guard.lease_id()})).unwrap();
        assert_eq!(released["released"], true);
        assert_eq!(released["pending_runtime_drain"], true);
        assert!(super::validate_active(guard.lease_id(), &workspace, "write").is_err());
        let listed = list(&json!({"workspace_root":workspace})).unwrap();
        assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
        assert_eq!(listed["execution_authorized_lease_ids"], json!([]));
        assert_eq!(
            listed["release_pending_lease_ids"],
            json!([guard.lease_id()])
        );
        assert!(super::RuntimeLeaseGuard::acquire(&workspace, "original/run", 60).is_err());
        assert!(acquire(
            &json!({"workspace_root":workspace,"owner_client":"replacement",
            "mode":"write"})
        )
        .is_err());
        drop(guard);
        let replacement = acquire(&json!({"workspace_root":workspace,
            "owner_client":"replacement","mode":"write"}))
        .unwrap();
        release(&json!({"lease_id":replacement["lease"]["lease_id"]})).unwrap();
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn existing_corrupt_or_unreadable_lease_records_never_become_an_empty_grant_set() {
        let root =
            std::env::temp_dir().join(format!("invalid-lease-ledger-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("leases.json");
        assert!(super::load_leases(&path).unwrap().is_empty());
        std::fs::write(&path, b"[{truncated").unwrap();
        assert!(super::load_leases(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"[{truncated");
        assert!(super::load_leases(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn runtime_lease_releases_on_return_and_recovers_after_owner_exit() {
        let workspace =
            std::env::temp_dir().join(format!("runtime-lease-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&workspace).unwrap();
        {
            let _guard = super::RuntimeLeaseGuard::acquire_for_target(
                &workspace,
                "run/step",
                "mission:fixture",
                60,
            )
            .unwrap();
            let writers = list(&json!({"workspace_root":workspace})).unwrap();
            assert_eq!(writers["leases"][0]["target_id"], "mission:fixture");
            assert_eq!(writers["leases"][0]["runtime_managed"], true);
            let inherited = (
                _guard.lease.lease_id.clone(),
                _guard.lease.workspace_root.clone(),
            );
            let borrowed = super::inherited_call(
                "engineering.workspace.lease.acquire",
                &json!({"workspace_root":workspace}),
                Some(&inherited),
            )
            .unwrap()
            .unwrap();
            assert_eq!(borrowed["inherited"], true);
            let detached = super::inherited_call(
                "engineering.workspace.lease.release",
                &json!({"lease_id":inherited.0}),
                Some(&inherited),
            )
            .unwrap()
            .unwrap();
            assert_eq!(detached["released"], false);
            assert!(super::validate_active(&inherited.0, &workspace, "write").is_ok());
            assert!(acquire(
                &json!({"workspace_root":workspace,"owner_client":"other","mode":"write"})
            )
            .is_err());
            assert_eq!(
                list(&json!({"workspace_root":workspace})).unwrap()["leases"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        assert!(
            list(&json!({"workspace_root":workspace})).unwrap()["leases"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let (value, lifetime_lock) = super::acquire_inner(
            &json!({"workspace_root":workspace,
            "owner_client":"himind-runtime","owner_session":"crashed","mode":"write"}),
            true,
        )
        .unwrap();
        let id = value["lease"]["lease_id"].as_str().unwrap();
        assert!(super::validate_active(id, &workspace, "write").is_ok());
        drop(lifetime_lock); // Simulate OS releasing handles after a crash, with the record still on disk.
        assert!(super::validate_active(id, &workspace, "write").is_err());
        let replacement =
            acquire(&json!({"workspace_root":workspace,"owner_client":"other","mode":"write"}))
                .unwrap();
        release(&json!({"lease_id":replacement["lease"]["lease_id"]})).unwrap();
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn write_lease_conflicts_and_release_unblocks() {
        let workspace = std::env::temp_dir().join(format!(
            "himind-workspace-lease-{}-{}",
            std::process::id(),
            super::unix_now()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let first = acquire(&json!({
            "workspace_root": workspace,
            "owner_client": "himind-ai",
            "owner_session": "session-1",
            "mode": "write"
        }))
        .unwrap();
        assert!(acquire(&json!({
            "workspace_root": workspace,
            "owner_client": "external-ai",
            "owner_session": "session-2",
            "mode": "write"
        }))
        .is_err());
        let lease_id = first["lease"]["lease_id"].as_str().unwrap();
        release(&json!({"lease_id": lease_id})).unwrap();
        assert!(
            list(&json!({"workspace_root": workspace})).unwrap()["leases"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn lease_path_ignores_process_home_flips() {
        let before = super::lease_path();
        let _guard = crate::store::paths::test_env_lock();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var(
            "HIMIND_AGENT_HOME",
            std::env::temp_dir().join("himind-lease-home-probe"),
        );
        let after = super::lease_path();
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        assert_eq!(before, after);
    }
}
