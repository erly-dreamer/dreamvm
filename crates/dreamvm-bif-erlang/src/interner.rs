//! Thin bridge: `&dyn AtomInterner` -> concrete impl for BIF bodies.
//!
//! `Exception::badarith` (and its siblings) are generic over `I: AtomInterner`
//! which carries an implicit `Sized` bound. BIF function pointers take
//! `interner: &dyn AtomInterner`, which is an unsized reference -- passing it
//! directly to a generic `<I: AtomInterner>` method fails to compile.
//!
//! [`DynInterner`] is a zero-overhead newtype that wraps `&dyn AtomInterner`
//! and implements `AtomInterner` concretely, allowing BIF bodies to pass
//! `&DynInterner(&interner)` to the generic `Exception` constructors.
//!
//! This is a crate-internal detail; it is not part of the public API.

use dreamvm_error::AtomInterner;
use dreamvm_term::AtomIndex;

/// Concrete `AtomInterner` wrapper around `&dyn AtomInterner`.
///
/// Bridges the gap between `BifFn`'s `&dyn AtomInterner` parameter and
/// `Exception`'s generic `<I: AtomInterner>` constructors.
pub(crate) struct DynInterner<'a>(pub &'a dyn AtomInterner);

impl AtomInterner for DynInterner<'_> {
    #[inline]
    fn intern(&self, name: &str) -> AtomIndex {
        self.0.intern(name)
    }
}
