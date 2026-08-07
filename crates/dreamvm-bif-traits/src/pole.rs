//! Internal suspend-capability markers for [`Env`](crate::Env).
//!
//! [`Env`](crate::Env) carries a sealed marker parameter `S: Pole` naming
//! whether the surrounding activation may park the process:
//!
//! - [`NoSuspend`] is the implemented `#[bif]` pole. A BIF expresses waiting
//!   through its return value rather than parking its Rust stack.
//! - [`CanSuspend`] is compile-test scaffolding for a possible activation backed
//!   by a real suspension carrier. No runtime constructs this pole today, and
//!   `dreamvm-native` does not expose it to application authors. Fibers use
//!   their own scheduler request protocol.
//!
//! The hidden probe on `Env` uses a per-method `S: IsSuspendable` bound so an
//! attempted suspend from `NoSuspend` produces the custom compiler diagnostic.
//! `NoSuspend::Carrier` is `()`, so the marker adds no runtime state.

use std::cell::Cell;
use std::marker::PhantomData;

mod sealed {
    /// Seals [`super::Pole`] and [`super::IsSuspendable`] to the two runtime
    /// capability states.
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

/// Internal scaffold for a possible suspendable activation.
///
/// No runtime constructs this type. The application SDK deliberately does not
/// re-export it; the usable suspend-and-resume API is `Fiber`.
pub struct CanSuspend;

impl Pole for CanSuspend {
    type Carrier<'y> = Yielder<'y>;
}

/// Whether a pole permits a suspend method. Implemented only by
/// [`CanSuspend`].
#[diagnostic::on_unimplemented(
    message = "a `#[bif]` body cannot suspend: `{Self}` is the non-suspending pole",
    label = "this verb parks the process, which a BIF must never do",
    note = "a BIF expresses waiting through its return value, never by parking. \
            Use a trapping or dirty BIF, or move the work into a process home; \
            see docs/reference/rust-sdk/env-and-suspend.md"
)]
pub trait IsSuspendable: Pole {}

impl IsSuspendable for CanSuspend {}

/// Placeholder carrier for the reserved suspendable pole.
///
/// Its `&mut`-shaped lifetime is invariant (`Cell` makes `'y` invariant), so
/// compile tests exercise the same borrowing constraints a real carrier will
/// need. It is not currently constructed by an application-facing runtime.
#[doc(hidden)]
pub struct Yielder<'y> {
    _invariant: PhantomData<Cell<&'y mut ()>>,
}
