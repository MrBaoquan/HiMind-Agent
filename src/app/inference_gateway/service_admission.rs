//! Bounded, process-wide service/credential occupancy. No keys or payloads are
//! retained; local congestion is neither provider failure nor fallback consent.
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const ACTIVE: usize = 4;
const QUEUED: usize = 8;
const IDENTITIES: usize = 256;
const WAIT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity([u8; 32]);
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("service-admission:<opaque>")
    }
}
fn identity(service: &str, credential: &str) -> Identity {
    let mut hash = Sha256::new();
    for value in [
        b"service-admission-v1".as_slice(),
        service.as_bytes(),
        credential.as_bytes(),
    ] {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value);
    }
    Identity(hash.finalize().into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Denied {
    Full,
    WaitTimeout,
    Capacity,
    Cancelled,
    Deadline,
    Unavailable,
}

#[derive(Clone, Copy)]
struct Limits {
    active: usize,
    queued: usize,
    wait: Duration,
}
#[derive(Debug)]
struct Counts {
    active: usize,
    queue: VecDeque<u64>,
    next: u64,
}
struct Bucket {
    state: Mutex<Counts>,
    wake: Condvar,
    limits: Limits,
}

fn stopped(deadline: Instant, cancelled: &AtomicBool) -> Option<Denied> {
    if cancelled.load(Ordering::Acquire) {
        Some(Denied::Cancelled)
    } else if Instant::now() >= deadline {
        Some(Denied::Deadline)
    } else {
        None
    }
}

impl Bucket {
    fn new(limits: Limits) -> Self {
        Self {
            state: Mutex::new(Counts {
                active: 0,
                queue: VecDeque::new(),
                next: 0,
            }),
            wake: Condvar::new(),
            limits,
        }
    }
    fn acquire(
        self: Arc<Self>,
        deadline: Instant,
        cancelled: &AtomicBool,
        queued_at: &mut Option<Instant>,
    ) -> Result<Permit, Denied> {
        let mut state = self.state.lock().map_err(|_| Denied::Unavailable)?;
        if let Some(reason) = stopped(deadline, cancelled) {
            return Err(reason);
        }
        if state.active < self.limits.active && state.queue.is_empty() {
            state.active += 1;
            drop(state);
            return Ok(Permit { bucket: self });
        }
        if state.queue.len() >= self.limits.queued {
            return Err(Denied::Full);
        }
        let ticket = state.next;
        state.next = state.next.checked_add(1).ok_or(Denied::Unavailable)?;
        let wait_until = Instant::now()
            .checked_add(self.limits.wait)
            .unwrap_or(deadline)
            .min(deadline);
        *queued_at = Some(Instant::now());
        state.queue.push_back(ticket);
        loop {
            let reason = stopped(deadline, cancelled)
                .or_else(|| (Instant::now() >= wait_until).then_some(Denied::WaitTimeout));
            if let Some(reason) = reason {
                state.queue.retain(|queued| *queued != ticket);
                drop(state);
                self.wake.notify_all();
                return Err(reason);
            }
            if state.active < self.limits.active && state.queue.front() == Some(&ticket) {
                state.queue.pop_front();
                state.active += 1;
                drop(state);
                self.wake.notify_all();
                return Ok(Permit { bucket: self });
            }
            let delay = POLL.min(wait_until.saturating_duration_since(Instant::now()));
            state = match self.wake.wait_timeout(state, delay) {
                Ok((state, _)) => state,
                Err(poisoned) => {
                    let (mut state, _) = poisoned.into_inner();
                    state.queue.retain(|queued| *queued != ticket);
                    drop(state);
                    self.wake.notify_all();
                    return Err(Denied::Unavailable);
                }
            };
        }
    }
}

pub(super) struct Permit {
    bucket: Arc<Bucket>,
}
impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("service-permit:<opaque>")
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        // A poisoned bucket stays closed to new admissions, but existing owners
        // must still release counters and wake every waiter to fail promptly.
        let mut state = self
            .bucket
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = state.active.saturating_sub(1);
        drop(state);
        self.bucket.wake.notify_all();
    }
}

struct Entry {
    identity: Identity,
    bucket: Arc<Bucket>,
    last_used: u64,
}
struct Registry {
    entries: Vec<Entry>,
    sequence: u64,
}
struct Gate {
    registry: Mutex<Registry>,
    capacity: usize,
    limits: Limits,
}
impl Gate {
    fn new(active: usize, queued: usize, capacity: usize, wait: Duration) -> Self {
        assert!(active > 0 && capacity > 0);
        Self {
            registry: Mutex::new(Registry {
                entries: Vec::new(),
                sequence: 0,
            }),
            capacity,
            limits: Limits {
                active,
                queued,
                wait,
            },
        }
    }
    fn bucket(&self, identity: Identity) -> Result<Arc<Bucket>, Denied> {
        let mut registry = self.registry.lock().map_err(|_| Denied::Unavailable)?;
        registry.sequence = registry
            .sequence
            .checked_add(1)
            .ok_or(Denied::Unavailable)?;
        let sequence = registry.sequence;
        if let Some(entry) = registry
            .entries
            .iter_mut()
            .find(|entry| entry.identity == identity)
        {
            entry.last_used = sequence;
            return Ok(Arc::clone(&entry.bucket));
        }
        let retired = if registry.entries.len() >= self.capacity {
            // Every queued/acquiring/active owner borrows an Arc. A registry-only
            // bucket has no active permit or waiting ticket and is safe to evict.
            let index = registry
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| Arc::strong_count(&entry.bucket) == 1)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(index, _)| index)
                .ok_or(Denied::Capacity)?;
            Some(registry.entries.swap_remove(index))
        } else {
            None
        };
        let bucket = Arc::new(Bucket::new(self.limits));
        registry.entries.push(Entry {
            identity,
            bucket: Arc::clone(&bucket),
            last_used: sequence,
        });
        drop(registry);
        drop(retired);
        Ok(bucket)
    }
    #[cfg(test)]
    fn acquire(
        &self,
        identity: Identity,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Permit, Denied> {
        self.observe(identity, deadline, cancelled).0
    }
    fn observe(
        &self,
        identity: Identity,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> (Result<Permit, Denied>, Observation) {
        let mut queued_at = None;
        let result = (|| {
            if let Some(reason) = stopped(deadline, cancelled) {
                return Err(reason);
            }
            self.bucket(identity)?
                .acquire(deadline, cancelled, &mut queued_at)
        })();
        let observation = Observation {
            queued: queued_at.is_some(),
            wait: queued_at.map_or(Duration::ZERO, |at| at.elapsed()),
        };
        (result, observation)
    }
    #[cfg(test)]
    fn counts(&self, identity: Identity) -> Option<(usize, usize)> {
        let registry = self.registry.lock().unwrap();
        let bucket = &registry
            .entries
            .iter()
            .find(|entry| entry.identity == identity)?
            .bucket;
        let state = bucket.state.lock().unwrap();
        Some((state.active, state.queue.len()))
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) struct Observation {
    pub(super) queued: bool,
    pub(super) wait: Duration,
}

static GATE: OnceLock<Gate> = OnceLock::new();
pub(super) fn observe(
    service: &str,
    credential: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> (Result<Permit, Denied>, Observation) {
    GATE.get_or_init(|| Gate::new(ACTIVE, QUEUED, IDENTITIES, WAIT))
        .observe(identity(service, credential), deadline, cancelled)
}

#[cfg(test)]
pub(super) fn acquire(
    service: &str,
    credential: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Permit, Denied> {
    observe(service, credential, deadline, cancelled).0
}
#[cfg(test)]
pub(super) fn counts(service: &str, credential: &str) -> Option<(usize, usize)> {
    GATE.get()?.counts(identity(service, credential))
}

#[cfg(test)]
#[path = "service_admission_tests.rs"]
mod tests;
