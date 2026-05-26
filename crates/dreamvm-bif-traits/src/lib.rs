//! `dreamvm-bif-traits` -- traits the `#[bif]` macro generates against.
//!
//! Decouples macro-generated wrapper code from any specific runtime
//! crate so `dreamvm-bif-erlang` (layer 6) can host BIFs decorated
//! with `#[bif]` without depending on `dreamvm-interp` (layer 7).
//! `dreamvm-interp::ProcessImpl<P>` impls these traits; the macro's
//! emitted wrapper takes `&mut Proc: BifProcess` and a policy
//! parameter `P: SchedulingPolicy`.
//!
//! Scope doc: `docs/crates/dreamvm-bif-traits.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use dreamvm_error::Exception;

/// Hooks the `#[bif]`-generated wrapper invokes on the per-process
/// state to record exceptions and account for reductions.
pub trait BifProcess {
    /// Record the exception raised by the BIF body. The dispatch
    /// loop checks `is_non_value(result)` after each BIF call and
    /// consumes this exception.
    fn set_exception(&mut self, exc: Exception);

    /// Decrement the reduction counter by the post-scaling cost
    /// computed by the wrapper.
    fn charge_reductions(&mut self, cost: u32);
}

/// Per-pool monomorphization knobs the `#[bif]`-generated wrapper
/// const-folds against. Mirrors the same-named trait in
/// `dreamvm-interp`; v0.2 uses both via blanket impl so existing
/// code compiles unchanged.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Cost multiplier numerator (pool-scaled per BIF cost).
    const COST_MULTIPLIER_NUMERATOR: u32;
    /// Cost multiplier denominator (0 means treat as free BIF via checked_div).
    const COST_MULTIPLIER_DENOMINATOR: u32;
}
