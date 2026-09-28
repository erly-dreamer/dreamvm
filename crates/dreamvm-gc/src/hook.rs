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
