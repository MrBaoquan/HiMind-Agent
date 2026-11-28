use super::*;
use std::cell::Cell;
use std::io::Write;

struct Files {
    root: PathBuf,
    path: PathBuf,
}
impl Files {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "route-snapshot-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("source.json");
        fs::write(&path, b"AAAA").unwrap();
        Self { root, path }
    }
    fn revision(&self) -> Revision {
        Proof::capture(b"fixture", std::slice::from_ref(&self.path), &[])
            .unwrap()
            .revision
            .expect("native revision supported")
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn native_revision_detects_same_length_write_with_restored_mtime() {
    let files = Files::new();
    let before = files.revision();
    let modified = fs::metadata(&files.path).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(2));
    let mut file = OpenOptions::new().write(true).open(&files.path).unwrap();
    file.write_all(b"BBBB").unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    drop(file);
    assert_eq!(
        fs::metadata(&files.path).unwrap().modified().unwrap(),
        modified
    );
    assert_ne!(before, files.revision());
}

#[test]
fn native_revision_detects_atomic_replacement_and_missing_sources() {
    let files = Files::new();
    let before = files.revision();
    crate::store::atomic_file::write_without_backup(&files.path, b"BBBB").unwrap();
    assert_ne!(before, files.revision());
    let present = files.revision();
    fs::remove_file(&files.path).unwrap();
    assert_ne!(present, files.revision());
}

#[test]
fn revision_separates_namespace_path_backup_and_recovery_inputs() {
    let files = Files::new();
    let paths = source_paths(files.path.clone());
    let revision = Proof::capture(b"a", &paths, &[]).unwrap().revision;
    assert_ne!(
        revision,
        Proof::capture(b"b", &paths, &[]).unwrap().revision
    );
    fs::write(
        crate::store::atomic_file::backup_path(&files.path),
        b"backup",
    )
    .unwrap();
    assert_ne!(
        revision,
        Proof::capture(b"a", &paths, &[]).unwrap().revision
    );
    let prior = Proof::capture(b"a", &paths, &[]).unwrap().revision;
    fs::write(files.path.with_extension("recovery.json"), b"notice").unwrap();
    assert_ne!(prior, Proof::capture(b"a", &paths, &[]).unwrap().revision);
    assert_eq!(format!("{:?}", prior.unwrap()), "route-revision:<opaque>");
}

#[test]
fn one_hundred_unchanged_resolutions_build_one_immutable_snapshot() {
    let files = Files::new();
    let cache = Snapshots::new();
    let count = Cell::new(0);
    for _ in 0..100 {
        cache
            .resolve(b"fixture", std::slice::from_ref(&files.path), || {
                count.set(count.get() + 1);
                Ok(Vec::new())
            })
            .unwrap();
    }
    assert_eq!(count.get(), 1);
    assert_eq!(cache.cache.lock().unwrap().entries.len(), 1);
}

#[test]
fn changed_during_build_is_rebuilt_before_publication() {
    let files = Files::new();
    let cache = Snapshots::new();
    let count = Cell::new(0);
    cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || {
            count.set(count.get() + 1);
            if count.get() == 1 {
                crate::store::atomic_file::write_without_backup(&files.path, b"BBBB").unwrap();
            }
            Ok(Vec::new())
        })
        .unwrap();
    assert_eq!(count.get(), 2);
    cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || {
            panic!("stable snapshot not reused")
        })
        .unwrap();
}

#[test]
fn constantly_changing_build_is_bounded_and_never_published() {
    let files = Files::new();
    let cache = Snapshots::new();
    let count = Cell::new(0);
    assert!(cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || {
            count.set(count.get() + 1);
            crate::store::atomic_file::write_without_backup(&files.path, b"BBBB").unwrap();
            Ok(Vec::new())
        })
        .is_err());
    assert_eq!(count.get(), 2);
    assert!(cache.cache.lock().unwrap().entries.is_empty());
}

#[test]
fn build_failure_never_serves_an_old_revision_and_can_recover() {
    let files = Files::new();
    let cache = Snapshots::new();
    cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || {
            Ok(Vec::new())
        })
        .unwrap();
    crate::store::atomic_file::write_without_backup(&files.path, b"BBBB").unwrap();
    assert!(cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || Err(
            "fixture unreadable".into()
        ))
        .is_err());
    let count = Cell::new(0);
    cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || {
            count.set(count.get() + 1);
            Ok(Vec::new())
        })
        .unwrap();
    assert_eq!(count.get(), 1);
}

#[test]
fn cache_capacity_lru_and_lazy_expiry_are_bounded() {
    let mut cache = Cache {
        entries: Vec::new(),
    };
    let now = Instant::now();
    for n in 0..CAPACITY {
        cache.publish_at(
            Revision([n as u8; 32]),
            Arc::new(Vec::new()),
            now + Duration::from_millis(n as u64),
        );
    }
    cache.get_at(Revision([0; 32]), now + Duration::from_secs(1));
    cache.publish_at(
        Revision([99; 32]),
        Arc::new(Vec::new()),
        now + Duration::from_secs(2),
    );
    assert_eq!(cache.entries.len(), CAPACITY);
    assert!(!cache
        .entries
        .iter()
        .any(|entry| entry.revision == Revision([1; 32])));
    assert!(cache
        .get_at(Revision([99; 32]), now + RETENTION + Duration::from_secs(2))
        .is_none());
    assert!(cache.entries.is_empty());
}

#[test]
fn poisoned_cache_builds_without_holding_guard() {
    let files = Files::new();
    let cache = Snapshots::new();
    assert!(std::panic::catch_unwind(|| {
        let _guard = cache.cache.lock().unwrap();
        panic!("fixture poison");
    })
    .is_err());
    cache
        .resolve(b"fixture", std::slice::from_ref(&files.path), || {
            assert!(matches!(
                cache.cache.try_lock(),
                Err(std::sync::TryLockError::Poisoned(_))
            ));
            Ok(Vec::new())
        })
        .unwrap();
}

#[test]
fn uncertain_fingerprint_bypasses_cache_and_uses_authoritative_reader() {
    let files = Files::new();
    let cache = Snapshots::new();
    let count = Cell::new(0);
    // A directory cannot be a valid source file. No old cache entry may hide it.
    for _ in 0..2 {
        assert!(cache
            .resolve(b"fixture", std::slice::from_ref(&files.root), || {
                count.set(count.get() + 1);
                Err("authoritative read rejected".into())
            })
            .is_err());
    }
    assert_eq!(count.get(), 2);
    assert!(cache.cache.lock().unwrap().entries.is_empty());
}

fn dummy_binding() -> GatewayBinding {
    GatewayBinding {
        id: String::new(),
        client: String::new(),
        service: String::new(),
        profile_id: String::new(),
        entry_protocol: String::new(),
        exposed_model: String::new(),
        models: Vec::new(),
        default_model: String::new(),
        upstream_model: String::new(),
        is_default: false,
        protocol: String::new(),
        base_url: String::new(),
        api_key: String::new(),
        token: String::new(),
        allow_legacy_tokenless: false,
        platform_metered: false,
    }
}

#[test]
fn oversized_route_count_or_allocated_strings_are_not_retained() {
    let files = Files::new();
    for large_strings in [false, true] {
        let cache = Snapshots::new();
        let count = Cell::new(0);
        for _ in 0..2 {
            let routes = cache
                .resolve(b"fixture", std::slice::from_ref(&files.path), || {
                    count.set(count.get() + 1);
                    Ok(if large_strings {
                        let mut b = dummy_binding();
                        b.api_key = String::with_capacity(MAX_BYTES);
                        vec![b]
                    } else {
                        (0..=MAX_ROUTES).map(|_| dummy_binding()).collect()
                    })
                })
                .unwrap();
            assert!(!routes.is_empty());
        }
        assert_eq!(count.get(), 2);
        assert!(cache.cache.lock().unwrap().entries.is_empty());
    }
}

#[cfg(windows)]
mod integration {
    use super::*;
    use crate::app::ai_provider_import;
    use crate::store::{ai_services, credentials, gateway_profiles};
    use serde_json::json;
    struct Fixture {
        root: PathBuf,
        options: crate::Options,
        prior: Option<std::ffi::OsString>,
        ids: [String; 2],
        _env: std::sync::MutexGuard<'static, ()>,
    }
    impl Fixture {
        fn new() -> Self {
            let env = crate::store::paths::test_env_lock();
            let root = std::env::temp_dir().join(format!(
                "route-catalog-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            let prior = std::env::var_os("HIMIND_AGENT_HOME");
            std::env::set_var("HIMIND_AGENT_HOME", root.join("agent"));
            let mut options = crate::Options::from_env();
            options.state_path = root.join("state.json");
            let suffix = rand::random::<u64>();
            let ids = [
                format!("snapshot-a-{suffix}"),
                format!("snapshot-b-{suffix}"),
            ];
            let fixture = Self {
                root,
                options,
                prior,
                ids,
                _env: env,
            };
            for id in &fixture.ids {
                fixture.save_service(id, "fixture-key-A");
            }
            fixture.save_profile(true, true);
            fixture.bind("fixture-token-A");
            fixture
        }
        fn save_service(&self, id: &str, key: &str) {
            ai_services::upsert(serde_json::from_value(json!({"id":id,"display_name":id,"base_url":"https://snapshot.invalid/v1","protocol":"openai-chat","model":"fixture-model","models":["fixture-model"],"api_key":key})).unwrap()).unwrap();
        }
        fn save_profile(&self, enabled: bool, primary: bool) {
            let revision = gateway_profiles::get("snapshot")
                .map(|profile| profile.revision)
                .unwrap_or_default();
            gateway_profiles::save(serde_json::from_value(json!({"id":"snapshot","expected_revision":revision,"name":"snapshot fixture","entry_protocol":"openai-chat","default_model":"alias","enabled":enabled,"routes":[{"service_id":self.ids[0],"upstream_model":"fixture-model","exposed_model":"alias","enabled":primary},{"service_id":self.ids[1],"upstream_model":"fixture-model","exposed_model":"alias"}]})).unwrap()).unwrap();
        }
        fn binding_path(&self) -> PathBuf {
            self.root.join("ai-provider-import-bindings.json")
        }
        fn bind(&self, token: &str) {
            fs::write(self.binding_path(),serde_json::to_vec(&json!({"clients":{"codex":{"service":"profile:snapshot","mode":"gateway","gateway":{"profile_id":"snapshot","protocol":"openai-chat","token_protected":credentials::protect_secret_for_current_user(token).unwrap()}}}})).unwrap()).unwrap();
        }
        fn routes(&self) -> Vec<GatewayBinding> {
            ai_provider_import::gateway_bindings(&self.options).unwrap()
        }
        fn counters(&self) -> (usize, usize) {
            (
                ai_services::test_directory_reads(),
                credentials::test_unprotect_calls(),
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            match &self.prior {
                Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            };
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn transient_token_unprotect_failure_does_not_pin_an_empty_snapshot() {
        let f = Fixture::new();
        credentials::test_fail_next_unprotect();
        assert!(f.routes().is_empty());
        // No source file changes between failure and recovery.
        assert_eq!(f.routes().len(), 2);
    }

    #[test]
    fn warm_import_and_builtin_requests_do_not_read_or_decrypt_catalog_again() {
        let f = Fixture::new();
        assert_eq!(f.routes().len(), 2);
        let before = f.counters();
        for _ in 0..100 {
            assert_eq!(f.routes().len(), 2);
        }
        assert_eq!(f.counters(), before);
        assert_eq!(crate::app::builtin_ai_router::gateway_bindings().len(), 2);
        let before = f.counters();
        for _ in 0..100 {
            assert_eq!(crate::app::builtin_ai_router::gateway_bindings().len(), 2);
        }
        assert_eq!(f.counters(), before);
    }

    #[test]
    fn credential_rotation_profile_disable_and_route_disable_invalidate_next_request() {
        let f = Fixture::new();
        assert_eq!(f.routes()[0].api_key, "fixture-key-A");
        f.save_service(&f.ids[0], "fixture-key-B");
        let routes = f.routes();
        assert_eq!(
            routes
                .iter()
                .find(|b| b.service == format!("custom:{}", f.ids[0]))
                .unwrap()
                .api_key,
            "fixture-key-B"
        );
        f.save_profile(false, true);
        assert!(f.routes().is_empty());
        f.save_profile(true, false);
        let routes = f.routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].service, format!("custom:{}", f.ids[1]));
    }

    #[test]
    fn binding_token_rotation_and_removal_are_not_hidden_by_warm_cache() {
        let f = Fixture::new();
        assert!(f.routes().iter().all(|b| b.token == "fixture-token-A"));
        f.bind("fixture-token-B");
        assert!(f.routes().iter().all(|b| b.token == "fixture-token-B"));
        fs::write(f.binding_path(), br#"{"clients":{}}"#).unwrap();
        assert!(f.routes().is_empty());
    }

    #[test]
    fn policy_revoke_is_fresh_without_redecrypting_static_routes() {
        let f = Fixture::new();
        let routes = f.routes();
        let scope = super::super::super::access_policy::scope(&routes, "codex").unwrap();
        let policy = super::super::super::access_policy::read(&f.options.state_path).unwrap();
        super::super::super::access_policy::set_legacy_scope(
            &f.options.state_path,
            "codex",
            Some(&scope),
            &policy.revision,
        )
        .unwrap();
        assert!(f.routes().iter().all(|b| b.allow_legacy_tokenless));
        let before = f.counters();
        let policy = super::super::super::access_policy::read(&f.options.state_path).unwrap();
        super::super::super::access_policy::set_legacy_scope(
            &f.options.state_path,
            "codex",
            None,
            &policy.revision,
        )
        .unwrap();
        assert!(f.routes().iter().all(|b| !b.allow_legacy_tokenless));
        assert_eq!(f.counters(), before);
        fs::write(f.root.join("gateway.json"), b"not valid JSON").unwrap();
        assert!(ai_provider_import::gateway_bindings(&f.options).is_err());
    }

    #[test]
    fn health_reordering_is_fresh_on_static_cache_hit() {
        let f = Fixture::new();
        let routes = f.routes();
        let before = f.counters();
        let first = &routes[0];
        let identity = crate::store::ai_route_health::identity(
            &first.service,
            &first.base_url,
            &first.upstream_model,
            &first.protocol,
            &first.api_key,
        );
        crate::store::ai_route_health::admit(&identity)
            .unwrap()
            .finish(crate::store::ai_route_health::Outcome::Failure(
                Duration::from_secs(60),
            ));
        let ranked = f.routes();
        assert_eq!(ranked[0].service, routes[1].service);
        assert_eq!(f.counters(), before);
    }

    #[test]
    fn corrupted_binding_recovers_through_existing_reader_and_rebuilds_revision() {
        let f = Fixture::new();
        assert_eq!(f.routes().len(), 2);
        let good = fs::read(f.binding_path()).unwrap();
        fs::write(
            crate::store::atomic_file::backup_path(&f.binding_path()),
            &good,
        )
        .unwrap();
        fs::write(f.binding_path(), b"broken").unwrap();
        assert_eq!(f.routes().len(), 2);
        assert_eq!(fs::read(f.binding_path()).unwrap(), good);
    }

    #[test]
    fn sharing_denial_never_serves_the_warm_snapshot() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = Fixture::new();
        assert_eq!(f.routes().len(), 2);
        let denied = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(f.binding_path())
            .unwrap();
        assert!(ai_provider_import::gateway_bindings(&f.options).is_err());
        drop(denied);
        assert_eq!(f.routes().len(), 2);
    }
}

#[test]
fn incomplete_result_is_returned_once_but_not_published_and_can_recover() {
    let files = Files::new();
    let cache = Snapshots::new();
    let calls = Cell::new(0);
    for _ in 0..2 {
        let routes = cache
            .resolve_checked(b"fixture", std::slice::from_ref(&files.path), &[], || {
                calls.set(calls.get() + 1);
                Ok((vec![dummy_binding()], false))
            })
            .unwrap();
        assert_eq!(routes.len(), 1);
        assert!(cache.cache.lock().unwrap().entries.is_empty());
    }
    assert_eq!(calls.get(), 2);
    cache
        .resolve_checked(b"fixture", std::slice::from_ref(&files.path), &[], || {
            Ok((vec![dummy_binding()], true))
        })
        .unwrap();
    cache
        .resolve_checked(b"fixture", std::slice::from_ref(&files.path), &[], || {
            panic!("complete result should be reused")
        })
        .unwrap();
}
