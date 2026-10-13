use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// A shared counter of live requested bytes.
///
/// Clones refer to the same counter. Index entries and allocator handles hold
/// a clone, so the counter outlives its `VmAccounting` until every block
/// charged to it has been freed.
#[derive(Clone, Debug)]
pub(crate) struct Account(Arc<AtomicUsize>);

impl Account {
    /// The counter's own storage is a host allocation, so creating an account
    /// inside a scope charges nothing to that scope.
    pub(crate) fn new() -> Self {
        crate::scope::host_scope(|| Self(Arc::new(AtomicUsize::new(0))))
    }

    pub(crate) fn live_bytes(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    // The counter cannot overflow: it sums the sizes of live allocations, which
    // are disjoint regions of the address space.
    #[inline]
    pub(crate) fn charge(&self, bytes: usize) {
        self.0.fetch_add(bytes, Ordering::Relaxed);
    }

    // Each charged block is released exactly once, when its index entry or
    // allocator handle gives it back. A release larger than the counter means
    // that bookkeeping is broken, and continuing would corrupt every later
    // snapshot.
    #[inline]
    pub(crate) fn release(&self, bytes: usize) {
        if self.0.fetch_sub(bytes, Ordering::Relaxed) < bytes {
            std::process::abort();
        }
    }

    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Identity for comparing scopes without cloning the handle.
    pub(crate) fn id(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }

    #[cfg(test)]
    pub(crate) fn downgrade(&self) -> std::sync::Weak<AtomicUsize> {
        Arc::downgrade(&self.0)
    }
}
