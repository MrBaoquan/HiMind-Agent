//! Optional, thread-scoped limits for inference-request file-lock waits.
//! Control-plane callers outside a scope retain blocking exclusive locking.

use fs4::fs_std::FileExt;
use std::cell::RefCell;
use std::io;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct WaitLimit {
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
}

thread_local! {
    static LIMITS: RefCell<Vec<Weak<WaitLimit>>> = const { RefCell::new(Vec::new()) };
}

/// Each guard owns one constraint, so nested guards can drop in any order.
/// Rc deliberately keeps a guard on the same thread as its lock operations.
pub(crate) struct LockWaitScope {
    _limit: Rc<WaitLimit>,
}

impl LockWaitScope {
    pub(crate) fn enter(deadline: Instant, cancelled: Arc<AtomicBool>) -> Self {
        let limit = Rc::new(WaitLimit {
            deadline,
            cancelled,
        });
        LIMITS.with(|limits| {
            let mut limits = limits.borrow_mut();
            limits.retain(|limit| limit.strong_count() != 0);
            limits.push(Rc::downgrade(&limit));
        });
        Self { _limit: limit }
    }
}

fn active_limits() -> Vec<Rc<WaitLimit>> {
    LIMITS.with(|limits| {
        let mut limits = limits.borrow_mut();
        limits.retain(|limit| limit.strong_count() != 0);
        limits.iter().filter_map(Weak::upgrade).collect()
    })
}

fn remaining(limits: &[Rc<WaitLimit>]) -> io::Result<Option<Duration>> {
    let now = Instant::now();
    let mut shortest = None;
    for limit in limits {
        if limit.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "request_lock_cancelled",
            ));
        }
        let remaining = limit
            .deadline
            .checked_duration_since(now)
            .filter(|time| !time.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "request_lock_deadline"))?;
        shortest = Some(shortest.map_or(remaining, |time: Duration| time.min(remaining)));
    }
    Ok(shortest)
}

pub(super) fn checkpoint() -> io::Result<()> {
    remaining(&active_limits()).map(|_| ())
}

pub(super) fn acquire_exclusive(file: &std::fs::File) -> io::Result<()> {
    let limits = active_limits();
    if limits.is_empty() {
        // Preserve the original control-plane path, including its error.
        return file.lock_exclusive();
    }
    loop {
        let wait = remaining(&limits)?.expect("nonempty lock constraints");
        if file.try_lock_exclusive()? {
            // Deadline/cancellation can race a successful try-lock. Release our
            // own newly acquired lock if the request lost that race.
            if let Err(error) = remaining(&limits) {
                let _ = file.unlock();
                return Err(error);
            }
            return Ok(());
        }
        std::thread::sleep(wait.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::atomic_file::{lock, lock_path};

    struct Fixture(std::path::PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "request-lock-wait-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> std::path::PathBuf {
            self.0.join("fixture.json")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn flag() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    #[test]
    fn expired_scope_never_creates_or_takes_a_lock() {
        let fixture = Fixture::new();
        let _scope = LockWaitScope::enter(Instant::now(), flag());
        assert_eq!(
            lock(&fixture.path()).err().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(!lock_path(&fixture.path()).exists());
    }

    #[test]
    fn contention_times_out_and_does_not_unlock_the_other_owner() {
        let fixture = Fixture::new();
        let owner = lock(&fixture.path()).unwrap();
        let start = Instant::now();
        let scope = LockWaitScope::enter(start + Duration::from_millis(120), flag());
        assert_eq!(
            lock(&fixture.path()).err().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        assert!(start.elapsed() < Duration::from_millis(600));
        let probe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path(&fixture.path()))
            .unwrap();
        assert!(!probe.try_lock_exclusive().unwrap());
        drop(probe);
        drop(scope);
        drop(owner);
        drop(lock(&fixture.path()).unwrap());
    }

    #[test]
    fn cancellation_interrupts_a_contended_wait_without_unlocking_owner() {
        let fixture = Fixture::new();
        let owner = lock(&fixture.path()).unwrap();
        let cancelled = flag();
        let worker = std::thread::spawn({
            let cancelled = Arc::clone(&cancelled);
            move || {
                std::thread::sleep(Duration::from_millis(40));
                cancelled.store(true, Ordering::Release);
            }
        });
        let start = Instant::now();
        let scope = LockWaitScope::enter(start + Duration::from_secs(5), cancelled);
        assert_eq!(
            lock(&fixture.path()).err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(start.elapsed() < Duration::from_millis(600));
        worker.join().unwrap();
        let probe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path(&fixture.path()))
            .unwrap();
        assert!(!probe.try_lock_exclusive().unwrap());
        drop(probe);
        drop(scope);
        drop(owner);
    }

    #[test]
    fn unscoped_control_plane_still_waits_then_acquires() {
        let fixture = Fixture::new();
        let path = fixture.path();
        let (ready, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn({
            let path = path.clone();
            move || {
                let _owner = lock(&path).unwrap();
                ready.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        receiver.recv().unwrap();
        let start = Instant::now();
        let acquired = lock(&path).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(50));
        drop(acquired);
        worker.join().unwrap();
    }

    #[test]
    fn nested_limits_cannot_extend_outer_and_can_drop_out_of_order() {
        let outer = LockWaitScope::enter(Instant::now() + Duration::from_millis(100), flag());
        let inner = LockWaitScope::enter(Instant::now() + Duration::from_secs(5), flag());
        assert!(remaining(&active_limits()).unwrap().unwrap() <= Duration::from_millis(100));
        drop(outer);
        assert!(remaining(&active_limits()).unwrap().unwrap() > Duration::from_secs(4));
        drop(inner);
        assert!(active_limits().is_empty());
    }

    #[test]
    fn scoped_deadline_is_thread_local_and_dropped_constraints_expire() {
        let fixture = Fixture::new();
        let scope = LockWaitScope::enter(Instant::now(), flag());
        let worker = std::thread::spawn({
            let path = fixture.path();
            move || drop(lock(&path).unwrap())
        });
        worker.join().unwrap();
        assert_eq!(
            lock(&fixture.path()).err().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
        drop(scope);
        drop(lock(&fixture.path()).unwrap());
    }
}
