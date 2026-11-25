//! Bound submitted/running system DNS jobs, not merely the awaiting futures.
//! getaddrinfo cannot generally be aborted. A cancelled waiter must leave its
//! permit with the actual blocking job until that job really exits.
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::error::Error;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const MAX_JOBS: usize = 4;
type BoxError = Box<dyn Error + Send + Sync>;
type Lookup = dyn Fn(String) -> io::Result<Vec<SocketAddr>> + Send + Sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalFailure {
    Capacity,
    Unavailable,
}
impl std::fmt::Display for LocalFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Capacity => "gateway_dns_capacity",
            Self::Unavailable => "gateway_dns_worker_unavailable",
        })
    }
}
impl Error for LocalFailure {}

/// Preserve typed local failures through reqwest/hyper wrappers. Never infer
/// capacity from an OS/provider error's text (which may contain a hostname).
pub(super) fn local_failure(mut error: &(dyn Error + 'static)) -> Option<LocalFailure> {
    for _ in 0..16 {
        if let Some(local) = error.downcast_ref::<LocalFailure>() {
            return Some(*local);
        }
        error = error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .map(|inner| inner as &(dyn Error + 'static))
            .or_else(|| error.source())?;
    }
    None
}

struct Jobs {
    active: AtomicUsize,
    limit: usize,
}
impl Jobs {
    fn new(limit: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            limit,
        }
    }
    fn acquire(self: &Arc<Self>) -> Option<Permit> {
        self.active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.limit).then(|| n + 1)
            })
            .ok()
            .map(|_| Permit(Arc::clone(self)))
    }
}
struct Permit(Arc<Jobs>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct Resolver {
    jobs: Arc<Jobs>,
    lookup: Arc<Lookup>,
}
impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let jobs = Arc::clone(&self.jobs);
        let lookup = Arc::clone(&self.lookup);
        let name = name.as_str().to_owned();
        Box::pin(async move {
            // There is no await/queue between admission and submission. The
            // closure owns the permit, even when its JoinHandle is dropped.
            let permit = jobs
                .acquire()
                .ok_or_else(|| Box::new(LocalFailure::Capacity) as BoxError)?;
            #[cfg(test)]
            SUBMITTED.fetch_add(1, Ordering::SeqCst);
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                lookup(name)
                    .map(|addresses| Box::new(addresses.into_iter()) as Addrs)
                    .map_err(|error| Box::new(error) as BoxError)
            })
            .await
            .map_err(|_| Box::new(LocalFailure::Unavailable) as BoxError)?
        })
    }
}

fn system_lookup(name: String) -> io::Result<Vec<SocketAddr>> {
    (name.as_str(), 0)
        .to_socket_addrs()
        .map(|addresses| addresses.collect())
}

static RESOLVER: OnceLock<Arc<Resolver>> = OnceLock::new();
pub(super) fn resolver() -> Arc<Resolver> {
    Arc::clone(RESOLVER.get_or_init(|| {
        Arc::new(Resolver {
            jobs: Arc::new(Jobs::new(MAX_JOBS)),
            lookup: Arc::new(system_lookup),
        })
    }))
}

#[cfg(test)]
static SUBMITTED: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
pub(super) fn submitted_count() -> usize {
    SUBMITTED.load(Ordering::SeqCst)
}
#[cfg(test)]
pub(super) fn saturated_for_test() -> Arc<Resolver> {
    Arc::new(Resolver {
        jobs: Arc::new(Jobs::new(0)),
        lookup: Arc::new(|_| panic!("saturated resolver submitted a lookup")),
    })
}

#[cfg(test)]
#[path = "transport_dns_tests.rs"]
mod tests;
