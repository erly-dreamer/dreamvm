//! Per-VM accounting for DREAM work running on a Tokio blocking pool.
//!
//! Tokio exposes the pool's current worker population, not its configured
//! ceiling. [`BlockingPoolAccounting::pool_size`] is therefore known only when
//! DREAM's composition root configured the runtime and supplied that exact
//! value. A host-lent or shared runtime reports `None`; guessing from Tokio's
//! live metrics would turn a changing population into a fictitious cap.
//!
//! The in-flight gauge counts DREAM closures, not every job on a shared Tokio
//! runtime. Submission sites clone the current VM's accounting handle before
//! crossing the async or blocking boundary, then call
//! [`BlockingPoolAccounting::run_tracked`] inside the closure. The charge stays
//! with the submitting VM even though scheduler thread-local state is absent on
//! the pool worker.

use std::cell::RefCell;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicUsize, Ordering},
};

/// Blocking-pool observability owned by one VM/runtime composition.
#[derive(Debug)]
pub struct BlockingPoolAccounting {
    pool_size: RwLock<Option<usize>>,
    in_flight: AtomicUsize,
}

impl BlockingPoolAccounting {
    /// Create accounting for a runtime whose configured ceiling is known.
    pub fn with_known_pool_size(pool_size: usize) -> Self {
        Self {
            pool_size: RwLock::new(Some(pool_size)),
            in_flight: AtomicUsize::new(0),
        }
    }

    /// Create accounting for a host-supplied runtime whose ceiling is unknown.
    pub fn with_unknown_pool_size() -> Self {
        Self {
            pool_size: RwLock::new(None),
            in_flight: AtomicUsize::new(0),
        }
    }

    /// Configured ceiling, when the runtime composition supplied one.
    pub fn pool_size(&self) -> Option<usize> {
        *self
            .pool_size
            .read()
            .expect("blocking-pool ceiling lock is not poisoned")
    }

    /// Apply the ceiling selected by this VM's runtime composition.
    ///
    /// Runtime assembly calls this before driving scheduler work. `None` is an
    /// explicit declaration that a host-lent runtime did not provide its cap.
    pub fn configure_pool_size(&self, pool_size: Option<usize>) {
        *self
            .pool_size
            .write()
            .expect("blocking-pool ceiling lock is not poisoned") = pool_size;
    }

    /// Number of this VM's DREAM offload closures currently executing.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// Run one closure while charging it to this VM's in-flight gauge.
    pub fn run_tracked<T>(&self, work: impl FnOnce() -> T) -> T {
        struct InFlightGuard<'a>(&'a AtomicUsize);

        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                let previous = self.0.fetch_sub(1, Ordering::Relaxed);
                debug_assert!(previous > 0, "blocking-pool in-flight counter underflow");
            }
        }

        self.in_flight.fetch_add(1, Ordering::Relaxed);
        let _guard = InFlightGuard(&self.in_flight);
        work()
    }
}

impl Default for BlockingPoolAccounting {
    fn default() -> Self {
        Self::with_unknown_pool_size()
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<BlockingPoolAccounting>>> = const { RefCell::new(None) };
}

/// Install the current scheduler's VM accounting on this thread.
pub fn set_current(accounting: Arc<BlockingPoolAccounting>) {
    CURRENT.with(|slot| *slot.borrow_mut() = Some(accounting));
}

/// Clear the scheduler-thread accounting installation.
pub fn clear_current() {
    CURRENT.with(|slot| *slot.borrow_mut() = None);
}

/// Clone the current VM's accounting handle, if a scheduler installed one.
///
/// Call this before constructing an async future or `spawn_blocking` closure.
pub fn current() -> Option<Arc<BlockingPoolAccounting>> {
    CURRENT.with(|slot| slot.borrow().clone())
}

/// Run work against a previously captured VM handle, or untracked when no VM
/// was installed (for example a direct off-slot unit-test call).
pub fn run_tracked<T>(accounting: Option<&BlockingPoolAccounting>, work: impl FnOnce() -> T) -> T {
    match accounting {
        Some(accounting) => accounting.run_tracked(work),
        None => work(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_ceilings_are_explicit() {
        assert_eq!(
            BlockingPoolAccounting::with_known_pool_size(17).pool_size(),
            Some(17)
        );
        assert_eq!(
            BlockingPoolAccounting::with_unknown_pool_size().pool_size(),
            None
        );
    }

    #[test]
    fn tracked_work_is_isolated_and_releases_on_unwind() {
        let a = BlockingPoolAccounting::with_known_pool_size(3);
        let b = BlockingPoolAccounting::with_unknown_pool_size();

        let result = std::panic::catch_unwind(|| {
            a.run_tracked(|| {
                assert_eq!(a.in_flight(), 1);
                assert_eq!(b.in_flight(), 0);
                panic!("simulated blocking worker panic");
            });
        });

        assert!(result.is_err());
        assert_eq!(a.in_flight(), 0);
        assert_eq!(b.in_flight(), 0);
    }

    #[test]
    fn captured_handle_survives_cleared_context_and_recreation_is_empty() {
        let old = Arc::new(BlockingPoolAccounting::with_known_pool_size(5));
        set_current(Arc::clone(&old));
        let captured = current().expect("installed accounting");
        clear_current();

        let worker_accounting = Arc::clone(&captured);
        std::thread::spawn(move || {
            worker_accounting.run_tracked(|| {
                assert!(current().is_none());
                assert_eq!(worker_accounting.in_flight(), 1);
            });
        })
        .join()
        .unwrap();
        drop(old);
        drop(captured);

        let recreated = BlockingPoolAccounting::with_known_pool_size(5);
        assert_eq!(recreated.in_flight(), 0);
    }

    #[test]
    fn concurrent_vms_count_only_their_own_work() {
        let a = Arc::new(BlockingPoolAccounting::with_known_pool_size(2));
        let b = Arc::new(BlockingPoolAccounting::with_unknown_pool_size());
        let entered = Arc::new(std::sync::Barrier::new(3));
        let release = Arc::new(std::sync::Barrier::new(3));

        let worker = |accounting: Arc<BlockingPoolAccounting>| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                accounting.run_tracked(|| {
                    entered.wait();
                    release.wait();
                });
            })
        };
        let a_worker = worker(Arc::clone(&a));
        let b_worker = worker(Arc::clone(&b));

        entered.wait();
        assert_eq!(a.in_flight(), 1);
        assert_eq!(b.in_flight(), 1);
        release.wait();
        a_worker.join().unwrap();
        b_worker.join().unwrap();
        assert_eq!(a.in_flight(), 0);
        assert_eq!(b.in_flight(), 0);
    }
}
