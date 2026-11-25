//! Shared gateway I/O executor. Work is polled on the caller, never detached;
//! dropping the losing future on cancellation stops the actual HTTP operation.
use super::request_policy::StopReason;
use futures::future::{select, Either};
use std::future::{poll_fn, Future};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
#[cfg(test)]
use std::task::Poll;
use std::time::{Duration, Instant};

const WORKERS: usize = 2;
const BLOCKING_WORKERS: usize = 4;
const POLLERS: usize = 64;
const CANCEL_POLL: Duration = Duration::from_millis(10);

struct Occupancy {
    active: AtomicUsize,
    limit: usize,
}
struct Operation<'a>(&'a Occupancy);
impl Occupancy {
    const fn new(limit: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            limit,
        }
    }
    fn acquire(&self) -> Option<Operation<'_>> {
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.limit).then_some(n + 1)
            })
            .ok()
            .map(|_| Operation(self))
    }
}
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}
static ACTIVE: Occupancy = Occupancy::new(POLLERS);
static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, ()>> = OnceLock::new();
#[cfg(test)]
static PENDING: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitError {
    Stopped(StopReason),
    Busy,
    Unavailable,
}

fn stop(deadline: Instant, cancelled: &AtomicBool) -> Option<StopReason> {
    if cancelled.load(Ordering::Acquire) {
        Some(StopReason::Cancelled)
    } else if Instant::now() >= deadline {
        Some(StopReason::Deadline)
    } else {
        None
    }
}

pub(super) fn run<F: Future>(
    work: F,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<F::Output, WaitError> {
    if let Some(reason) = stop(deadline, cancelled) {
        return Err(WaitError::Stopped(reason));
    }
    // This gateway is synchronous at its public boundary. Reject accidental
    // nested Tokio callers instead of panicking or starting a per-call thread.
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(WaitError::Unavailable);
    }
    let _operation = ACTIVE.acquire().ok_or(WaitError::Busy)?;
    let runtime = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(WORKERS)
                .max_blocking_threads(BLOCKING_WORKERS)
                .thread_name("himind-gateway-io")
                .enable_all()
                .build()
                .map_err(|_| ())
        })
        .as_ref()
        .map_err(|_| WaitError::Unavailable)?;
    runtime.block_on(async {
        let mut pinned = Box::pin(work);
        let work = poll_fn(move |cx| {
            let outcome = pinned.as_mut().poll(cx);
            #[cfg(test)]
            if matches!(outcome, Poll::Pending) {
                PENDING.fetch_add(1, Ordering::SeqCst);
            }
            outcome
        });
        let stopped = async {
            loop {
                if let Some(reason) = stop(deadline, cancelled) {
                    return reason;
                }
                tokio::time::sleep(
                    CANCEL_POLL.min(deadline.saturating_duration_since(Instant::now())),
                )
                .await;
            }
        };
        futures::pin_mut!(stopped, work);
        match select(stopped, work).await {
            Either::Left((reason, _pending)) => Err(WaitError::Stopped(reason)),
            Either::Right((value, _stop)) => stop(deadline, cancelled)
                .map_or(Ok(value), |reason| Err(WaitError::Stopped(reason))),
        }
    })
}

#[cfg(test)]
pub(super) fn pending_count() -> usize {
    PENDING.load(Ordering::SeqCst)
}

#[cfg(test)]
#[path = "transport_runtime_tests.rs"]
mod tests;
