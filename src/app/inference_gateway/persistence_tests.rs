use super::*;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "gateway-persistence-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn destination(&self) -> Arc<Destination> {
        Destination::at(self.0.clone()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn record(destination: Arc<Destination>, kind: Kind, bytes: Vec<u8>) -> Record {
    Record {
        destination,
        kind,
        bytes,
        created: Instant::now(),
    }
}

#[test]
fn actual_stalled_file_lock_does_not_block_producer_and_worker_recovers() {
    let f = Fixture::new();
    let destination = f.destination();
    let path = destination.path(Kind::Usage);
    let owner = atomic_file::lock(&path).unwrap();
    let counters = Arc::new(Counters::default());
    let writer = Writer::start(2, Arc::clone(&counters)).unwrap();
    let began = Instant::now();
    assert!(writer.submit(
        record(Arc::clone(&destination), Kind::Usage, b"{}\n".to_vec()),
        &counters
    ));
    assert!(began.elapsed() < Duration::from_millis(100));
    writer.flush();
    assert_eq!(counters.failed.load(Ordering::Relaxed), 1);
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(!path.exists());
    use fs4::fs_std::FileExt;
    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(atomic_file::lock_path(&path))
        .unwrap();
    assert!(!probe.try_lock_exclusive().unwrap());
    drop(probe);
    drop(owner);
    assert!(writer.submit(
        record(destination, Kind::Usage, b"{}\n".to_vec()),
        &counters
    ));
    writer.flush();
    assert_eq!(counters.persisted.load(Ordering::Relaxed), 1);
    assert_eq!(counters.peak_active.load(Ordering::Relaxed), 1);
    assert_eq!(std::fs::read(path).unwrap(), b"{}\n");
}

#[test]
fn one_actual_stalled_job_and_finite_queue_reject_overflow_without_caller_runs() {
    let f = Fixture::new();
    let destination = f.destination();
    let counters = Arc::new(Counters::default());
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let observed = Arc::new(AtomicU64::new(0));
    let observed_worker = Arc::clone(&observed);
    let mut first = true;
    let writer = Writer::spawn(2, move |_| {
        increment(&observed_worker);
        if first {
            first = false;
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(3)).unwrap();
        }
    })
    .unwrap();
    assert!(writer.submit(
        record(Arc::clone(&destination), Kind::Event, vec![]),
        &counters
    ));
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    for _ in 0..2 {
        assert!(writer.submit(
            record(Arc::clone(&destination), Kind::Event, vec![]),
            &counters
        ));
    }
    let began = Instant::now();
    for _ in 0..1000 {
        assert!(!writer.submit(
            record(Arc::clone(&destination), Kind::Event, vec![]),
            &counters
        ));
    }
    assert!(began.elapsed() < Duration::from_millis(250));
    assert_eq!(counters.accepted.load(Ordering::Relaxed), 3);
    assert_eq!(counters.full.load(Ordering::Relaxed), 1000);
    assert_eq!(observed.load(Ordering::Relaxed), 1);
    release.send(()).unwrap();
    writer.flush();
    assert_eq!(observed.load(Ordering::Relaxed), 3);
}

#[test]
fn expired_jobs_are_explicit_and_file_failures_do_not_kill_the_worker() {
    let f = Fixture::new();
    let destination = f.destination();
    let counters = Arc::new(Counters::default());
    let writer = Writer::start(4, Arc::clone(&counters)).unwrap();
    let mut expired = record(Arc::clone(&destination), Kind::Trace, b"{}\n".to_vec());
    expired.created = Instant::now() - MAX_QUEUE_AGE - Duration::from_millis(1);
    writer.submit(expired, &counters);
    writer.flush();
    assert_eq!(counters.expired.load(Ordering::Relaxed), 1);
    assert!(!destination.path(Kind::Trace).exists());
    std::fs::write(f.0.join("logs"), b"not a directory").unwrap();
    writer.submit(
        record(Arc::clone(&destination), Kind::Trace, b"{}\n".to_vec()),
        &counters,
    );
    writer.flush();
    assert_eq!(counters.failed.load(Ordering::Relaxed), 1);
    writer.submit(
        record(destination, Kind::Usage, b"{}\n".to_vec()),
        &counters,
    );
    writer.flush();
    assert_eq!(counters.persisted.load(Ordering::Relaxed), 1);
}

#[test]
fn paths_are_captured_before_environment_changes_and_rotation_is_bounded() {
    let _env = crate::store::paths::test_env_lock();
    let f = Fixture::new();
    let other = Fixture::new();
    let previous = std::env::var_os("HIMIND_AGENT_HOME");
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => std::env::set_var("HIMIND_AGENT_HOME", v),
                None => std::env::remove_var("HIMIND_AGENT_HOME"),
            }
        }
    }
    let _restore = Restore(previous);
    std::env::set_var("HIMIND_AGENT_HOME", &f.0);
    let destination = Destination::capture().unwrap();
    let counters = Arc::new(Counters::default());
    let worker_counters = Arc::clone(&counters);
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let writer = Writer::spawn(2, move |record| {
        started.send(()).unwrap();
        gate.recv_timeout(Duration::from_secs(3)).unwrap();
        process(record, &worker_counters);
    })
    .unwrap();
    writer.submit(
        record(Arc::clone(&destination), Kind::Event, b"{}\n".to_vec()),
        &counters,
    );
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    std::env::set_var("HIMIND_AGENT_HOME", &other.0);
    release.send(()).unwrap();
    writer.flush();
    assert_eq!(
        std::fs::read(destination.path(Kind::Event)).unwrap(),
        b"{}\n"
    );
    let path = destination.path(Kind::Trace);
    append_log(&path, b"1234\n", 8).unwrap();
    append_log(&path, b"5678\n", 8).unwrap();
    append_log(&path, b"abcd\n", 8).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"abcd\n");
    assert_eq!(
        std::fs::read(path.with_extension("jsonl.1")).unwrap(),
        b"5678\n"
    );
    assert!(!other.0.join("logs").exists());
}

#[test]
fn metadata_is_bounded_utf8_safe_and_ordinary_values_are_unchanged() {
    assert_eq!(metadata("ordinary-model"), "ordinary-model");
    let text = "中".repeat(1_000_000);
    let result = metadata(&text);
    assert!(result.len() <= MAX_METADATA_BYTES);
    assert!(result.contains('~'));
    assert!(!metadata("Bearer sk-long-secret-for-fixture").contains("sk-long-secret-for-fixture"));
    assert!(Destination::at(PathBuf::from("relative")).is_none());
    let trace = super::super::request_trace::Trace::new(Instant::now());
    let json = serde_json::to_string(&trace).unwrap();
    assert!(json.len() < MAX_RECORD_BYTES);
}

#[test]
fn request_scope_persists_same_id_without_raw_payload_and_usage_fields_survive() {
    let _env = crate::store::paths::test_env_lock();
    let f = Fixture::new();
    let previous = std::env::var_os("HIMIND_AGENT_HOME");
    std::env::set_var("HIMIND_AGENT_HOME", &f.0);
    initialize();
    flush_for_test();
    let id;
    {
        let _scope = super::super::request_runtime::RequestScope::enter(
            Instant::now(),
            Duration::from_secs(2),
            8,
        );
        id = super::super::request_runtime::request_id();
        super::super::request_runtime::trace_route(
            "https://private.invalid?key=FAKE_secret prompt=private",
            false,
        );
        super::super::request_runtime::trace_result(200);
        event(Event::UpstreamRequestFailed);
        let binding = super::super::tests::binding(
            "persistence-fixture",
            "openai-chat",
            "FAKE_gateway_token",
        );
        super::super::record_usage(
            &binding,
            "model",
            true,
            200,
            super::super::Usage {
                input: 13,
                output: 7,
                cached: 3,
                reasoning: 2,
            },
            false,
            42,
        );
    }
    flush_for_test();
    let traces = std::fs::read_to_string(f.0.join("logs/ai-gateway-traces.jsonl")).unwrap();
    let trace: serde_json::Value = serde_json::from_str(traces.trim()).unwrap();
    assert_eq!(trace["trace"]["request_id"], id);
    assert_eq!(trace["trace"]["outcome"], "completed");
    assert_eq!(trace["persistence"]["actual_worker_limit"], 1);
    let events = std::fs::read_to_string(f.0.join("logs/ai-gateway-events.jsonl")).unwrap();
    for text in [&traces, &events] {
        for raw in [
            "private.invalid",
            "FAKE_secret",
            "FAKE_gateway_token",
            "prompt=private",
        ] {
            assert!(!text.contains(raw), "{text}");
        }
    }
    let (records, skipped) = crate::store::local_usage::read_all().unwrap();
    assert_eq!(skipped, 0);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.request_id, id);
    assert_eq!(record.client, "persistence-fixture");
    assert_eq!(
        (
            record.input_tokens,
            record.output_tokens,
            record.cached_tokens,
            record.reasoning_tokens,
            record.latency_ms
        ),
        (13, 7, 3, 2, 42)
    );
    assert!(record.stream);
    assert!(!record.usage_unreported);
    assert_eq!(record.status, "success");
    {
        let _scope = super::super::request_runtime::RequestScope::enter(
            Instant::now() - Duration::from_secs(3),
            Duration::from_secs(2),
            8,
        );
        let binding =
            super::super::tests::binding("expired-fixture", "openai-chat", "FAKE_gateway_token");
        super::super::record_usage(
            &binding,
            "model",
            false,
            504,
            super::super::Usage::default(),
            true,
            3000,
        );
    }
    flush_for_test();
    let (records, _) = crate::store::local_usage::read_all().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].status, "failure");
    assert!(records[1].usage_unreported);
    let traces = std::fs::read_to_string(f.0.join("logs/ai-gateway-traces.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(traces.lines().last().unwrap()).unwrap();
    assert_eq!(last["trace"]["outcome"], "deadline");
    match previous {
        Some(v) => std::env::set_var("HIMIND_AGENT_HOME", v),
        None => std::env::remove_var("HIMIND_AGENT_HOME"),
    }
}

#[test]
fn disconnected_queue_and_oversize_usage_are_counted_without_sync_fallback() {
    let f = Fixture::new();
    let counters = Counters::default();
    let (sender, receiver) = mpsc::sync_channel(1);
    drop(receiver);
    let writer = Writer { sender };
    assert!(!writer.submit(
        record(f.destination(), Kind::Trace, b"{}\n".to_vec()),
        &counters
    ));
    assert_eq!(counters.unavailable.load(Ordering::Relaxed), 1);
    assert!(!f.0.join("logs").exists());
    let record: LocalUsageRecord = serde_json::from_value(serde_json::json!({
        "occurred_at":"2026-11-25T00:00:00Z","binding_id":"fixture","client":"fixture",
        "service":"fixture","model":"x".repeat(MAX_METADATA_BYTES+1),"protocol":"openai-chat",
    }))
    .unwrap();
    let before = COUNTERS.invalid.load(Ordering::Relaxed);
    usage(&record);
    assert!(COUNTERS.invalid.load(Ordering::Relaxed) > before);
}

fn observation_job(destination: Arc<Destination>, success: bool) -> Job {
    Job::Observation(ObservationJob {
        destination,
        success: success.then(|| ObservationSuccess {
            provider: "p".into(),
            protocol: "openai-responses".into(),
            feature: observations::Feature::ToolHistory,
        }),
        created: Instant::now(),
    })
}

#[test]
fn actual_observation_cold_and_held_or_poisoned_view_never_wait_or_read_disk() {
    let f = Fixture::new();
    let destination = f.destination();
    let counters = Arc::new(Counters::default());
    assert!(destination
        .observations
        .features("p", "openai-responses", &counters)
        .is_empty());
    assert_eq!(counters.observation_cold.load(Ordering::Relaxed), 1);
    assert!(!f.0.join(observations::STORE_FILE).exists());
    let writer = Writer::start(4, Arc::clone(&counters)).unwrap();
    writer.submit_job(observation_job(Arc::clone(&destination), false), &counters);
    writer.flush();
    assert_eq!(counters.observations_loaded.load(Ordering::Relaxed), 1);
    assert_eq!(counters.persisted.load(Ordering::Relaxed), 0);
    for _ in 0..2 {
        writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    }
    writer.flush();
    assert_eq!(
        destination
            .observations
            .features("p", "openai-responses", &counters),
        vec!["tool_history"]
    );
    let guard = destination.observations.0.lock().unwrap();
    let began = Instant::now();
    for _ in 0..1000 {
        assert!(destination
            .observations
            .features("p", "openai-responses", &counters)
            .is_empty());
    }
    assert!(began.elapsed() < Duration::from_millis(250));
    assert_eq!(counters.observation_contended.load(Ordering::Relaxed), 1000);
    writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    writer.flush(); // Worker cannot wait for the held view either.
    assert_eq!(counters.observation_publish_lost.load(Ordering::Relaxed), 1);
    drop(guard);
    let poisoned = Arc::clone(&destination);
    assert!(std::thread::spawn(move || {
        let _guard = poisoned.observations.0.lock().unwrap();
        panic!("fixture intentionally poisons observation view");
    })
    .join()
    .is_err());
    let began = Instant::now();
    assert!(destination
        .observations
        .features("p", "openai-responses", &counters)
        .is_empty());
    assert!(began.elapsed() < Duration::from_millis(100));
    assert_eq!(counters.observation_poisoned.load(Ordering::Relaxed), 1);
    writer.submit_job(observation_job(destination, true), &counters);
    writer.flush();
    assert_eq!(counters.observation_publish_lost.load(Ordering::Relaxed), 2);
    assert_eq!(counters.observations_updated.load(Ordering::Relaxed), 4);
    assert_eq!(counters.peak_active.load(Ordering::Relaxed), 1);
}

#[test]
fn actual_observation_file_lease_is_bounded_and_never_holds_the_view_mutex() {
    let f = Fixture::new();
    let destination = f.destination();
    let path = f.0.join(observations::STORE_FILE);
    let owner = atomic_file::lock(&path).unwrap();
    let counters = Arc::new(Counters::default());
    let writer = Writer::start(2, Arc::clone(&counters)).unwrap();
    let began = Instant::now();
    writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    assert!(began.elapsed() < Duration::from_millis(100));
    while counters.active.load(Ordering::Relaxed) == 0 {
        assert!(began.elapsed() < Duration::from_secs(1));
        std::thread::yield_now();
    }
    for _ in 0..100 {
        assert!(destination.observations.0.try_lock().is_ok());
    }
    writer.flush();
    assert_eq!(counters.failed.load(Ordering::Relaxed), 1);
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(!path.exists());
    use fs4::fs_std::FileExt;
    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(atomic_file::lock_path(&path))
        .unwrap();
    assert!(!probe.try_lock_exclusive().unwrap());
    drop(probe);
    drop(owner);
    for _ in 0..2 {
        writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    }
    writer.flush();
    assert_eq!(counters.persisted.load(Ordering::Relaxed), 2);
    assert_eq!(
        destination
            .observations
            .features("p", "openai-responses", &counters),
        vec!["tool_history"]
    );
    std::fs::write(&path, b"corrupt").unwrap();
    writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    writer.flush();
    assert_eq!(std::fs::read(path).unwrap(), b"corrupt");
    assert!(destination
        .observations
        .features("p", "openai-responses", &counters)
        .is_empty());
    assert_eq!(counters.failed.load(Ordering::Relaxed), 2);
}

#[test]
fn observations_and_telemetry_share_one_actual_worker_and_finite_queue() {
    let f = Fixture::new();
    let destination = f.destination();
    let counters = Arc::new(Counters::default());
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let processed = Arc::new(AtomicU64::new(0));
    let observed = Arc::clone(&processed);
    let mut first = true;
    let writer = Writer::spawn(2, move |_| {
        increment(&observed);
        if first {
            first = false;
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(3)).unwrap();
        }
    })
    .unwrap();
    assert!(writer.submit_job(observation_job(Arc::clone(&destination), true), &counters));
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(writer.submit_job(observation_job(Arc::clone(&destination), false), &counters));
    assert!(writer.submit(
        record(Arc::clone(&destination), Kind::Event, vec![]),
        &counters
    ));
    let began = Instant::now();
    for _ in 0..1000 {
        assert!(!writer.submit_job(observation_job(Arc::clone(&destination), true), &counters));
    }
    assert!(began.elapsed() < Duration::from_millis(250));
    assert_eq!(processed.load(Ordering::Relaxed), 1);
    assert_eq!(counters.full.load(Ordering::Relaxed), 1000);
    release.send(()).unwrap();
    writer.flush();
    assert_eq!(processed.load(Ordering::Relaxed), 3);
    assert!(!f.0.join(observations::STORE_FILE).exists());
}

#[test]
fn observation_jobs_and_memory_views_keep_captured_home_identity() {
    let _env = crate::store::paths::test_env_lock();
    let a = Fixture::new();
    let b = Fixture::new();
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
    std::env::set_var("HIMIND_AGENT_HOME", &a.0);
    let destination = Destination::capture().unwrap();
    let other = b.destination();
    let counters = Arc::new(Counters::default());
    let (started, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let worker_counters = Arc::clone(&counters);
    let mut first = true;
    let writer = Writer::spawn(4, move |job| {
        if first {
            first = false;
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        process(job, &worker_counters);
    })
    .unwrap();
    writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    writer.submit_job(observation_job(Arc::clone(&destination), true), &counters);
    std::env::set_var("HIMIND_AGENT_HOME", &b.0);
    release.send(()).unwrap();
    writer.flush();
    assert!(a.0.join(observations::STORE_FILE).exists());
    assert!(!b.0.join(observations::STORE_FILE).exists());
    assert_eq!(
        destination
            .observations
            .features("p", "openai-responses", &counters),
        vec!["tool_history"]
    );
    assert!(other
        .observations
        .features("p", "openai-responses", &counters)
        .is_empty());
    let reloaded = a.destination();
    writer.submit_job(observation_job(Arc::clone(&reloaded), false), &counters);
    writer.flush();
    assert_eq!(
        reloaded
            .observations
            .features("p", "openai-responses", &counters),
        vec!["tool_history"]
    );
    let mut expired = observation_job(other, true);
    if let Job::Observation(job) = &mut expired {
        job.created = Instant::now() - MAX_QUEUE_AGE;
    }
    writer.submit_job(expired, &counters);
    writer.flush();
    assert_eq!(counters.expired.load(Ordering::Relaxed), 1);
    assert!(!b.0.join(observations::STORE_FILE).exists());
}

#[test]
fn upstream_failure_event_records_safe_provider_diagnostics_only() {
    let f = Fixture::new();
    initialize();
    flush_for_test();
    let raw = br#"{"error":{"code":"access_denied","type":"permission_error","authorization":"Bearer FAKE_sk_secret","message":"PRIVATE_PROMPT"}}"#;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static(
            "Application/JSON; charset=PRIVATE_header_parameter",
        ),
    );
    headers.insert(
        "x-request-id",
        reqwest::header::HeaderValue::from_static("upstream-req-1234"),
    );
    let id;
    {
        let _scope = super::super::request_runtime::RequestScope::enter_with_destination(
            Instant::now(),
            Duration::from_secs(2),
            8,
            Arc::new(AtomicBool::new(false)),
            Some(f.destination()),
        );
        id = super::super::request_runtime::request_id();
        super::super::log_upstream_failure(403, &headers, raw);
    }
    flush_for_test();
    let persisted = std::fs::read_to_string(f.0.join("logs/ai-gateway-events.jsonl")).unwrap();
    assert_eq!(persisted.lines().count(), 1);
    let row: serde_json::Value = serde_json::from_str(persisted.trim()).unwrap();
    assert_eq!(row["schema"], 1);
    assert_eq!(row["request_id"], id);
    assert!(!id.is_empty());
    assert_eq!(
        row["event"],
        serde_json::json!({
            "code":"upstream_rejected",
            "status":403,
            "bytes":raw.len(),
            "classification":"forbidden",
            "content_type":"application/json",
            "upstream_request_id":"upstream-req-1234",
            "upstream_error_code":"access_denied",
            "upstream_error_type":"permission_error"
        })
    );
    for private in ["FAKE_", "PRIVATE_", "authorization", "Bearer"] {
        assert!(!persisted.contains(private), "{persisted}");
    }
}
