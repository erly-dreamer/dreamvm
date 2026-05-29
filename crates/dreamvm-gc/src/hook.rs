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

use dreamvm_term::{Repr, Term};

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

// ---------------------------------------------------------------------------
// NoopResourceDropHook
// ---------------------------------------------------------------------------

/// A no-op `ResourceDropHook` implementation.
///
/// Installed at `gc_minor` / `gc_major` / `hibernate` call sites where the
/// scheduler or process state CAN in principle hold `Repr::Resource` terms
/// once B2 (`dreamvm-rust-process`) ships, but no real `Resource` consumer
/// exists yet.
///
/// ## Why a stub rather than `None`
///
/// The P1 audit (post-mortem #5) flagged that every call site passed `None`,
/// which means any `Repr::Resource` terms that somehow arrived on a heap would
/// be collected without triggering the `force_close` path. Using
/// `NoopResourceDropHook` documents the intent -- "this site needs a real hook
/// when B2 lands" -- and makes the `Some(&hook)` wiring visible in the diff.
///
/// ## When to replace with a real hook
///
/// Replace `NoopResourceDropHook` with a real `ResourceDropHook` implementation
/// at B2 (`dreamvm-rust-process`), when the first real `Repr::Resource` consumer
/// exists. The real hook should call `resource_ref.close()` on any
/// `Repr::Resource` term it receives, triggering the explicit-close path.
///
/// ## Thread safety
///
/// `NoopResourceDropHook` is `Send + Sync`. It has no state; multiple callers
/// can share a reference.
pub struct NoopResourceDropHook;

impl ResourceDropHook for NoopResourceDropHook {
    /// No-op: no real `Resource` consumer ships until B2.
    ///
    /// If a `Repr::Resource` term somehow reaches this hook (which cannot
    /// happen at v0.4 before B2 because no BIF creates resource terms), it
    /// will be silently dropped. The explicit-close path (`force_close`) will
    /// NOT be called. This is intentionally documented as the acceptable
    /// trade-off for the v0.4 period: no real resource consumers exist, so
    /// no leak can occur.
    fn on_term_dropped(&self, _term: &Term) {
        // No-op. Replace with a real hook at B2.
    }
}

// ---------------------------------------------------------------------------
// ForceCloseResourceDropHook
// ---------------------------------------------------------------------------

/// A `ResourceDropHook` that calls `force_close()` on every `Repr::Resource`
/// term the GC is about to collect.
///
/// This is the production hook installed at B2 (`dreamvm-rust-process`).
/// It replaces `NoopResourceDropHook` at the two P1-stubbed call sites:
/// - `dreamvm-sched`: `gc_minor` in the per-slot GC trigger.
/// - `dreamvm-process::SignalDispatch::hibernate`.
///
/// ## Contract
///
/// For each dead term:
/// - If the term is `Repr::Resource(ref)`: call `ref.close()`, which calls
///   `ErasedResource::force_close()` on the underlying `ResourceInner<T>`,
///   running `T::drop` immediately (idempotent if already closed).
/// - For all other term variants: no-op; the term's own `Drop` impl runs
///   when the GC drops the `Term` value normally.
///
/// ## OTP analogy
///
/// OTP's `enif_release_resource` / `enif_make_resource` lifecycle: when the
/// last term reference to a NIF resource is collected, `driver_data_term_io`
/// drops the resource handle and calls the resource type's destructor. DREAM's
/// hook achieves the same semantics for `Repr::Resource` terms.
/// OTP source: `erts/emulator/beam/erl_nif.c:2955-2972` --
/// `nif_resource_dtor_prologue` (line 2959) / `run_resource_dtor` (line 2972).
///
/// ## Thread safety
///
/// `ForceCloseResourceDropHook` is `Send + 'static`. It has no state;
/// `force_close` is thread-safe because `ResourceInner<T>` uses a `Mutex`.
pub struct ForceCloseResourceDropHook;

impl ResourceDropHook for ForceCloseResourceDropHook {
    /// Close any resource term that the GC is about to collect.
    ///
    /// If `term` is `Repr::Resource(ref)`, calls `ref.close()` to run the
    /// explicit-close path (drops the wrapped `T` immediately, idempotent).
    /// All other term variants are silently ignored; their `Drop` impls run
    /// normally when the GC drops the `Term` value.
    fn on_term_dropped(&self, term: &Term) {
        if let Repr::Resource(ref resource_ref) = term.0 {
            resource_ref.close();
        }
    }
}
