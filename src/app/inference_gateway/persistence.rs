//! Best-effort derived telemetry, never a durable transaction or billing receipt.
//! One actual worker owns at most one job, plus a finite nonblocking queue.
//! OS file I/O cannot be forcibly interrupted: a stalled call keeps that worker
//! occupied; it cannot create more workers, fallback writes, or an unbounded queue.
use super::request_trace::Trace;
use crate::store::{
    ai_capability_observations as observations, atomic_file, local_usage::LocalUsageRecord,
};
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const QUEUE_CAPACITY: usize = 64;
const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_METADATA_BYTES: usize = 256;
const MAX_PATH_UNITS: usize = 4096;
const LOCK_WAIT: Duration = Duration::from_millis(250);
const MAX_QUEUE_AGE: Duration = Duration::from_secs(2);
const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Destination {
    home: PathBuf,
    observations: ObservationView,
}

impl Destination {
    pub(super) fn capture() -> Option<Arc<Self>> {
        Self::at(crate::store::paths::agent_home())
    }

    fn at(home: PathBuf) -> Option<Arc<Self>> {
        if home.as_os_str().len() > MAX_PATH_UNITS || !home.is_absolute() {
            increment(&COUNTERS.invalid);
            return None;
        }
        Some(Arc::new(Self {
            home,
            observations: ObservationView::default(),
        }))
    }

    fn path(&self, kind: Kind) -> PathBuf {
        match kind {
            Kind::Usage => self.home.join("data/ai-usage-local.jsonl"),
            Kind::Trace => self.home.join("logs/ai-gateway-traces.jsonl"),
            Kind::Event => self.home.join("logs/ai-gateway-events.jsonl"),
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Usage,
    Trace,
    Event,
}

#[derive(Default)]
struct Counters {
    accepted: AtomicU64,
    full: AtomicU64,
    unavailable: AtomicU64,
    invalid: AtomicU64,
    expired: AtomicU64,
    persisted: AtomicU64,
    failed: AtomicU64,
    panicked: AtomicU64,
    trace_snapshot_lost: AtomicU64,
    trace_collection_losses: AtomicU64,
    metadata_shortened: AtomicU64,
    active: AtomicU64,
    peak_active: AtomicU64,
    observation_cold: AtomicU64,
    observation_contended: AtomicU64,
    observation_poisoned: AtomicU64,
    observation_publish_lost: AtomicU64,
    observations_loaded: AtomicU64,
    observations_updated: AtomicU64,
}

static COUNTERS: Counters = Counters {
    accepted: AtomicU64::new(0),
    full: AtomicU64::new(0),
    unavailable: AtomicU64::new(0),
    invalid: AtomicU64::new(0),
    expired: AtomicU64::new(0),
    persisted: AtomicU64::new(0),
    failed: AtomicU64::new(0),
    panicked: AtomicU64::new(0),
    trace_snapshot_lost: AtomicU64::new(0),
    trace_collection_losses: AtomicU64::new(0),
    metadata_shortened: AtomicU64::new(0),
    active: AtomicU64::new(0),
    peak_active: AtomicU64::new(0),
    observation_cold: AtomicU64::new(0),
    observation_contended: AtomicU64::new(0),
    observation_poisoned: AtomicU64::new(0),
    observation_publish_lost: AtomicU64::new(0),
    observations_loaded: AtomicU64::new(0),
    observations_updated: AtomicU64::new(0),
};

fn increment(value: &AtomicU64) {
    add(value, 1);
}
fn add(value: &AtomicU64, count: u64) {
    let _ = value.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        Some(n.saturating_add(count))
    });
}

impl Counters {
    fn snapshot(&self) -> serde_json::Value {
        let read = |n: &AtomicU64| n.load(Ordering::Relaxed);
        serde_json::json!({
            "queue_capacity": QUEUE_CAPACITY, "actual_worker_limit": 1,
            "max_record_bytes": MAX_RECORD_BYTES, "lock_wait_ms": LOCK_WAIT.as_millis(),
            "max_queue_age_ms": MAX_QUEUE_AGE.as_millis(),
            "accepted": read(&self.accepted), "dropped_full": read(&self.full),
            "unavailable": read(&self.unavailable), "invalid": read(&self.invalid),
            "expired": read(&self.expired), "persisted": read(&self.persisted),
            "failed": read(&self.failed), "panicked": read(&self.panicked),
            "trace_snapshot_lost": read(&self.trace_snapshot_lost),
            "trace_collection_losses": read(&self.trace_collection_losses),
            "metadata_shortened": read(&self.metadata_shortened),
            "active": read(&self.active), "peak_active": read(&self.peak_active),
            "observation_cold": read(&self.observation_cold),
            "observation_contended": read(&self.observation_contended),
            "observation_poisoned": read(&self.observation_poisoned),
            "observation_publish_lost": read(&self.observation_publish_lost),
            "observations_loaded": read(&self.observations_loaded),
            "observations_updated": read(&self.observations_updated),
        })
    }
}

pub(super) fn diagnostics() -> serde_json::Value {
    COUNTERS.snapshot()
}

#[derive(Debug, Default)]
struct ObservationView(std::sync::Mutex<Option<observations::Snapshot>>);

impl ObservationView {
    fn features(&self, provider: &str, protocol: &str, counters: &Counters) -> Vec<String> {
        match self.0.try_lock() {
            Ok(view) => match view.as_ref() {
                Some(snapshot) => snapshot.observed_features(provider, protocol),
                None => {
                    increment(&counters.observation_cold);
                    Vec::new()
                }
            },
            Err(std::sync::TryLockError::WouldBlock) => {
                increment(&counters.observation_contended);
                Vec::new()
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                increment(&counters.observation_poisoned);
                Vec::new()
            }
        }
    }

    fn publish(&self, snapshot: Option<observations::Snapshot>, counters: &Counters) {
        match self.0.try_lock() {
            Ok(mut view) => *view = snapshot,
            Err(_) => increment(&counters.observation_publish_lost),
        }
    }
}

struct ObservationSuccess {
    provider: String,
    protocol: String,
    feature: observations::Feature,
}

struct ObservationJob {
    destination: Arc<Destination>,
    success: Option<ObservationSuccess>,
    created: Instant,
}

fn submit_observation(destination: Option<Arc<Destination>>, success: Option<ObservationSuccess>) {
    let Some(destination) = destination else {
        return;
    };
    let Some(Some(writer)) = WRITER.get() else {
        increment(&COUNTERS.unavailable);
        return;
    };
    writer.submit_job(
        Job::Observation(ObservationJob {
            destination,
            success,
            created: Instant::now(),
        }),
        &COUNTERS,
    );
}

/// Listener startup submits one cold read. No foreground load, retry thread, or
/// fallback write if the shared finite queue/worker is unavailable.
pub(super) fn prime_observations(destination: Option<Arc<Destination>>) {
    submit_observation(destination, None);
}

pub(super) fn observed_features(provider: &str, protocol: &str) -> Vec<String> {
    if !observations::valid_identity(provider, protocol) {
        increment(&COUNTERS.invalid);
        return Vec::new();
    }
    super::request_runtime::persistence_destination()
        .map(|destination| {
            destination
                .observations
                .features(provider, protocol, &COUNTERS)
        })
        .unwrap_or_default()
}

pub(super) fn observation_success(provider: &str, protocol: &str, feature: &str) {
    let Some(feature) = observations::Feature::parse(feature) else {
        increment(&COUNTERS.invalid);
        return;
    };
    if !observations::valid_identity(provider, protocol) {
        increment(&COUNTERS.invalid);
        return;
    }
    submit_observation(
        super::request_runtime::persistence_destination(),
        Some(ObservationSuccess {
            provider: provider.to_string(),
            protocol: protocol.to_string(),
            feature,
        }),
    );
}

fn process_observation(job: ObservationJob, counters: &Counters) -> io::Result<bool> {
    let path = job.destination.home.join(observations::STORE_FILE);
    // The store's file lease is dropped before publishing the memory view.
    // No front-visible mutex is ever held across file IO or lock waits.
    let written = job.success.is_some();
    let result = match job.success {
        Some(success) => observations::record_success_at(
            &path,
            &success.provider,
            &success.protocol,
            success.feature,
        ),
        None => observations::load_at(&path),
    };
    match result {
        Ok(snapshot) => {
            job.destination
                .observations
                .publish(Some(snapshot), counters);
            increment(if written {
                &counters.observations_updated
            } else {
                &counters.observations_loaded
            });
            Ok(written)
        }
        Err(error) => {
            job.destination.observations.publish(None, counters);
            Err(error)
        }
    }
}

struct Record {
    destination: Arc<Destination>,
    kind: Kind,
    bytes: Vec<u8>,
    created: Instant,
}

enum Job {
    Record(Record),
    Observation(ObservationJob),
    ConversationTiming {
        destination: Arc<Destination>,
        sample: super::conversation_timing::Sample,
        created: Instant,
    },
    #[cfg(test)]
    Barrier(mpsc::Sender<()>),
}

struct Writer {
    sender: SyncSender<Job>,
}
static WRITER: OnceLock<Option<Writer>> = OnceLock::new();

impl Writer {
    #[cfg(test)]
    fn start(capacity: usize, counters: Arc<Counters>) -> io::Result<Self> {
        Self::spawn(capacity, move |record| process(record, &counters))
    }

    fn spawn(capacity: usize, mut persist: impl FnMut(Job) + Send + 'static) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        std::thread::Builder::new()
            .name("himind-gateway-persistence".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    match job {
                        #[cfg(test)]
                        Job::Barrier(done) => {
                            let _ = done.send(());
                        }
                        job => persist(job),
                    }
                }
            })?;
        Ok(Self { sender })
    }

    fn submit(&self, record: Record, counters: &Counters) -> bool {
        self.submit_job(Job::Record(record), counters)
    }

    fn submit_job(&self, job: Job, counters: &Counters) -> bool {
        match self.sender.try_send(job) {
            Ok(()) => {
                increment(&counters.accepted);
                true
            }
            Err(TrySendError::Full(_)) => {
                increment(&counters.full);
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                increment(&counters.unavailable);
                false
            }
        }
    }

    #[cfg(test)]
    fn flush(&self) {
        let until = Instant::now() + Duration::from_secs(5);
        let (done, receiver) = mpsc::channel();
        let mut job = Job::Barrier(done);
        loop {
            match self.sender.try_send(job) {
                Ok(()) => break,
                Err(TrySendError::Full(returned)) => {
                    assert!(
                        Instant::now() < until,
                        "persistence test drain queue stalled"
                    );
                    job = returned;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(TrySendError::Disconnected(_)) => panic!("persistence worker disconnected"),
            }
        }
        receiver
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap();
    }
}

/// Called before the listener accepts requests, never initialized on forwarding.
pub(super) fn initialize() {
    WRITER.get_or_init(|| Writer::spawn(QUEUE_CAPACITY, |record| process(record, &COUNTERS)).ok());
}

fn process(job: Job, counters: &Counters) {
    let created = match &job {
        Job::Record(record) => record.created,
        Job::Observation(job) => job.created,
        Job::ConversationTiming { created, .. } => *created,
        #[cfg(test)]
        Job::Barrier(done) => {
            let _ = done.send(());
            return;
        }
    };
    if created.elapsed() >= MAX_QUEUE_AGE {
        increment(&counters.expired);
        return;
    }
    counters.active.store(1, Ordering::Relaxed);
    counters.peak_active.store(1, Ordering::Relaxed);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let deadline = (Instant::now() + LOCK_WAIT).min(created + MAX_QUEUE_AGE);
        let _limit = atomic_file::LockWaitScope::enter(deadline, Arc::new(AtomicBool::new(false)));
        match job {
            Job::Record(record) => {
                let path = record.destination.path(record.kind);
                match record.kind {
                    Kind::Usage => {
                        crate::store::local_usage::append_serialized_at(&path, &record.bytes)
                            .map_err(|_| io::Error::other("gateway_usage_persistence_failed"))
                    }
                    Kind::Trace | Kind::Event => append_log(&path, &record.bytes, MAX_LOG_BYTES),
                }
                .map(|()| true)
            }
            Job::Observation(job) => process_observation(job, counters),
            Job::ConversationTiming {
                destination,
                sample,
                ..
            } => {
                let ledger = crate::store::local_runs::LocalRunLedger::new_best_effort(
                    destination
                        .home
                        .join(crate::store::local_runs::LOCAL_RUN_DB_FILE),
                );
                ledger
                    .record_conversation_timing(&sample)
                    .map_err(|_| io::Error::other("conversation_timing_persistence_failed"))
            }
            #[cfg(test)]
            Job::Barrier(_) => unreachable!(),
        }
    }));
    counters.active.store(0, Ordering::Relaxed);
    match result {
        Ok(Ok(true)) => increment(&counters.persisted),
        Ok(Ok(false)) => (),
        Ok(Err(_)) => increment(&counters.failed),
        Err(_) => increment(&counters.panicked),
    }
}

fn append_log(path: &Path, bytes: &[u8], max_bytes: u64) -> io::Result<()> {
    let _lock = atomic_file::lock(path)?;
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len().saturating_add(bytes.len() as u64) > max_bytes => {
            let previous = path.with_extension("jsonl.1");
            match std::fs::remove_file(&previous) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            std::fs::rename(path, previous)?;
        }
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

fn enqueue(destination: Option<Arc<Destination>>, kind: Kind, value: &impl Serialize) {
    let Some(destination) = destination else {
        return;
    };
    let Ok(mut bytes) = serde_json::to_vec(value) else {
        increment(&COUNTERS.invalid);
        return;
    };
    if bytes.len() >= MAX_RECORD_BYTES {
        increment(&COUNTERS.invalid);
        return;
    }
    bytes.push(b'\n');
    let Some(Some(writer)) = WRITER.get() else {
        increment(&COUNTERS.unavailable);
        return;
    };
    writer.submit(
        Record {
            destination,
            kind,
            bytes,
            created: Instant::now(),
        },
        &COUNTERS,
    );
}

pub(super) fn trace(destination: Option<Arc<Destination>>, trace: Option<Trace>) {
    let Some(trace) = trace else {
        increment(&COUNTERS.trace_snapshot_lost);
        return;
    };
    add(&COUNTERS.trace_collection_losses, trace.collection_losses());
    enqueue(
        destination,
        Kind::Trace,
        &serde_json::json!({"trace":trace,"persistence":diagnostics()}),
    );
}

pub(super) fn conversation_timing(
    destination: Option<Arc<Destination>>,
    sample: super::conversation_timing::Sample,
) {
    if let (Some(destination), Some(writer)) = (destination, WRITER.get().and_then(Option::as_ref))
    {
        writer.submit_job(
            Job::ConversationTiming {
                destination,
                sample,
                created: Instant::now(),
            },
            &COUNTERS,
        );
    }
}

/// Native usage aggregates retain their exact numeric fields. Oversize names
/// use a bounded prefix plus digest, with an explicit shortening counter.
pub(super) fn metadata(value: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut end = value.len().min(MAX_METADATA_BYTES);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = crate::approval::manager::redact_message(&value[..end]);
    if value.len() <= MAX_METADATA_BYTES {
        let mut end = prefix.len().min(MAX_METADATA_BYTES);
        while !prefix.is_char_boundary(end) {
            end -= 1;
        }
        return prefix[..end].to_string();
    }
    increment(&COUNTERS.metadata_shortened);
    // Do not scan an arbitrarily long value on the request thread.
    let digest = Sha256::digest(&value.as_bytes()[..end]);
    let mut keep = prefix.len().min(128);
    while !prefix.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{}~{:x}", &prefix[..keep], digest)
}

pub(super) fn usage(record: &LocalUsageRecord) {
    if [
        &record.occurred_at,
        &record.request_id,
        &record.binding_id,
        &record.client,
        &record.service,
        &record.profile_id,
        &record.model,
        &record.upstream_model,
        &record.protocol,
        &record.status,
    ]
    .iter()
    .any(|value| value.len() > MAX_METADATA_BYTES)
    {
        increment(&COUNTERS.invalid);
        return;
    }
    enqueue(
        super::request_runtime::persistence_destination(),
        Kind::Usage,
        record,
    );
}

#[derive(Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub(super) enum Event {
    ObservedPredegrade,
    ReasoningHistoryFallback,
    ToolMediaFallback,
    ToolHistoryFallback,
    ObservedCompatibilitySuccess,
    TransientRetry {
        status: u16,
        attempt: usize,
    },
    MediaNormalized,
    MediaWarning,
    InputTagsSanitized {
        count: usize,
    },
    OutputTagsSanitized {
        count: usize,
    },
    CompatibilityRejected,
    CompatibilityNormalized,
    CompatibilityDiagnostic {
        status: u16,
    },
    CompatibilityDetail,
    UpstreamRequestFailed,
    UpstreamRejected {
        status: u16,
        bytes: usize,
        classification: Option<super::request_policy::FailureClass>,
        content_type: Option<String>,
        upstream_request_id: Option<String>,
        upstream_error_code: Option<String>,
        upstream_error_type: Option<String>,
    },
    TransportOutcome {
        response_started: bool,
        client_io: bool,
    },
}

pub(super) fn event(event: Event) {
    enqueue(
        super::request_runtime::persistence_destination(),
        Kind::Event,
        &serde_json::json!({
            "schema":1, "occurred_at":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true),
            "request_id":super::request_runtime::request_id(), "event":event,
        }),
    );
}

#[cfg(test)]
pub(super) fn flush_for_test() {
    if let Some(Some(writer)) = WRITER.get() {
        writer.flush();
    }
}

#[cfg(test)]
#[path = "persistence_tests.rs"]
mod tests;
