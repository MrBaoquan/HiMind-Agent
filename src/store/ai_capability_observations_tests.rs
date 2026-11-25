use super::*;
use std::fs;
use std::sync::Arc;

struct Fixture(std::path::PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "capability-observations-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn path(&self) -> std::path::PathBuf {
        self.0.join(STORE_FILE)
    }
    fn record(&self, provider: &str) -> Snapshot {
        record_success_at(
            &self.path(),
            provider,
            "openai-responses",
            Feature::ToolHistory,
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn observations_need_two_successes_before_predegrade() {
    let f = Fixture::new();
    let first = f.record("vectide_responses");
    assert!(first
        .observed_features("vectide_responses", "openai-responses")
        .is_empty());
    let second = f.record("vectide_responses");
    assert_eq!(
        second.observed_features("vectide_responses", "openai-responses"),
        vec!["tool_history"]
    );
    assert_eq!(
        load_at(&f.path())
            .unwrap()
            .observations
            .values()
            .next()
            .unwrap()
            .successes,
        2
    );
}

#[test]
fn stale_observations_are_ignored() {
    assert!(observation_is_recent(&chrono::Utc::now().to_rfc3339()));
    assert!(!observation_is_recent("2020-01-01T00:00:00Z"));
    assert!(!observation_is_recent("not-a-timestamp"));
    let future = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    assert!(!observation_is_recent(&future));
}

#[test]
fn observations_are_scoped_by_provider_and_protocol() {
    let f = Fixture::new();
    f.record("vectide_responses");
    let snapshot = f.record("vectide_responses");
    assert!(snapshot
        .observed_features("unknown@example.com", "openai-responses")
        .is_empty());
    assert!(snapshot
        .observed_features("vectide_responses", "anthropic")
        .is_empty());
}

#[test]
fn corrupt_oversized_and_future_schema_observations_are_never_overwritten() {
    let f = Fixture::new();
    let entry =
        |feature: &str| {
            serde_json::json!({"schema_version":1,"observations":{
        (format!("p|openai-responses|{feature}")):{"provider":"p","protocol":"openai-responses",
        "feature":feature,"successes":2,"last_seen":chrono::Utc::now().to_rfc3339()}
    }}).to_string().into_bytes()
        };
    for original in [
        b"{bad".to_vec(),
        vec![b' '; MAX_STORE_BYTES + 1],
        br#"{"schema_version":99,"observations":{}}"#.to_vec(),
        entry("prompt=private"),
        br#"{"schema_version":1,"observations":{"collision":{}}}"#.to_vec(),
    ] {
        fs::write(f.path(), &original).unwrap();
        assert!(load_at(&f.path()).is_err());
        assert!(
            record_success_at(&f.path(), "p", "openai-responses", Feature::ToolHistory).is_err()
        );
        assert_eq!(fs::read(f.path()).unwrap(), original);
        assert!(!super::super::atomic_file::backup_path(&f.path()).exists());
    }
    fs::remove_file(f.path()).unwrap();
    fs::create_dir(f.path()).unwrap();
    assert!(record_success_at(&f.path(), "p", "openai-responses", Feature::ToolHistory).is_err());
    assert!(f.path().is_dir());
}

#[test]
fn observation_reader_and_retained_store_have_explicit_bounds() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted(Arc<AtomicUsize>);
    impl Read for Counted {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.0.fetch_add(bytes.len(), Ordering::Relaxed);
            bytes.fill(b' ');
            Ok(bytes.len())
        }
    }
    let read = Arc::new(AtomicUsize::new(0));
    assert!(read_bounded(Counted(Arc::clone(&read))).is_err());
    assert_eq!(read.load(Ordering::Relaxed), MAX_STORE_BYTES + 1);
    let f = Fixture::new();
    for i in 0..MAX_ENTRIES + 4 {
        f.record(&format!("provider-{i:03}"));
    }
    let snapshot = load_at(&f.path()).unwrap();
    assert_eq!(snapshot.observations.len(), MAX_ENTRIES);
    assert!(fs::metadata(f.path()).unwrap().len() <= MAX_STORE_BYTES as u64);
    assert!(!super::super::atomic_file::backup_path(&f.path()).exists());
    assert!(!valid_identity(
        &"x".repeat(MAX_PROVIDER_BYTES + 1),
        "openai-responses"
    ));
    for raw in ["https://private.invalid?key=secret", "p|q", "Bearer secret"] {
        assert!(!valid_identity(raw, "openai-responses"));
    }
}

#[test]
fn actual_observation_transactions_do_not_lose_concurrent_updates() {
    let f = Fixture::new();
    let start = Arc::new(std::sync::Barrier::new(3));
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let path = f.path();
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                for _ in 0..3 {
                    record_success_at(&path, "p", "openai-responses", Feature::ToolHistory)
                        .unwrap();
                }
            })
        })
        .collect();
    start.wait();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(
        load_at(&f.path())
            .unwrap()
            .observations
            .values()
            .next()
            .unwrap()
            .successes,
        6
    );
}

#[test]
fn diagnostics_read_current_file_and_home_instead_of_a_global_cache() {
    let _env = crate::store::paths::test_env_lock();
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            }
        }
    }
    let _restore = Restore(std::env::var_os("HIMIND_AGENT_HOME"));
    let a = Fixture::new();
    let b = Fixture::new();
    std::env::set_var("HIMIND_AGENT_HOME", &a.0);
    a.record("p");
    assert_eq!(list().unwrap()[0].successes, 1);
    a.record("p");
    assert_eq!(list().unwrap()[0].successes, 2);
    std::env::set_var("HIMIND_AGENT_HOME", &b.0);
    assert!(list().unwrap().is_empty());
    b.record("q");
    assert_eq!(list().unwrap()[0].provider, "q");
    fs::write(b.path(), b"broken").unwrap();
    assert!(list().is_err());
}
