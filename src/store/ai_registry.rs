//! One cross-process lease for the AI control plane.
//!
//! Lock order is registry -> client config -> directory/bindings. Nested sync
//! use cases reuse the lease on the same thread; the guard is deliberately !Send.
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

thread_local! {
    static LEASES: RefCell<HashMap<PathBuf, Weak<super::atomic_file::AtomicFileLock>>> = RefCell::new(HashMap::new());
}

pub(crate) struct RegistryGuard {
    _lease: Rc<super::atomic_file::AtomicFileLock>,
}

pub(crate) fn lock() -> io::Result<RegistryGuard> {
    lock_at(&super::paths::agent_home())
}

fn lock_at(home: &Path) -> io::Result<RegistryGuard> {
    std::fs::create_dir_all(home)?;
    let path = home.canonicalize()?.join("ai-registry");
    LEASES.with(|leases| {
        let mut leases = leases.borrow_mut();
        if let Some(lease) = leases.get(&path).and_then(Weak::upgrade) {
            return Ok(RegistryGuard { _lease: lease });
        }
        let lease = Rc::new(super::atomic_file::lock(&path)?);
        leases.retain(|_, value| value.strong_count() != 0);
        leases.insert(path, Rc::downgrade(&lease));
        Ok(RegistryGuard { _lease: lease })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_lease_lasts_until_the_outermost_guard_drops() {
        let home = std::env::temp_dir().join(format!(
            "ai-registry-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let first = lock_at(&home).unwrap();
        let second = lock_at(&home).unwrap();
        assert!(Rc::ptr_eq(&first._lease, &second._lease));
        drop(first);
        assert_eq!(Rc::strong_count(&second._lease), 1);
        drop(second);
        let _ = std::fs::remove_dir_all(home);
    }
}
