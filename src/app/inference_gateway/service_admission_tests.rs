use super::*;
use std::sync::mpsc;
use std::thread;
fn key(n: u8) -> Identity {
    Identity([n; 32])
}
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(3)
}
fn idle() -> AtomicBool {
    AtomicBool::new(false)
}
fn wait_queue(gate: &Gate, key: Identity, count: usize) {
    let until = deadline();
    while gate.counts(key).is_none_or(|(_, queued)| queued != count) {
        assert!(Instant::now() < until, "queue did not reach {count}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn identity_frames_service_and_credential_without_retaining_or_printing_secrets() {
    assert_eq!(identity("service", "key"), identity("service", "key"));
    assert_ne!(identity("service", "key"), identity("other", "key"));
    assert_ne!(identity("service", "key"), identity("service", "rotated"));
    assert_ne!(identity("a", "bc"), identity("ab", "c"));
    assert_eq!(
        format!("{:?}", identity("service", "secret")),
        "service-admission:<opaque>"
    );
}
#[test]
fn active_limit_is_per_identity_and_raii_releases_each_slot() {
    let gate = Gate::new(2, 0, 3, Duration::ZERO);
    let stop = idle();
    let a = gate.acquire(key(1), deadline(), &stop).unwrap();
    let b = gate.acquire(key(1), deadline(), &stop).unwrap();
    assert!(matches!(
        gate.acquire(key(1), deadline(), &stop),
        Err(Denied::Full)
    ));
    let c = gate.acquire(key(2), deadline(), &stop).unwrap();
    assert_eq!(gate.counts(key(1)), Some((2, 0)));
    drop(a);
    assert_eq!(gate.counts(key(1)), Some((1, 0)));
    drop((b, c));
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
}
#[test]
fn zero_queue_returns_immediately_without_a_waiting_ticket() {
    let gate = Gate::new(1, 0, 1, Duration::from_secs(1));
    let stop = idle();
    let _a = gate.acquire(key(1), deadline(), &stop).unwrap();
    let began = Instant::now();
    assert!(matches!(
        gate.acquire(key(1), deadline(), &stop),
        Err(Denied::Full)
    ));
    assert!(began.elapsed() < Duration::from_millis(100));
    assert_eq!(gate.counts(key(1)), Some((1, 0)));
}
#[test]
fn fifo_waiters_keep_order_and_queue_capacity_is_hard_bounded() {
    let gate = Arc::new(Gate::new(1, 2, 2, Duration::from_secs(2)));
    let stop = idle();
    let active = gate.acquire(key(1), deadline(), &stop).unwrap();
    let (order_tx, order_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let first = thread::spawn({
        let gate = Arc::clone(&gate);
        let tx = order_tx.clone();
        move || {
            let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
            tx.send(1).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    });
    wait_queue(&gate, key(1), 1);
    let second = thread::spawn({
        let gate = Arc::clone(&gate);
        move || {
            let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
            order_tx.send(2).unwrap();
        }
    });
    wait_queue(&gate, key(1), 2);
    assert!(matches!(
        gate.acquire(key(1), deadline(), &stop),
        Err(Denied::Full)
    ));
    drop(active);
    assert_eq!(order_rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    assert!(order_rx.try_recv().is_err());
    release_tx.send(()).unwrap();
    assert_eq!(order_rx.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
    first.join().unwrap();
    second.join().unwrap();
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
}
#[test]
fn cancelled_head_leaves_queue_and_does_not_strand_next_waiter() {
    let gate = Arc::new(Gate::new(1, 2, 1, Duration::from_secs(2)));
    let active = gate.acquire(key(1), deadline(), &idle()).unwrap();
    let cancel = Arc::new(idle());
    let first = thread::spawn({
        let gate = Arc::clone(&gate);
        let cancel = Arc::clone(&cancel);
        move || gate.acquire(key(1), deadline(), &cancel).unwrap_err()
    });
    wait_queue(&gate, key(1), 1);
    let second = thread::spawn({
        let gate = Arc::clone(&gate);
        move || {
            let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
        }
    });
    wait_queue(&gate, key(1), 2);
    cancel.store(true, Ordering::Release);
    assert_eq!(first.join().unwrap(), Denied::Cancelled);
    wait_queue(&gate, key(1), 1);
    drop(active);
    second.join().unwrap();
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
}
#[test]
fn queue_wait_limit_removes_timed_out_ticket() {
    let gate = Gate::new(1, 1, 1, Duration::from_millis(30));
    let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
    let began = Instant::now();
    assert!(matches!(
        gate.acquire(key(1), deadline(), &idle()),
        Err(Denied::WaitTimeout)
    ));
    assert!(began.elapsed() < Duration::from_millis(500));
    assert_eq!(gate.counts(key(1)), Some((1, 0)));
}
#[test]
fn original_request_deadline_wins_over_queue_wait_limit() {
    let gate = Gate::new(1, 1, 1, Duration::from_secs(2));
    let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
    let began = Instant::now();
    assert!(matches!(
        gate.acquire(key(1), Instant::now() + Duration::from_millis(30), &idle()),
        Err(Denied::Deadline)
    ));
    assert!(began.elapsed() < Duration::from_millis(500));
    assert_eq!(gate.counts(key(1)), Some((1, 0)));
}
#[test]
fn pre_cancelled_and_expired_admission_do_not_allocate_registry_entries() {
    let gate = Gate::new(1, 1, 1, Duration::from_secs(1));
    assert!(matches!(
        gate.acquire(key(1), deadline(), &AtomicBool::new(true)),
        Err(Denied::Cancelled)
    ));
    assert!(matches!(
        gate.acquire(key(2), Instant::now(), &idle()),
        Err(Denied::Deadline)
    ));
    assert!(gate.registry.lock().unwrap().entries.is_empty());
}
#[test]
fn registry_capacity_never_evicts_borrowed_buckets_and_can_reuse_idle_lru() {
    let gate = Gate::new(1, 1, 2, Duration::from_secs(1));
    let a = gate.acquire(key(1), deadline(), &idle()).unwrap();
    let b = gate.acquire(key(2), deadline(), &idle()).unwrap();
    assert!(matches!(
        gate.acquire(key(3), deadline(), &idle()),
        Err(Denied::Capacity)
    ));
    drop(a);
    let c = gate.acquire(key(3), deadline(), &idle()).unwrap();
    assert!(gate.counts(key(1)).is_none());
    assert_eq!(gate.counts(key(2)), Some((1, 0)));
    drop((b, c));
    assert_eq!(gate.registry.lock().unwrap().entries.len(), 2);
}
#[test]
fn poisoned_bucket_fails_closed_and_existing_permit_still_releases() {
    let gate = Gate::new(1, 1, 1, Duration::from_secs(1));
    let p = gate.acquire(key(1), deadline(), &idle()).unwrap();
    let bucket = Arc::clone(&p.bucket);
    assert!(std::panic::catch_unwind(|| {
        let _state = bucket.state.lock().unwrap();
        panic!("fixture poison");
    })
    .is_err());
    assert!(matches!(
        gate.acquire(key(1), deadline(), &idle()),
        Err(Denied::Unavailable)
    ));
    drop(p);
    assert_eq!(bucket.state.lock().unwrap_err().into_inner().active, 0);
}
#[test]
fn unwinding_sender_releases_occupancy() {
    let gate = Gate::new(1, 0, 1, Duration::ZERO);
    assert!(std::panic::catch_unwind(|| {
        let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
        panic!("fixture sender");
    })
    .is_err());
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
    assert!(gate.acquire(key(1), deadline(), &idle()).is_ok());
}
#[test]
fn parallel_callers_never_exceed_active_limit_or_leak_slots() {
    let gate = Arc::new(Gate::new(2, 16, 1, Duration::from_secs(2)));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut workers = Vec::new();
    for _ in 0..12 {
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        workers.push(thread::spawn(move || {
            for _ in 0..4 {
                let _p = gate.acquire(key(1), deadline(), &idle()).unwrap();
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(2));
                active.fetch_sub(1, Ordering::SeqCst);
            }
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= 2);
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[test]
fn default_limits_and_full_queue_rejection_remain_finite() {
    assert_eq!(
        (ACTIVE, QUEUED, IDENTITIES, WAIT, POLL),
        (
            4,
            8,
            256,
            Duration::from_millis(500),
            Duration::from_millis(10)
        )
    );
    let gate = Arc::new(Gate::new(
        ACTIVE,
        QUEUED,
        IDENTITIES,
        Duration::from_secs(2),
    ));
    let held: Vec<_> = (0..ACTIVE)
        .map(|_| gate.acquire(key(1), deadline(), &idle()).unwrap())
        .collect();
    let cancel = Arc::new(idle());
    let mut workers = Vec::new();
    for count in 1..=QUEUED {
        let observed = Arc::clone(&gate);
        let flag = Arc::clone(&cancel);
        workers.push(thread::spawn(move || {
            observed.acquire(key(1), deadline(), &flag).unwrap_err()
        }));
        wait_queue(&gate, key(1), count);
    }
    assert!(matches!(
        gate.acquire(key(1), deadline(), &idle()),
        Err(Denied::Full)
    ));
    cancel.store(true, Ordering::Release);
    for worker in workers {
        assert_eq!(worker.join().unwrap(), Denied::Cancelled);
    }
    assert_eq!(gate.counts(key(1)), Some((ACTIVE, 0)));
    drop(held);
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
}

#[test]
fn registry_does_not_evict_an_acquirer_before_it_reaches_the_bucket_lock() {
    let gate = Gate::new(1, 1, 1, Duration::from_secs(1));
    let borrowed = gate.bucket(key(1)).unwrap();
    assert!(matches!(
        gate.acquire(key(2), deadline(), &idle()),
        Err(Denied::Capacity)
    ));
    drop(borrowed);
    assert!(gate.acquire(key(2), deadline(), &idle()).is_ok());
}

#[test]
fn poisoned_registry_fails_closed_without_allocating_or_sending() {
    let gate = Gate::new(1, 1, 1, Duration::from_secs(1));
    assert!(std::panic::catch_unwind(|| {
        let _guard = gate.registry.lock().unwrap();
        panic!("fixture poison");
    })
    .is_err());
    assert!(matches!(
        gate.acquire(key(1), deadline(), &idle()),
        Err(Denied::Unavailable)
    ));
}

#[test]
fn observation_distinguishes_immediate_rejection_actual_queue_and_wait_completion() {
    let gate = Arc::new(Gate::new(1, 1, 1, Duration::from_millis(30)));
    let stop = idle();
    let (active, immediate) = gate.observe(key(1), deadline(), &stop);
    let active = active.unwrap();
    assert!(!immediate.queued && immediate.wait.is_zero());
    let (rejected, precancelled) = gate.observe(key(1), deadline(), &AtomicBool::new(true));
    assert!(matches!(rejected, Err(Denied::Cancelled)));
    assert!(!precancelled.queued && precancelled.wait.is_zero());
    let (expired, waited) = gate.observe(key(1), deadline(), &stop);
    assert!(matches!(expired, Err(Denied::WaitTimeout)));
    assert!(waited.queued && waited.wait >= Duration::from_millis(30));
    drop(active);
    let gate = Arc::new(Gate::new(1, 1, 1, Duration::from_secs(2)));
    let active = gate.acquire(key(1), deadline(), &stop).unwrap();
    let worker = thread::spawn({
        let gate = Arc::clone(&gate);
        move || gate.observe(key(1), deadline(), &idle())
    });
    wait_queue(&gate, key(1), 1);
    let (rejected, full) = gate.observe(key(1), deadline(), &stop);
    assert!(matches!(rejected, Err(Denied::Full)));
    assert!(!full.queued && full.wait.is_zero());
    drop(active);
    let (result, waited) = worker.join().unwrap();
    assert!(result.is_ok() && waited.queued);
    drop(result);
    assert_eq!(gate.counts(key(1)), Some((0, 0)));
}
