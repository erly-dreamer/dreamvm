use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

// Threads are assigned stripes round-robin as they first charge, so up to
// sixteen threads allocating in one category each update their own cache
// line; beyond that, threads whose assignments differ by sixteen share one.
// A read sums the stripes.
const STRIPES: usize = 16;

// 128 bytes covers CPUs that fetch adjacent cache-line pairs.
#[repr(align(128))]
pub(crate) struct Stripe(AtomicUsize);

/// A shared counter of live requested bytes.
///
/// Clones refer to the same counter. Index entries and allocator handles hold
/// a clone, so the counter outlives its `VmAccounting` until every block
/// charged to it has been freed.
#[derive(Clone)]
pub(crate) struct Account(Arc<[Stripe; STRIPES]>);

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Account").field(&self.live_bytes()).finish()
    }
}

static NEXT_STRIPE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    // No destructor, so it stays readable during thread teardown.
    static STRIPE: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[inline]
fn stripe() -> usize {
    STRIPE.with(|stripe| {
        let mut index = stripe.get();
        if index == usize::MAX {
            index = NEXT_STRIPE.fetch_add(1, Ordering::Relaxed) % STRIPES;
            stripe.set(index);
        }
        index
    })
}

impl Account {
    /// The counter's own storage is a host allocation, so creating an account
    /// inside a scope charges nothing to that scope.
    pub(crate) fn new() -> Self {
        crate::scope::host_scope(|| {
            Self(Arc::new(std::array::from_fn(|_| {
                Stripe(AtomicUsize::new(0))
            })))
        })
    }

    /// The live bytes, exact when no thread is charging or releasing.
    ///
    /// A block charged on one thread's stripe may be released on another's,
    /// so single stripes wrap below zero and only the sum is meaningful. The
    /// counter cannot overflow: it sums the sizes of live allocations, which
    /// are disjoint regions of the address space.
    pub(crate) fn live_bytes(&self) -> usize {
        self.0.iter().fold(0_usize, |sum, stripe| {
            sum.wrapping_add(stripe.0.load(Ordering::Relaxed))
        })
    }

    /// Like [`live_bytes`](Self::live_bytes), but a read that races charges
    /// and releases on other stripes can momentarily see a release before its
    /// charge; report that as zero rather than a wrapped total.
    pub(crate) fn snapshot_bytes(&self) -> usize {
        let bytes = self.live_bytes();
        if bytes > isize::MAX as usize {
            0
        } else {
            bytes
        }
    }

    #[inline]
    pub(crate) fn charge(&self, bytes: usize) {
        self.0[stripe()].0.fetch_add(bytes, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn release(&self, bytes: usize) {
        self.0[stripe()].0.fetch_sub(bytes, Ordering::Relaxed);
    }

    pub(crate) fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Identity for comparing scopes without cloning the handle.
    pub(crate) fn id(&self) -> usize {
        Arc::as_ptr(&self.0).addr()
    }

    #[cfg(test)]
    pub(crate) fn downgrade(&self) -> std::sync::Weak<[Stripe; STRIPES]> {
        Arc::downgrade(&self.0)
    }
}
