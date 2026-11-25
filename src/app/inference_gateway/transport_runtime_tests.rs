use super::*;
use std::sync::Arc;
use std::thread;

#[test]
fn finite_executor_settings_and_no_queue_operation_capacity() {
    assert_eq!(
        (WORKERS, BLOCKING_WORKERS, POLLERS, CANCEL_POLL),
        (2, 4, 64, Duration::from_millis(10))
    );
    let occupancy = Occupancy::new(2);
    let first = occupancy.acquire().unwrap();
    let second = occupancy.acquire().unwrap();
    assert!(occupancy.acquire().is_none());
    drop(first);
    assert!(occupancy.acquire().is_some());
    drop(second);
    assert_eq!(occupancy.active.load(Ordering::Acquire), 0);
}

#[test]
fn cancelled_future_is_dropped_before_run_returns_and_operation_is_released() {
    struct Pending(Arc<AtomicBool>);
    impl Future for Pending {
        type Output = ();
        fn poll(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<()> {
            Poll::Pending
        }
    }
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));
    let observed = pending_count();
    let worker = thread::spawn({
        let cancel = Arc::clone(&cancel);
        move || {
            let until = Instant::now() + Duration::from_secs(2);
            while pending_count() == observed {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
            cancel.store(true, Ordering::Release);
        }
    });
    assert_eq!(
        run(
            Pending(Arc::clone(&dropped)),
            Instant::now() + Duration::from_secs(3),
            &cancel
        ),
        Err(WaitError::Stopped(StopReason::Cancelled))
    );
    worker.join().unwrap();
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(ACTIVE.active.load(Ordering::Acquire), 0);
}

#[test]
fn pre_cancelled_or_expired_work_is_never_polled() {
    for cancelled in [false, true] {
        let work = poll_fn(|_| -> Poll<()> { panic!("stopped work was polled") });
        let until = if cancelled {
            Instant::now() + Duration::from_secs(1)
        } else {
            Instant::now()
        };
        assert_eq!(
            run(work, until, &AtomicBool::new(cancelled)),
            Err(WaitError::Stopped(if cancelled {
                StopReason::Cancelled
            } else {
                StopReason::Deadline
            }))
        );
    }
}

#[test]
fn original_deadline_drops_pending_work_without_a_detached_task() {
    let start = Instant::now();
    assert_eq!(
        run(
            std::future::pending::<()>(),
            start + Duration::from_millis(30),
            &AtomicBool::new(false)
        ),
        Err(WaitError::Stopped(StopReason::Deadline))
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(ACTIVE.active.load(Ordering::Acquire), 0);
}

#[test]
fn accidental_nested_runtime_is_typed_rejection_instead_of_panic_or_thread_spawn() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        run(
            std::future::ready(()),
            Instant::now() + Duration::from_secs(1),
            &AtomicBool::new(false),
        )
    });
    assert_eq!(result, Err(WaitError::Unavailable));
}
