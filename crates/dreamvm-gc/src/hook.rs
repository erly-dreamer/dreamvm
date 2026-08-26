//! Drop-hook interface for resource cleanup at GC time.
//!
//! When the GC determines that a `Term` is unreachable and is about to
//! be freed, it invokes the registered [`ResourceDropHook`] so that
//! `dreamvm-resources` can run any `Drop` logic associated with the
//! dying term before the `Term` itself is dropped.
//!
//! The GC owns the callback because it decides when a term is dead. Runtime
//! layers install [`ForceCloseResourceDropHook`] at ordinary and hibernating
//! collection sites.
//!
//! The hook slot is still optional: [`ProcessHeap`][crate::ProcessHeap]
//! accepts `None` for paths that cannot hold resource terms (and for the
//! crate's own unit tests).

use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// ResourceDropHook
// ---------------------------------------------------------------------------

/// Callback invoked by the GC for each term found dead during collection.
///
/// Implementors inspect the term and release any associated Rust resource
/// before the `Term` is dropped.
///
/// ## Contract
///
/// - Called at most once per dead boxed term, in an unspecified order. Resource
///   terms are boxed, so limiting callbacks to boxed terms cannot miss one.
/// - Called before the `Term`'s `Drop` impl runs (i.e. before the
///   `Vec` or `Box` inside the term is freed).
/// - The hook must not allocate into the `ProcessHeap` that is currently
///   being collected (the heap is in an intermediate state during GC).
/// - The hook must not panic; panics from hook impls are a logic error
///   and will propagate as-is.
pub trait ResourceDropHook: Send + 'static {
    /// Called once for each term the GC is about to free.
    ///
    /// The hook should inspect `term` and release any associated Rust
    /// resource. If `term` is not a resource term, the impl must be a
    /// no-op.
    fn on_term_dropped(&self, term: &Term);
}

// ---------------------------------------------------------------------------
// ForceCloseResourceDropHook
// ---------------------------------------------------------------------------

/// Closes a resource when collection removes its final term and resource
/// reference.
///
/// A resource has two reference-counted layers: terms may share one boxed term,
/// and distinct boxed terms may share one [`ResourceRef`](dreamvm_term::ResourceRef).
/// The hook closes only when both layers have a strong count of one. Collecting
/// an old term copy therefore cannot close a resource still held by another
/// process or a runtime resource table. Non-resource terms are ignored.
///
/// This matches the lifecycle of an OTP NIF resource: its destructor runs when
/// the final reference is released (OTP's `nif_resource_dtor_prologue` and
/// `run_resource_dtor`). Explicit close remains separate and may release an
/// operating-system handle before the final term is collected.
pub struct ForceCloseResourceDropHook;

impl ResourceDropHook for ForceCloseResourceDropHook {
    /// Run a resource term's destructor only if the GC is collecting its last
    /// reference.
    ///
    /// Shared resource or boxed-term references keep the resource open.
    fn on_term_dropped(&self, term: &Term) {
        if let ReprView::Resource(resource_ref) = term.view() {
            // Both reference-counted layers must be at their floor:
            //
            // - The outer `Arc<Boxed>` count: a `Term::clone` shares the box, so
            //   several terms can name one `Boxed::Resource` cell. If a shared
            //   dead cell is reclaimed while a sibling
            //   cell still names the box, closing now would tear the resource out
            //   from under the sibling. `boxed_strong_count() == 1` means this is
            //   the last `Term` reference to the box.
            // - The inner `ResourceRef` count: another process's term copy or a
            //   runtime resource-table clone keeps the resource alive.
            if term.boxed_strong_count() == 1 && resource_ref.strong_count() == 1 {
                resource_ref.close();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::ProcessHeap;
    use dreamvm_term::{ErasedResource, ResourceRef};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A real resource with an observable destructor.
    ///
    /// `force_close` flips the `closed` flag and bumps the shared `closes`
    /// counter so a test can assert exactly how many times the destructor ran.
    /// This is a genuine `Arc`-backed `ErasedResource` -- no mocking of the GC
    /// or the hook; the hook runs against a live ref-counted handle exactly as
    /// it does in production.
    struct CountingResource {
        closed: AtomicBool,
        closes: Arc<AtomicUsize>,
    }

    impl ErasedResource for CountingResource {
        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        fn force_close(&self) {
            // Idempotent: only count the first close, matching `ResourceInner`.
            if !self.closed.swap(true, Ordering::SeqCst) {
                self.closes.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// Build a resource term plus the shared close-counter that observes its
    /// destructor.
    fn counting_resource() -> (Term, Arc<AtomicUsize>) {
        let closes = Arc::new(AtomicUsize::new(0));
        let inner: Arc<dyn ErasedResource> = Arc::new(CountingResource {
            closed: AtomicBool::new(false),
            closes: Arc::clone(&closes),
        });
        let rref = ResourceRef::from_erased(inner, "test::CountingResource");
        (Term::resource(rref), closes)
    }

    // -- Direct-hook tests: the strong_count gate ---------------------------

    #[test]
    fn hook_does_not_close_when_another_holder_exists() {
        // Two term copies share one resource Arc (strong_count == 2): the
        // message-passing / controlling_process handoff case. Dropping one copy
        // through the hook must NOT run the destructor.
        let (term, closes) = counting_resource();
        let copy = term.clone();
        assert_eq!(closes.load(Ordering::SeqCst), 0);

        let hook = ForceCloseResourceDropHook;
        hook.on_term_dropped(&copy);

        assert_eq!(
            closes.load(Ordering::SeqCst),
            0,
            "destructor must not run while another holder is live"
        );
        // The surviving copy still sees the resource open.
        if let ReprView::Resource(r) = term.view() {
            assert!(!r.is_closed(), "surviving copy must remain usable");
        } else {
            panic!("term should be a resource term");
        }
        drop(copy);
    }

    #[test]
    fn hook_closes_when_last_holder_is_collected() {
        // After the other holder is gone, the hook firing on the final copy
        // (strong_count == 1) runs the destructor exactly once.
        let (term, closes) = counting_resource();
        let copy = term.clone();

        let hook = ForceCloseResourceDropHook;
        // First drop: count is 2, no close.
        hook.on_term_dropped(&copy);
        drop(copy);
        assert_eq!(closes.load(Ordering::SeqCst), 0);

        // Second drop: count is 1, the destructor runs.
        hook.on_term_dropped(&term);
        assert_eq!(
            closes.load(Ordering::SeqCst),
            1,
            "destructor runs when the last holder is collected"
        );
    }

    #[test]
    fn hook_is_noop_for_non_resource_terms() {
        let hook = ForceCloseResourceDropHook;
        // No panic, no effect.
        hook.on_term_dropped(&Term::int(42));
        hook.on_term_dropped(&Term::nil());
    }

    // -- Full GC-path tests: through ProcessHeap ----------------------------

    #[test]
    fn gc_closes_resource_when_heap_holds_the_last_reference() {
        // The genuine last-drop: the heap is the only holder. GC collecting the
        // dead resource term (no root references it) closes it.
        let (term, closes) = counting_resource();

        let mut heap = ProcessHeap::new();
        heap.alloc(term);
        assert_eq!(closes.load(Ordering::SeqCst), 0);

        let hook = ForceCloseResourceDropHook;
        // Empty root set: the resource term is dead.
        let stats = heap.gc_minor(&[], Some(&hook));

        assert_eq!(stats.young_dropped, 3, "the resource term was collected");
        assert_eq!(
            closes.load(Ordering::SeqCst),
            1,
            "GC of the last reference runs the destructor"
        );
    }

    #[test]
    fn gc_does_not_close_resource_still_held_by_a_root() {
        // The Bandit / Thousand-Island handoff pattern: the acceptor's heap
        // holds a now-stale copy of the socket term, but a root (the connection
        // process's register / the live owner) still holds a clone. GC of the
        // stale copy must NOT close the socket out from under the live holder.
        let (term, closes) = counting_resource();
        let live_copy = term.clone(); // stands in for the connection process's term

        let mut heap = ProcessHeap::new();
        // Move `term` into the heap (no lingering test-side copy); only
        // `live_copy` survives, so the heap copy is genuinely stale.
        heap.alloc(term);

        let hook = ForceCloseResourceDropHook;
        // The heap copy is not in the root set, so it is dead and collected;
        // but `live_copy` keeps strong_count >= 2 at hook time.
        let stats = heap.gc_minor(&[], Some(&hook));

        assert_eq!(stats.young_dropped, 3, "the stale heap copy was collected");
        assert_eq!(
            closes.load(Ordering::SeqCst),
            0,
            "a socket still held by another process must stay open"
        );
        // The live holder still observes the resource open.
        if let ReprView::Resource(r) = live_copy.view() {
            assert!(!r.is_closed(), "live socket copy must remain usable");
        } else {
            panic!("live_copy should be a resource term");
        }

        // When the live holder is finally collected (last reference), it closes.
        let mut heap2 = ProcessHeap::new();
        heap2.alloc(live_copy);
        let _ = heap2.gc_minor(&[], Some(&hook));
        assert_eq!(
            closes.load(Ordering::SeqCst),
            1,
            "the genuinely-last drop closes the resource (no fd leak)"
        );
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))]
    fn snapshot_gc_collects_one_of_two_equal_resource_terms() {
        let (root, closes) = counting_resource();
        let same_resource =
            Term::resource(root.as_resource().expect("root is a resource term").clone());
        assert_eq!(
            root, same_resource,
            "two term boxes naming one resource are =:= equal"
        );
        assert_eq!(root.boxed_strong_count(), 1);
        assert_eq!(same_resource.boxed_strong_count(), 1);

        let mut heap = ProcessHeap::new();
        heap.alloc(root.clone());
        heap.alloc(same_resource);

        let hook = ForceCloseResourceDropHook;
        let stats = heap.gc_minor(std::slice::from_ref(&root), Some(&hook));

        assert_eq!(stats.young_kept, 3, "one rooted resource term survives");
        assert_eq!(
            stats.young_dropped, 3,
            "the equal but unrooted term is collectible"
        );
        assert_eq!(heap.old_len(), 1, "one root retains one snapshot entry");
        assert_eq!(
            closes.load(Ordering::SeqCst),
            0,
            "collecting the stale term does not close the rooted resource"
        );

        drop(root);
        let stats = heap.gc_major(&[], Some(&hook));
        assert_eq!(stats.old_dropped, 3);
        assert_eq!(
            closes.load(Ordering::SeqCst),
            1,
            "collecting the final term closes the resource exactly once"
        );
    }
}
