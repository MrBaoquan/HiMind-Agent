use super::*;
use crate::app::inference_gateway::request_policy::StopReason;
use crate::app::inference_gateway::transport_runtime::{run, WaitError};
use std::sync::atomic::AtomicBool;
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn isolated(
    limit: usize,
    lookup: impl Fn(String) -> io::Result<Vec<SocketAddr>> + Send + Sync + 'static,
) -> Resolver {
    Resolver {
        jobs: Arc::new(Jobs::new(limit)),
        lookup: Arc::new(lookup),
    }
}
fn resolve(resolver: &Resolver) -> Result<Result<Addrs, BoxError>, WaitError> {
    run(
        resolver.resolve("fixture.invalid".parse().unwrap()),
        Instant::now() + Duration::from_secs(2),
        &AtomicBool::new(false),
    )
}
fn error(result: Result<Result<Addrs, BoxError>, WaitError>) -> BoxError {
    match result {
        Ok(Err(error)) => error,
        _ => panic!("expected a resolver error"),
    }
}
fn wait_until(mut condition: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(2);
    while !condition() {
        assert!(
            Instant::now() < until,
            "DNS fixture synchronization timed out"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn process_resolver_and_job_gate_are_shared_across_clients() {
    let first = resolver();
    let second = resolver();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(Arc::ptr_eq(&first.jobs, &second.jobs));
    assert_eq!(first.jobs.limit, 4);
    let jobs = Arc::new(Jobs::new(2));
    let a = jobs.acquire().unwrap();
    let b = jobs.acquire().unwrap();
    assert!(jobs.acquire().is_none());
    drop(a);
    assert!(jobs.acquire().is_some());
    drop(b);
    assert_eq!(jobs.active.load(Ordering::Acquire), 0);
}

#[test]
fn unpolled_and_pre_cancelled_resolution_submit_no_jobs() {
    let resolver = isolated(1, |_| panic!("unpolled lookup ran"));
    let before = submitted_count();
    drop(resolver.resolve("fixture.invalid".parse().unwrap()));
    assert_eq!(resolver.jobs.active.load(Ordering::Acquire), 0);
    let result = run(
        resolver.resolve("fixture.invalid".parse().unwrap()),
        Instant::now() + Duration::from_secs(1),
        &AtomicBool::new(true),
    );
    assert!(matches!(
        result,
        Err(WaitError::Stopped(StopReason::Cancelled))
    ));
    assert_eq!(submitted_count(), before);
    assert_eq!(resolver.jobs.active.load(Ordering::Acquire), 0);
}

#[test]
fn cancelled_waiters_do_not_release_actual_jobs_or_accumulate_a_dns_queue() {
    struct Release(Arc<(Mutex<bool>, Condvar)>);
    impl Release {
        fn release(&self) {
            *self.0 .0.lock().unwrap() = true;
            self.0 .1.notify_all();
        }
    }
    impl Drop for Release {
        fn drop(&mut self) {
            self.release();
        }
    }
    let release = Release(Arc::new((Mutex::new(false), Condvar::new())));
    let started = Arc::new(AtomicUsize::new(0));
    let resolver = isolated(MAX_JOBS, {
        let release = Arc::clone(&release.0);
        let started = Arc::clone(&started);
        move |_| {
            started.fetch_add(1, Ordering::SeqCst);
            let (lock, wake) = &*release;
            let (done, _) = wake
                .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(10), |done| !*done)
                .unwrap();
            if !*done {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fixture release timeout",
                ));
            }
            Ok(vec![SocketAddr::from(([127, 0, 0, 1], 0))])
        }
    });
    let before = submitted_count();
    for expected in 1..=MAX_JOBS {
        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = thread::spawn({
            let cancelled = Arc::clone(&cancelled);
            let started = Arc::clone(&started);
            move || {
                wait_until(|| started.load(Ordering::Acquire) >= expected);
                cancelled.store(true, Ordering::Release);
            }
        });
        let result = run(
            resolver.resolve("fixture.invalid".parse().unwrap()),
            Instant::now() + Duration::from_secs(2),
            &cancelled,
        );
        signal.join().unwrap();
        assert!(matches!(
            result,
            Err(WaitError::Stopped(StopReason::Cancelled))
        ));
        assert_eq!(resolver.jobs.active.load(Ordering::Acquire), expected);
    }
    for _ in 0..32 {
        let failure = error(resolve(&resolver));
        assert_eq!(local_failure(&*failure), Some(LocalFailure::Capacity));
    }
    assert_eq!(submitted_count() - before, MAX_JOBS);
    assert_eq!(started.load(Ordering::Acquire), MAX_JOBS);
    assert_eq!(resolver.jobs.active.load(Ordering::Acquire), MAX_JOBS);
    release.release();
    wait_until(|| resolver.jobs.active.load(Ordering::Acquire) == 0);
    let mut addresses = resolve(&resolver).unwrap().unwrap();
    assert_eq!(
        addresses.next(),
        Some(SocketAddr::from(([127, 0, 0, 1], 0)))
    );
    assert_eq!(resolver.jobs.active.load(Ordering::Acquire), 0);
}

#[test]
fn successful_and_os_failed_jobs_release_their_permits() {
    let success = isolated(1, |_| Ok(vec![SocketAddr::from(([127, 0, 0, 1], 0))]));
    let mut addresses = resolve(&success).unwrap().unwrap();
    assert!(addresses.next().is_some());
    assert_eq!(success.jobs.active.load(Ordering::Acquire), 0);
    let failed = isolated(1, |_| {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "gateway_dns_capacity",
        ))
    });
    let failure = error(resolve(&failed));
    assert_eq!(
        local_failure(&*failure),
        None,
        "OS text is never a typed local saturation"
    );
    assert_eq!(failed.jobs.active.load(Ordering::Acquire), 0);
}

#[test]
fn panicking_job_releases_permit_and_returns_a_safe_local_failure() {
    let resolver = isolated(1, |_| panic!("fixture lookup panic"));
    let failure = error(resolve(&resolver));
    assert_eq!(local_failure(&*failure), Some(LocalFailure::Unavailable));
    assert_eq!(failure.to_string(), "gateway_dns_worker_unavailable");
    assert_eq!(resolver.jobs.active.load(Ordering::Acquire), 0);
}

#[test]
fn local_failure_detection_is_typed_and_handles_io_wrappers() {
    for kind in [LocalFailure::Capacity, LocalFailure::Unavailable] {
        assert_eq!(local_failure(&kind), Some(kind));
        let wrapped = io::Error::other(io::Error::other(kind));
        assert_eq!(local_failure(&wrapped), Some(kind));
    }
    assert_eq!(
        local_failure(&io::Error::other("gateway_dns_capacity")),
        None
    );
}
