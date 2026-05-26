//! [`AtomInterner`] -- the interface for interning atom names to `AtomIndex`.
//!
//! Pre-built exception constructors (e.g. `Exception::badarg`) need to
//! materialise atom terms like `badarg`, `badarith`, etc. at construction
//! time. At v0.1, no atom table is available in this crate; instead, each
//! constructor that needs an atom takes an `&impl AtomInterner` and
//! calls it to produce the `AtomIndex`.
//!
//! `dreamvm-atom-table` (same layer 5) will implement this trait on its
//! `AtomTable` type. The trait lives here so that `dreamvm-error` stays
//! decoupled from `dreamvm-atom-table` while remaining composable.

use dreamvm_term::AtomIndex;

/// Interface for interning atom names to in-VM `AtomIndex` values.
///
/// Implemented by `dreamvm-atom-table::AtomTable`. v0.1 callers pass
/// an `&impl AtomInterner` to any `Exception` constructor that
/// produces atom-valued terms.
///
/// `intern` takes `&self` because `AtomTable` uses interior mutability
/// (`RwLock` per shard) and is designed for shared concurrent access.
/// A `&mut self` signature would force callers to hold exclusive access,
/// defeating the shared-access pattern the table is built for.
///
/// The trait returns `AtomIndex` (not `Result<AtomIndex, _>`). Pre-built
/// exception atoms (`badarg`, `badarith`, etc.) are short ASCII strings
/// that never fail to intern under any reasonable cap. If a future
/// implementation needs to surface errors, callers should use `.expect()`
/// at the constructor call site to keep the trait signature clean.
///
/// O(1) amortised on a hot table; allocates on first intern.
pub trait AtomInterner {
    /// Interns `name` and returns its canonical `AtomIndex`.
    ///
    /// Idempotent: two calls with the same `name` return equivalent
    /// `AtomIndex` values (equal under `AtomIndex`'s `PartialEq`).
    fn intern(&self, name: &str) -> AtomIndex;
}
