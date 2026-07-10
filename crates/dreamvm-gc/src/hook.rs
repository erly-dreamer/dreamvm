//! Drop-hook interface for resource cleanup at GC time.
//!
//! When the GC determines that a `Term` is unreachable and is about to
//! be freed, it invokes the registered [`ResourceDropHook`] so that
//! `dreamvm-resources` can run any `Drop` logic associated with the
//! dying term before the `Term` itself is dropped.
//!
//! ## Coupling to `dreamvm-resources`
//!
//! The trait is defined here (layer 6, `dreamvm-gc`) rather than in
//! `dreamvm-resources` (layer 5) because the GC is the consumer: it
//! calls the hook, not the other way around. The runtime installs
//! [`ForceCloseResourceDropHook`] at the GC call sites in `dreamvm-sched`
//! (per-slot trigger) and `dreamvm-process` (hibernate), so a dropped
//! `Repr::Resource` term runs its destructor when its last reference is
//! collected.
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
/// Implementors (in `dreamvm-resources`) inspect the term and, if it
/// carries a `ResourceRef`, release the underlying Rust value
/// deterministically before the `Term` is dropped.
///
/// ## Contract
///
/// - Called at most once per dead term, in an unspecified order relative
///   to other dead terms in the same GC pass. The arena collector
///   (`reclaim_dead`) invokes the hook only for dead BOXED terms -- a
///   `Repr::Resource` is always boxed, so no resource is missed, but an impl
///   must not rely on being called for cons / immediate dead terms (they can
///   carry no resource). This keeps the per-word hook cost off a pure-list
///   workload.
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

/// A `ResourceDropHook` that runs a `Repr::Resource` term's destructor when the
/// GC collects the *last* term reference to it -- matching OTP's NIF-resource
/// destructor semantics.
///
/// This is the production hook installed at the GC call sites:
/// - `dreamvm-sched`: `gc_minor` in the per-slot GC trigger.
/// - `dreamvm-process::SignalDispatch::hibernate`.
///
/// ## Contract
///
/// For each dead term:
/// - If the term is `Repr::Resource(ref)` **and this dropped term is the final
///   `Arc` holder** (`strong_count() == 1`): call `ref.close()`, which calls
///   `ErasedResource::force_close()` on the underlying `ResourceInner<T>`,
///   running `T::drop` immediately (idempotent if already closed). After the
///   hook returns, the GC drops the `Term`, dropping this last `Arc` and freeing
///   the allocation.
/// - If the term is `Repr::Resource(ref)` but **another holder still exists**
///   (`strong_count() > 1`): do *not* close. Another process's term copy, the
///   inet/ssl resource table's clone, or a driver task's clone is still live.
///   The hook returns without running the destructor; the GC drops this `Term`,
///   decrementing the count. The real close happens when the genuinely-last
///   holder is collected (or via the explicit-close path on `gen_tcp:close/1`).
/// - For all other term variants: no-op; the term's own `Drop` impl runs
///   when the GC drops the `Term` value normally.
///
/// ## Why the last-reference gate is required
///
/// A `Repr::Resource` term is a ref-counted handle. Message-passing copies
/// terms and `gen_tcp:controlling_process/2` hands a socket between processes;
/// both clone the `Arc` (bump `strong_count`). The Bandit / Thousand-Island
/// acceptor accepts a socket then *hands it* to a connection process. If the
/// acceptor's now-stale term copy is GC'd and the hook closed unconditionally,
/// it would run the destructor -- and, for a socket, mark the shared
/// `ResourceInner` closed -- out from under the connection process that still
/// holds a live copy. That is silent connection breakage. Gating on
/// `strong_count() == 1` ensures only the genuinely-final holder triggers the
/// destructor, exactly like OTP's `enif_release_resource` refcount.
///
/// ## Interaction with the inet/ssl resource tables
///
/// The inet/ssl socket tables (`SOCKET_TABLE` / `LISTENER_TABLE`) hold their own
/// `Resource<T>` clone for each registered socket, so a registered socket's
/// `strong_count` is `>= 2` until the table entry is removed. That clone is the
/// real refcount floor that keeps the resource alive across GC of any single
/// term copy -- the GC hook will (correctly) never close a still-registered
/// socket. (Note: a trapping blocking-I/O BIF driver task -- `accept`/`recv`/
/// `send` -- captures the *inner-half* `Arc` via `clone_inner()`, which is a
/// separate refcount from the `ResourceInner` `Arc` that `strong_count()`
/// measures; the driver task does NOT bump `strong_count`. The table's
/// `Resource<T>` clone is what holds the count at `>= 2`.) The fd is released by
/// the deterministic explicit-close path: `gen_tcp:close/1` and owner-EOL (the
/// scheduler's `close_owned_sockets_for_owner` sweep on process exit) close the
/// OS fd via the inner half handles *and* remove the table entry. Once the table
/// entry is gone and the last user term is collected, this hook's
/// `strong_count() == 1` gate fires and runs the `ResourceInner` destructor for
/// the leftover allocation. So the close still happens on the right event, and
/// an in-use socket is never closed prematurely.
///
/// ## `ResourceRef::is_closed()` is not "fd closed" for sockets
///
/// The explicit-close path (`gen_tcp:close/1` / the owner-EOL sweep) closes the
/// socket by taking the *inner halves* out (`socket_close`) and removing the
/// table entry; it does **not** call `force_close` on the `ResourceInner`. So
/// after an explicit close the `ResourceInner` still holds `Some(SocketState)`
/// (with emptied halves) and `ResourceRef::is_closed()` returns `false` until
/// this hook later force-closes the leftover allocation on the last term drop.
/// `is_closed()` therefore means "the `ResourceInner` was force-closed", not
/// "the OS fd is closed". Do not treat `is_closed()` as a socket-usability
/// signal.
///
/// ## OTP analogy
///
/// OTP's `enif_release_resource` / `enif_make_resource` lifecycle: the resource
/// type's destructor runs only when the *last* reference to a NIF resource is
/// released (`enif_release_resource` decrements the refcount; the dtor fires at
/// zero). DREAM's hook achieves the same semantics for `Repr::Resource` terms by
/// gating `force_close` on `strong_count() == 1`.
/// OTP source: `erts/emulator/beam/erl_nif.c:2955-2972` --
/// `nif_resource_dtor_prologue` (line 2959) / `run_resource_dtor` (line 2972).
///
/// ## Thread safety
///
/// `ForceCloseResourceDropHook` is `Send + 'static`. It has no state;
/// `force_close` is thread-safe because `ResourceInner<T>` uses a `Mutex`.
pub struct ForceCloseResourceDropHook;

impl ResourceDropHook for ForceCloseResourceDropHook {
    /// Run a resource term's destructor only if the GC is collecting its last
    /// reference.
    ///
    /// If `term` is `Repr::Resource(ref)` and `ref.strong_count() == 1` (this
    /// dropped term is the final `Arc` holder), calls `ref.close()` to run the
    /// destructor immediately (drops the wrapped `T`, idempotent). If another
    /// holder still exists (`strong_count() > 1`), the hook is a no-op: closing
    /// now would tear the resource out from under the other holder. All non-
    /// resource term variants are silently ignored; their `Drop` impls run
    /// normally when the GC drops the `Term` value.
    fn on_term_dropped(&self, term: &Term) {
        if let ReprView::Resource(resource_ref) = term.view() {
            // Last-reference gate: only the final holder runs the destructor. TWO
            // refcount layers must both be at their floor (C4 `Arc<Boxed>` flip,
            // SE-12):
            //
            // - The OUTER `Arc<Boxed>` count (`term.boxed_strong_count()`): under
            //   the flip a `Term::clone` SHARES the box (an `Arc` bump), so N
            //   `Term`s can name ONE `Boxed::Resource` cell holding ONE
            //   `ResourceRef`. If a shared dead cell is reclaimed while a sibling
            //   cell still names the box, closing now would tear the resource out
            //   from under the sibling. `boxed_strong_count() == 1` means this is
            //   the last `Term` reference to the box -- the box frees right after
            //   the GC drops this `Term`. (Flip OFF this is always `1`; the gate
            //   reduces to the inner count, preserving the pre-flip behaviour.)
            // - The INNER `ResourceRef` count (`resource_ref.strong_count()`):
            //   another process's term copy (a `deep_copy`, which clones the inner
            //   `Arc`) or the inet/ssl resource-table `Resource<T>` clone keeps the
            //   inner count > 1; the genuine last drop closes it. (A trapping
            //   driver task holds only the inner-half `Arc`, a separate refcount,
            //   so it does not figure into this count.)
            if term.boxed_strong_count() == 1 && resource_ref.strong_count() == 1 {
                resource_ref.close();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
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

        assert_eq!(stats.young_dropped, 1, "the resource term was collected");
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

        assert_eq!(stats.young_dropped, 1, "the stale heap copy was collected");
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
}
