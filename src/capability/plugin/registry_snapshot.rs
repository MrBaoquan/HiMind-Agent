//! Reuse the parsed registry while its actual inputs stay identical.
//! Security-bearing files are content hashed, not accepted on a TTL alone.
use super::*;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

pub(crate) struct Snapshot {
    pub items: Vec<PluginRegistryItem>,
    by_id: HashMap<String, usize>,
    by_capability: HashMap<String, usize>,
    watch: Vec<PathBuf>,
    fingerprint: [u8; 32],
    next_clock_change: u64,
    home: PathBuf,
    development_registry: PathBuf,
    epoch: u64,
}
impl Snapshot {
    pub fn plugin(&self, id: &str) -> Option<&PluginRegistryItem> {
        self.by_id.get(id).map(|index| &self.items[*index])
    }
    pub fn owner(&self, capability: &str) -> Option<&PluginRegistryItem> {
        self.by_capability
            .get(capability)
            .map(|index| &self.items[*index])
    }
}
static CACHE: OnceLock<Mutex<Option<Arc<Snapshot>>>> = OnceLock::new();
static REFRESH: Mutex<()> = Mutex::new(());

fn hash_path(hash: &mut Sha256, path: &Path) -> Result<(), Box<dyn Error>> {
    hash.update(path.to_string_lossy().as_bytes());
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            hash.update([1]);
            hash.update(metadata.len().to_le_bytes());
            if metadata.is_dir() {
                let mut names = fs::read_dir(path)?
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect::<Result<Vec<_>, _>>()?;
                names.sort();
                for name in names {
                    hash.update(name.to_string_lossy().as_bytes());
                    hash.update([0]);
                }
            } else if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                // Includes manifests, policies, health, development and sources.
                hash.update(fs::read(path)?);
            } else {
                hash.update(
                    metadata
                        .modified()?
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                        .to_le_bytes(),
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => hash.update([0]),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
fn fingerprint(paths: &[PathBuf]) -> Result<[u8; 32], Box<dyn Error>> {
    let mut hash = Sha256::new();
    for path in paths {
        hash_path(&mut hash, path)?;
    }
    Ok(hash.finalize().into())
}
fn watches(items: &[PluginRegistryItem]) -> Vec<PathBuf> {
    let home = crate::store::paths::agent_home();
    let mut paths = vec![
        plugin_registry_dir(),
        development_registry_path(),
        home.join("data/extension-sources.json"),
        home.join("extension-icons/overrides.json"),
    ];
    // Include candidates hidden by merge precedence or invalid manifests too:
    // repairing/upgrading an installed copy can replace a development winner.
    if let Ok(entries) = fs::read_dir(plugin_registry_dir()) {
        for entry in entries.flatten() {
            watch_candidate(&mut paths, &entry.path());
        }
    }
    for development in development_plugins() {
        watch_candidate(&mut paths, Path::new(&development.path));
    }
    // Source-gate mappings are derived from authoring draft metadata.
    let drafts = std::env::var_os("HIMIND_PLUGIN_DRAFTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("plugin-drafts"));
    paths.push(drafts.clone());
    if drafts.exists() {
        for entry in walkdir::WalkDir::new(&drafts).max_depth(3) {
            if let Ok(entry) = entry {
                if entry.file_type().is_dir() || entry.file_name() == "draft.json" {
                    paths.push(entry.path().to_path_buf());
                }
            }
        }
    }
    for item in items.iter().filter(|item| item.source != "builtin") {
        let root = PathBuf::from(&item.path);
        let execution = plugin_execution_dir(item);
        paths.extend([
            root.clone(),
            root.join("plugin.json"),
            root.join("current/plugin.json"),
            root.join("current/policy.json"),
            root.join("previous/plugin.json"),
            root.join("disabled"),
            health_path(&plugin_health_root(&root, item.development, &item.id)),
            execution.join(&item.entry),
        ]);
        for view in &item.views {
            paths.push(execution.join(&view.entry));
        }
    }
    paths.sort();
    paths.dedup();
    paths
}
fn watch_candidate(paths: &mut Vec<PathBuf>, root: &Path) {
    paths.extend([
        root.to_path_buf(),
        root.join("plugin.json"),
        root.join("current"),
        root.join("current/plugin.json"),
        root.join("current/policy.json"),
        root.join("previous/plugin.json"),
        root.join("disabled"),
    ]);
}
fn stale_reason(snapshot: &Snapshot) -> Option<&'static str> {
    if snapshot.home != crate::store::paths::agent_home()
        || snapshot.development_registry != development_registry_path()
    {
        return Some("profile");
    }
    if snapshot.epoch != crate::capability::service::capability_discovery_epoch() {
        return Some("discovery_epoch");
    }
    if unix_now() >= snapshot.next_clock_change {
        return Some("health_clock");
    }
    match fingerprint(&snapshot.watch) {
        Ok(identity) if identity == snapshot.fingerprint => None,
        Ok(_) => Some("watched_inputs"),
        Err(_) => Some("watch_error"),
    }
}
pub(crate) fn get() -> Result<Arc<Snapshot>, Box<dyn Error>> {
    let mut trace = performance::Trace::new("plugin.registry.snapshot", "", "");
    let cache = CACHE.get_or_init(Mutex::default);
    let previous = cache
        .lock()
        .map_err(|_| "plugin registry cache poisoned")?
        .clone();
    trace.mark("cache_lock");
    if let Some(snapshot) = previous {
        trace.value("watched_paths", snapshot.watch.len());
        let stale = stale_reason(&snapshot);
        trace.mark("validate");
        if let Some(reason) = stale {
            trace.value("miss", reason);
        } else {
            trace.outcome("hit");
            return Ok(snapshot);
        }
    } else {
        trace.value("miss", "empty");
    }
    let _refresh = REFRESH
        .lock()
        .map_err(|_| "plugin registry refresh poisoned")?;
    trace.mark("refresh_lock");
    let refreshed = cache
        .lock()
        .map_err(|_| "plugin registry cache poisoned")?
        .clone();
    if let Some(snapshot) = refreshed.filter(|snapshot| stale_reason(snapshot).is_none()) {
        trace.mark("validate_after_wait");
        trace.outcome("hit_after_wait");
        return Ok(snapshot);
    }
    trace.mark("validate_after_wait");
    // A bounded stable-input retry prevents publishing a snapshot across an
    // install/disable/permission mutation. Errors are never cached as success.
    for attempt in 1..=3 {
        trace.value("refresh_attempts", attempt);
        let epoch = crate::capability::service::capability_discovery_epoch();
        let items = scan_plugins_uncached()?;
        let watch = watches(&items);
        let before = fingerprint(&watch)?;
        let verified = scan_plugins_uncached()?;
        if watches(&verified) != watch {
            continue;
        }
        let after = fingerprint(&watch)?;
        if before != after || epoch != crate::capability::service::capability_discovery_epoch() {
            continue;
        }
        let mut by_id = HashMap::new();
        let mut by_capability = HashMap::new();
        let now = unix_now();
        let mut next_clock_change = now.saturating_add(60);
        for (index, item) in verified.iter().enumerate() {
            by_id.insert(item.id.clone(), index);
            if item.enabled {
                for capability in &item.capabilities {
                    by_capability.entry(capability.id.clone()).or_insert(index);
                }
            }
            if let Some(at) = item.last_failure_at {
                for deadline in [
                    at.saturating_add(PLUGIN_BREAKER_COOLDOWN.as_secs()),
                    at.saturating_add(PLUGIN_FAILURE_RECENCY_SECONDS),
                ] {
                    if deadline > now {
                        next_clock_change = next_clock_change.min(deadline);
                    }
                }
            }
        }
        let snapshot = Arc::new(Snapshot {
            development_registry: development_registry_path(),
            items: verified,
            by_id,
            by_capability,
            watch,
            fingerprint: after,
            next_clock_change,
            home: crate::store::paths::agent_home(),
            epoch,
        });
        *cache.lock().map_err(|_| "plugin registry cache poisoned")? = Some(snapshot.clone());
        trace.mark("rebuild");
        trace.outcome("rebuilt");
        return Ok(snapshot);
    }
    Err("plugin registry changed during refresh; retry".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_invalidates_on_same_size_permission_edit_disable_and_registration() {
        let _guard = crate::store::paths::test_env_lock();
        let root =
            std::env::temp_dir().join(format!("registry-snapshot-{}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        let plugin = root.join("plugins/com.test.snapshot/current");
        fs::create_dir_all(&plugin).unwrap();
        let path = plugin.join("plugin.json");
        let mut manifest = json!({"id":"com.test.snapshot","name":"snapshot","version":"1.0.0","entry":"plugin.exe","runtime":"process-jsonrpc-stdio","storage":"managed-v1","permissions":["aaa"],"capabilities":[{"id":"snapshot.read","risk_level":"read_only","input_schema":{"type":"object"}}]});
        fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(plugin.join("plugin.exe"), b"fixture").unwrap();
        let first = get().unwrap();
        let second = get().unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(first.owner("snapshot.read").is_some());
        manifest["permissions"] = json!(["bbb"]);
        fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let changed = get().unwrap();
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(
            changed.plugin("com.test.snapshot").unwrap().permissions,
            vec!["bbb"]
        );
        let stale_authorization = invoke_plugin_capability_for_item(
            first.owner("snapshot.read").unwrap(),
            "snapshot.read",
            json!({}),
            None,
            &[],
        )
        .unwrap_err();
        assert_eq!(
            stale_authorization.to_string(),
            "plugin registry changed while queued; retry authorization"
        );
        fs::write(plugin.parent().unwrap().join("disabled"), b"").unwrap();
        assert!(get().unwrap().owner("snapshot.read").is_none());
        fs::remove_file(plugin.parent().unwrap().join("disabled")).unwrap();
        assert!(get().unwrap().owner("snapshot.read").is_some());
        let new_plugin = root.join("plugins/com.test.new/current");
        fs::create_dir_all(&new_plugin).unwrap();
        manifest["id"] = json!("com.test.new");
        manifest["capabilities"][0]["id"] = json!("new.read");
        fs::write(
            new_plugin.join("plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(new_plugin.join("plugin.exe"), b"fixture").unwrap();
        assert!(get().unwrap().owner("new.read").is_some());
        fs::write(
            health_path(plugin.parent().unwrap()),
            serde_json::to_vec(&json!({"failure_count":3,"last_failure_at":unix_now()})).unwrap(),
        )
        .unwrap();
        assert!(get().unwrap().owner("snapshot.read").is_none());
        fs::remove_file(health_path(plugin.parent().unwrap())).unwrap();
        assert!(get().unwrap().owner("snapshot.read").is_some());
        crate::capability::service::invalidate_capability_discovery();
        assert!(!Arc::ptr_eq(&get().unwrap(), &changed));
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        };
        let _ = fs::remove_dir_all(root);
    }
}
