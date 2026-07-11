//! The suspend-capability typestate (v0.8 B3,
//! `docs/rust-interop/03-env-and-suspend.md`).
//!
//! [`Env`](crate::Env) carries a sealed marker parameter `S: Pole` naming
//! whether the surrounding activation may park the process:
//!
//! - [`NoSuspend`] -- the `#[bif]` pole. A BIF expresses waiting through its
//!   return value (`NativeOutcome::Trap` / `AwaitMailbox` via the seam
//!   helpers), never by parking, so the suspend verbs are compile errors
//!   here.
//! - [`CanSuspend`] -- the suspendable pole (the fiber tier and the
//!   in-scheduler native-receive context, v0.8 phase C/D). Carries the
//!   suspension seam through the [`Pole::Carrier`] GAT.
//!
//! ## The encoding is load-bearing (spike-verified; do not "simplify")
//!
//! Suspend verbs are declared on the GENERIC `Env` impl with a per-METHOD
//! `where S: IsSuspendable` bound -- NOT on an `impl Env<.., CanSuspend>`
//! block. The two encodings are semantically equivalent but diagnostically
//! opposite: a concrete-impl encoding fails misuse during METHOD RESOLUTION
//! (a terse E0599 that never renders the diagnostic), while the
//! method-level bound keeps the method resolvable so misuse fails as a
//! PREDICATE OBLIGATION (E0277) -- which is what makes [`IsSuspendable`]'s
//! `#[diagnostic::on_unimplemented]` message actually appear.
//! rustc-verified in `spikes/type-skeleton` (the carrier-lifetime stress
//! ran the full tribunal with an invariant carrier under both lifetime
//! encodings); the promoted trybuild case pins it here.
//!
//! The carrier is type-level ABSENT on the `NoSuspend` pole
//! (`Carrier<'y> = ()`), so the marker monomorphizes away and a `BifEnv` is
//! byte-identical to the pre-typestate `Env`.

use std::cell::Cell;
use std::marker::PhantomData;

mod sealed {
    /// Seals [`super::Pole`] and [`super::IsSuspendable`]: the two poles are
    /// a closed set (a new pole would be a new suspension physics -- a design
    /// event, not an impl).
    pub trait Sealed {}
    impl Sealed for super::NoSuspend {}
    impl Sealed for super::CanSuspend {}
}

/// The suspend-capability pole of an [`Env`](crate::Env). Sealed: exactly
/// [`NoSuspend`] and [`CanSuspend`].
pub trait Pole: sealed::Sealed + 'static {
    /// The suspension seam the pole carries: type-level absent (`()`) on
    /// [`NoSuspend`]; the yield handle on [`CanSuspend`]. The `'y` lifetime
    /// is the suspendable activation's own scope.
    type Carrier<'y>: Sized;
}

/// The `#[bif]` pole: the surrounding activation must NOT park the process.
/// A BIF expresses waiting through its return value.
pub struct NoSuspend;

impl Pole for NoSuspend {
    type Carrier<'y> = ();
}

/// The suspendable pole: the surrounding activation may park (fiber tier /
/// in-scheduler native receive). Constructible only by the runtime seams
/// that own a real suspension context (phase C/D).
pub struct CanSuspend;

impl Pole for CanSuspend {
    type Carrier<'y> = Yielder<'y>;
}

/// Whether a pole permits the suspend verbs. Implemented ONLY by
/// [`CanSuspend`]; the suspend verbs carry a per-method
/// `where S: IsSuspendable` bound, so naming one from a `#[bif]` body is a
/// compile error that explains itself.
#[diagnostic::on_unimplemented(
    message = "a `#[bif]` body cannot suspend: `{Self}` is the non-suspending pole",
    label = "this verb parks the process, which a BIF must never do",
    note = "a BIF expresses waiting through its RETURN VALUE (the trap / await \
            seam helpers), never by parking. Suspend verbs exist only on \
            `Env<.., CanSuspend>` -- the fiber tier and the in-scheduler \
            native-receive context (docs/rust-interop/03-env-and-suspend.md)"
)]
pub trait IsSuspendable: Pole {}

impl IsSuspendable for CanSuspend {}

/// The yield handle a suspendable activation threads through its `Env` --
/// the coroutine yielder (fiber tier) or the internal-await producer
/// (in-scheduler), landing with phases C/D. Until then this is the
/// carrier's SHAPE: `&mut`-flavored and lifetime-INVARIANT over `'y`
/// (the `Cell` makes `'y` invariant), exactly the geometry the
/// carrier-lifetime stress test proved the borrow law robust under.
#[doc(hidden)]
pub struct Yielder<'y> {
    _invariant: PhantomData<Cell<&'y mut ()>>,
}
