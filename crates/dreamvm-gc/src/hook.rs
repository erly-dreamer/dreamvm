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
//! calls the hook, not the other way around. `dreamvm-resources` will
//! implement this trait for its concrete `ResourceRef` type. The wiring
//! happens in `dreamvm-process` (B1), which holds both a `ProcessHeap`
//! and a resource registry.
//!
//! At v0.2 the hook is optional. [`ProcessHeap`][crate::ProcessHeap]
//! accepts `None` for the hook slot, which is the correct value until
//! `dreamvm-resources` is wired up.

use dreamvm_term::Term;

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
/// - Called exactly once per dead term, in an unspecified order relative
///   to other dead terms in the same GC pass.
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
