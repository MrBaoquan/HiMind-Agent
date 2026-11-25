//! Bounded, process-local route admission. Sorting only observes eligibility;
//! actual send admission owns a generation-tagged lease and a single probe.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_ROUTES: usize = 256;
const MAX_IDENTITY_BYTES: usize = 128;
const MAX_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const IDLE_RETENTION: Duration = Duration::from_secs(30 * 60);
const ABANDONED_PROBE_DELAY: Duration = Duration::from_secs(2);

/// Credential rotation gets a fresh circuit. Length framing avoids delimiter
/// collisions, and neither the key nor a credential-bearing URL is retained.
pub(crate) fn identity(
    service: &str,
    endpoint: &str,
    model: &str,
    protocol: &str,
    credential: &str,
) -> String {
    let mut hash = Sha256::new();
    for part in [
        service.trim(),
        endpoint.trim().trim_end_matches('/'),
        model.trim(),
        protocol.trim(),
        credential,
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    format!("route:{:x}", hash.finalize())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdmissionDenied {
    Cooling,
    ProbeBusy,
    Capacity,
    Unavailable,
    InvalidIdentity,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Outcome {
    /// A fully validated model response, or a definite non-health HTTP rejection
    /// such as 400/422. Receiving successful headers alone is insufficient.
    Healthy,
    Failure(Duration),
    /// Caller cancellation, a local failure, or an unfinished dropped lease.
    Abandoned,
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Closed,
    Open { until: Instant },
    HalfOpen,
}

struct Route {
    generation: u64,
    phase: Phase,
    in_flight: usize,
    last_used: Instant,
}

#[derive(Clone, Copy)]
struct Token {
    generation: u64,
    probe: bool,
}

struct Registry {
    routes: HashMap<String, Route>,
    generation: u64,
    capacity: usize,
}

impl Registry {
    fn new(capacity: usize) -> Self {
        Self {
            routes: HashMap::new(),
            generation: 0,
            capacity,
        }
    }

    fn next_generation(&mut self) -> Result<u64, AdmissionDenied> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(AdmissionDenied::Unavailable)?;
        Ok(self.generation)
    }

    fn make_room(&mut self, now: Instant) -> Result<(), AdmissionDenied> {
        if self.routes.len() < self.capacity {
            return Ok(());
        }
        // Never evict an in-flight lease, active probe, or unexpired cooldown.
        // Failed routes are retained well beyond the longest cooldown; only an
        // idle expired entry may age out, so churn cannot immediately reset it.
        let victim = self
            .routes
            .iter()
            .filter(|(_, route)| {
                route.in_flight == 0
                    && match route.phase {
                        Phase::Closed => true,
                        Phase::Open { until } => {
                            now >= until
                                && now.saturating_duration_since(route.last_used) >= IDLE_RETENTION
                        }
                        Phase::HalfOpen => false,
                    }
            })
            .min_by_key(|(_, route)| route.last_used)
            .map(|(key, _)| key.clone());
        if let Some(key) = victim {
            self.routes.remove(&key);
            Ok(())
        } else {
            Err(AdmissionDenied::Capacity)
        }
    }

    fn admit_at(&mut self, key: &str, now: Instant) -> Result<Token, AdmissionDenied> {
        if key.is_empty() || key.len() > MAX_IDENTITY_BYTES {
            return Err(AdmissionDenied::InvalidIdentity);
        }
        if self.generation == u64::MAX {
            return Err(AdmissionDenied::Unavailable);
        }
        if !self.routes.contains_key(key) {
            self.make_room(now)?;
            let generation = self.next_generation()?;
            self.routes.insert(
                key.to_owned(),
                Route {
                    generation,
                    phase: Phase::Closed,
                    in_flight: 0,
                    last_used: now,
                },
            );
        }
        let phase = self.routes[key].phase;
        let probe = match phase {
            Phase::Closed => false,
            Phase::Open { until } if now < until => return Err(AdmissionDenied::Cooling),
            Phase::Open { .. } => true,
            Phase::HalfOpen => return Err(AdmissionDenied::ProbeBusy),
        };
        let generation = if probe {
            self.next_generation()?
        } else {
            self.routes[key].generation
        };
        let route = self.routes.get_mut(key).expect("admitted route");
        route.in_flight = route
            .in_flight
            .checked_add(1)
            .ok_or(AdmissionDenied::Unavailable)?;
        route.generation = generation;
        if probe {
            route.phase = Phase::HalfOpen;
        }
        route.last_used = now;
        Ok(Token { generation, probe })
    }

    fn finish_at(&mut self, key: &str, token: Token, outcome: Outcome, now: Instant) -> bool {
        let Some(route) = self.routes.get_mut(key) else {
            return false;
        };
        route.in_flight = route.in_flight.saturating_sub(1);
        route.last_used = now;
        if route.generation != token.generation {
            return false;
        }
        let cooldown = match outcome {
            Outcome::Healthy => {
                route.phase = Phase::Closed;
                return true;
            }
            Outcome::Failure(delay) => delay.min(MAX_COOLDOWN),
            Outcome::Abandoned if token.probe => ABANDONED_PROBE_DELAY,
            Outcome::Abandoned => return true,
        };
        // A checked global generation prevents an evicted/recreated entry from
        // matching an old token (ABA). Exhaustion also denies new admission.
        let generation = match self.next_generation() {
            Ok(generation) => generation,
            Err(_) => u64::MAX,
        };
        let route = self.routes.get_mut(key).expect("finishing route");
        route.generation = generation;
        route.phase = Phase::Open {
            until: now.checked_add(cooldown).unwrap_or(now + MAX_COOLDOWN),
        };
        true
    }

    fn snapshot_at(&self, keys: &[String], now: Instant) -> Vec<bool> {
        keys.iter().map(|key| self.eligible_at(key, now)).collect()
    }

    fn eligible_at(&self, key: &str, now: Instant) -> bool {
        match self.routes.get(key).map(|route| route.phase) {
            None | Some(Phase::Closed) => true,
            Some(Phase::Open { until }) => now >= until,
            Some(Phase::HalfOpen) => false,
        }
    }
}

type SharedRegistry = Arc<Mutex<Registry>>;
static HEALTH: OnceLock<SharedRegistry> = OnceLock::new();

fn health() -> &'static SharedRegistry {
    HEALTH.get_or_init(|| Arc::new(Mutex::new(Registry::new(MAX_ROUTES))))
}

pub(crate) struct RoutePermit {
    registry: SharedRegistry,
    key: String,
    token: Option<Token>,
}

impl RoutePermit {
    pub(crate) fn finish(mut self, outcome: Outcome) -> bool {
        self.complete_at(outcome, Instant::now())
    }

    fn complete_at(&mut self, outcome: Outcome, now: Instant) -> bool {
        let Some(token) = self.token.take() else {
            return false;
        };
        self.registry
            .lock()
            .map(|mut registry| registry.finish_at(&self.key, token, outcome, now))
            .unwrap_or(false)
    }
}

impl Drop for RoutePermit {
    fn drop(&mut self) {
        self.complete_at(Outcome::Abandoned, Instant::now());
    }
}

fn admit_at(
    registry: &SharedRegistry,
    key: &str,
    now: Instant,
) -> Result<RoutePermit, AdmissionDenied> {
    let token = registry
        .lock()
        .map_err(|_| AdmissionDenied::Unavailable)?
        .admit_at(key, now)?;
    Ok(RoutePermit {
        registry: Arc::clone(registry),
        key: key.to_owned(),
        token: Some(token),
    })
}

pub(crate) fn admit(key: &str) -> Result<RoutePermit, AdmissionDenied> {
    admit_at(health(), key, Instant::now())
}

/// One mutex read and one monotonic instant for the whole priority decision.
/// This observes expiry without changing generation, phase, or probe ownership.
pub(crate) fn eligibility_snapshot(keys: &[String]) -> Vec<bool> {
    health()
        .lock()
        .map(|registry| registry.snapshot_at(keys, Instant::now()))
        .unwrap_or_else(|_| vec![false; keys.len()])
}

/// Read-only priority hint, never a reservation or a half-open state transition.
pub(crate) fn is_healthy(key: &str) -> bool {
    health()
        .lock()
        .map(|registry| registry.eligible_at(key, Instant::now()))
        .unwrap_or(false)
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    if let Ok(mut registry) = health().lock() {
        registry.routes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(capacity: usize) -> SharedRegistry {
        Arc::new(Mutex::new(Registry::new(capacity)))
    }
    fn finish(mut permit: RoutePermit, outcome: Outcome, now: Instant) -> bool {
        permit.complete_at(outcome, now)
    }
    fn open(registry: &SharedRegistry, key: &str, now: Instant) {
        assert!(finish(
            admit_at(registry, key, now).unwrap(),
            Outcome::Failure(Duration::from_secs(2)),
            now
        ));
    }

    #[test]
    fn closed_accepts_parallel_requests_but_old_success_cannot_clear_failure() {
        let registry = registry(4);
        let now = Instant::now();
        let first = admit_at(&registry, "route", now).unwrap();
        let old = admit_at(&registry, "route", now).unwrap();
        assert!(finish(first, Outcome::Failure(Duration::from_secs(2)), now));
        assert!(!finish(old, Outcome::Healthy, now));
        assert!(matches!(
            admit_at(&registry, "route", now),
            Err(AdmissionDenied::Cooling)
        ));
        assert_eq!(registry.lock().unwrap().routes["route"].in_flight, 0);
    }

    #[test]
    fn cooldown_expiry_admits_exactly_one_probe_and_success_recovers() {
        let registry = registry(4);
        let now = Instant::now();
        open(&registry, "route", now);
        assert!(matches!(
            admit_at(&registry, "route", now + Duration::from_millis(1999)),
            Err(AdmissionDenied::Cooling)
        ));
        let later = now + Duration::from_secs(2);
        let probe = admit_at(&registry, "route", later).unwrap();
        assert!(matches!(
            admit_at(&registry, "route", later),
            Err(AdmissionDenied::ProbeBusy)
        ));
        assert!(finish(probe, Outcome::Healthy, later));
        let ordinary = admit_at(&registry, "route", later).unwrap();
        assert!(!ordinary.token.unwrap().probe);
    }

    #[test]
    fn failed_probe_reopens_and_next_cooldown_still_has_one_probe() {
        let registry = registry(4);
        let now = Instant::now();
        open(&registry, "route", now);
        let later = now + Duration::from_secs(2);
        let probe = admit_at(&registry, "route", later).unwrap();
        finish(probe, Outcome::Failure(Duration::from_secs(5)), later);
        assert!(matches!(
            admit_at(&registry, "route", later + Duration::from_secs(4)),
            Err(AdmissionDenied::Cooling)
        ));
        let probe = admit_at(&registry, "route", later + Duration::from_secs(5)).unwrap();
        assert!(probe.token.unwrap().probe);
    }

    #[test]
    fn abandoned_probe_releases_ownership_with_a_short_cooldown() {
        let registry = registry(4);
        let now = Instant::now();
        open(&registry, "route", now);
        let later = now + Duration::from_secs(2);
        let probe = admit_at(&registry, "route", later).unwrap();
        finish(probe, Outcome::Abandoned, later);
        assert!(matches!(
            admit_at(&registry, "route", later),
            Err(AdmissionDenied::Cooling)
        ));
        assert!(
            admit_at(&registry, "route", later + ABANDONED_PROBE_DELAY)
                .unwrap()
                .token
                .unwrap()
                .probe
        );
    }

    #[test]
    fn old_failure_cannot_reopen_a_successfully_recovered_generation() {
        let registry = registry(4);
        let now = Instant::now();
        let old = admit_at(&registry, "route", now).unwrap();
        open(&registry, "route", now);
        let later = now + Duration::from_secs(2);
        finish(
            admit_at(&registry, "route", later).unwrap(),
            Outcome::Healthy,
            later,
        );
        assert!(!finish(
            old,
            Outcome::Failure(Duration::from_secs(5)),
            later
        ));
        assert!(registry.lock().unwrap().eligible_at("route", later));
    }

    #[test]
    fn priority_checks_never_take_probe_or_mutate_state() {
        let registry = registry(4);
        let now = Instant::now();
        open(&registry, "route", now);
        let later = now + Duration::from_secs(2);
        for _ in 0..100 {
            assert!(registry.lock().unwrap().eligible_at("route", later));
        }
        assert!(matches!(
            registry.lock().unwrap().routes["route"].phase,
            Phase::Open { .. }
        ));
        assert!(
            admit_at(&registry, "route", later)
                .unwrap()
                .token
                .unwrap()
                .probe
        );
    }

    #[test]
    fn capacity_cannot_evict_active_lease_probe_or_cooldown() {
        let registry = registry(1);
        let now = Instant::now();
        let active = admit_at(&registry, "a", now).unwrap();
        assert!(matches!(
            admit_at(&registry, "b", now),
            Err(AdmissionDenied::Capacity)
        ));
        finish(active, Outcome::Failure(Duration::from_secs(2)), now);
        assert!(matches!(
            admit_at(&registry, "b", now),
            Err(AdmissionDenied::Capacity)
        ));
        let later = now + Duration::from_secs(2);
        let probe = admit_at(&registry, "a", later).unwrap();
        assert!(matches!(
            admit_at(&registry, "b", later),
            Err(AdmissionDenied::Capacity)
        ));
        finish(probe, Outcome::Healthy, later);
        assert!(admit_at(&registry, "b", later).is_ok());
        assert_eq!(registry.lock().unwrap().routes.len(), 1);
    }

    #[test]
    fn idle_expired_failures_age_out_but_churn_cannot_reset_recent_failures() {
        let registry = registry(1);
        let now = Instant::now();
        open(&registry, "a", now);
        assert!(matches!(
            admit_at(&registry, "b", now + Duration::from_secs(3)),
            Err(AdmissionDenied::Capacity)
        ));
        assert!(admit_at(&registry, "b", now + IDLE_RETENTION).is_ok());
    }

    #[test]
    fn recreation_never_reuses_generation_and_inflight_entries_are_pinned() {
        let registry = registry(1);
        let now = Instant::now();
        let first = admit_at(&registry, "a", now).unwrap();
        let generation = first.token.unwrap().generation;
        finish(first, Outcome::Healthy, now);
        finish(
            admit_at(&registry, "b", now).unwrap(),
            Outcome::Healthy,
            now,
        );
        let new = admit_at(&registry, "a", now).unwrap();
        assert!(new.token.unwrap().generation > generation);
        assert!(matches!(
            admit_at(&registry, "b", now + IDLE_RETENTION),
            Err(AdmissionDenied::Capacity)
        ));
    }

    #[test]
    fn credential_and_endpoint_identity_are_framed_and_never_plaintext() {
        let first = identity(
            "custom:a",
            "https://user:secret@host/v1/",
            "model",
            "chat",
            "api-secret",
        );
        assert_eq!(first.len(), 70);
        assert!(!first.contains("secret"));
        assert_ne!(
            first,
            identity(
                "custom:a",
                "https://user:secret@host/v1/",
                "model",
                "chat",
                "rotated"
            )
        );
        assert_ne!(
            identity("a|b", "c", "m", "p", "k"),
            identity("a", "b|c", "m", "p", "k")
        );
        assert_eq!(
            identity("a", "http://host/v1/", "m", "p", "k"),
            identity("a", "http://host/v1", "m", "p", "k")
        );
    }

    #[test]
    fn malformed_identity_and_generation_exhaustion_fail_closed() {
        let registry = registry(2);
        let now = Instant::now();
        for key in ["".to_string(), "x".repeat(MAX_IDENTITY_BYTES + 1)] {
            assert!(matches!(
                admit_at(&registry, &key, now),
                Err(AdmissionDenied::InvalidIdentity)
            ));
        }
        registry.lock().unwrap().generation = u64::MAX;
        assert!(matches!(
            admit_at(&registry, "a", now),
            Err(AdmissionDenied::Unavailable)
        ));
    }

    #[test]
    fn cooldown_is_bounded_and_probe_drop_is_not_a_permanent_wedge() {
        let registry = registry(2);
        let now = Instant::now();
        finish(
            admit_at(&registry, "a", now).unwrap(),
            Outcome::Failure(Duration::MAX),
            now,
        );
        assert!(matches!(
            admit_at(
                &registry,
                "a",
                now + MAX_COOLDOWN - Duration::from_millis(1)
            ),
            Err(AdmissionDenied::Cooling)
        ));
        let probe = admit_at(&registry, "a", now + MAX_COOLDOWN).unwrap();
        drop(probe);
        let Phase::Open { until } = registry.lock().unwrap().routes["a"].phase else {
            panic!("probe was not released");
        };
        assert!(matches!(
            admit_at(&registry, "a", Instant::now()),
            Err(AdmissionDenied::Cooling)
        ));
        assert!(
            admit_at(&registry, "a", until)
                .unwrap()
                .token
                .unwrap()
                .probe
        );
    }
}

#[cfg(test)]
mod concurrent_tests {
    use super::*;
    #[test]
    fn simultaneous_expiry_allows_one_probe_until_its_lease_finishes() {
        let registry = Arc::new(Mutex::new(Registry::new(2)));
        let now = Instant::now();
        admit_at(&registry, "route", now)
            .unwrap()
            .finish(Outcome::Failure(Duration::ZERO));
        let barrier = Arc::new(std::sync::Barrier::new(17));
        let workers = (0..16)
            .map(|_| {
                let registry = Arc::clone(&registry);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    admit_at(&registry, "route", Instant::now())
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(AdmissionDenied::ProbeBusy)))
                .count(),
            15
        );
        let probe = results.into_iter().find_map(Result::ok).unwrap();
        assert!(probe.finish(Outcome::Healthy));
        assert!(admit_at(&registry, "route", Instant::now()).is_ok());
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn batch_uses_one_expiry_instant_and_never_reserves_probe() {
        let registry = Arc::new(Mutex::new(Registry::new(2)));
        let now = Instant::now();
        let mut failed = admit_at(&registry, "a", now).unwrap();
        failed.complete_at(Outcome::Failure(Duration::from_secs(2)), now);
        let keys = vec!["a".to_string(); 1000];
        assert_eq!(
            registry.lock().unwrap().snapshot_at(&keys, now),
            vec![false; 1000]
        );
        let expiry = now + Duration::from_secs(2);
        assert_eq!(
            registry.lock().unwrap().snapshot_at(&keys, expiry),
            vec![true; 1000]
        );
        let probe = admit_at(&registry, "a", expiry).unwrap();
        assert!(probe.token.unwrap().probe);
        assert_eq!(
            registry.lock().unwrap().snapshot_at(&keys, expiry),
            vec![false; 1000]
        );
        probe.finish(Outcome::Healthy);
    }

    #[test]
    fn public_snapshot_observes_duplicate_and_unknown_keys_without_admission() {
        let key = identity(
            "snapshot-fixture",
            "https://snapshot.invalid",
            "m",
            "p",
            "fixture-key",
        );
        let unknown = identity(
            "snapshot-fixture",
            "https://snapshot.invalid",
            "m",
            "p",
            "rotated-key",
        );
        admit(&key)
            .unwrap()
            .finish(Outcome::Failure(Duration::ZERO));
        let keys = vec![key.clone(), unknown.clone(), key.clone()];
        assert_eq!(eligibility_snapshot(&keys), vec![true, true, true]);
        let probe = admit(&key).unwrap();
        assert!(probe.token.unwrap().probe);
        assert_eq!(eligibility_snapshot(&keys), vec![false, true, false]);
        probe.finish(Outcome::Healthy);
        assert_eq!(eligibility_snapshot(&keys), vec![true, true, true]);
    }
}
