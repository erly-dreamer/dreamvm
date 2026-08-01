//! Shared test helpers for BIF tests.
//!
//! Exception constructors use canonical atoms directly. Expected atom terms
//! in assertions should therefore use `Term::atom` too.

// Each function here is used by at least one integration-test binary.
// Not every binary uses every helper, so dead_code warnings are expected and suppressed.
#![allow(dead_code)]

use dreamvm_term::Term;
use erly_symbols::Atom;

/// Construct the atom `badarith` as a `Term`.
///
/// # Panics
///
/// Never panics: `"badarith"` is a fixed ASCII literal, so
/// `Atom::from_utf8` always succeeds.
pub fn badarith_term() -> Term {
    let atom = Atom::from_utf8(b"badarith").expect("badarith is valid ASCII");
    Term::atom(atom)
}

/// Construct the atom `badarg` as a `Term` via `Term::atom`.
///
/// # Panics
///
/// Never panics: `"badarg"` is a fixed ASCII literal, so
/// `Atom::from_utf8` always succeeds.
pub fn badarg_term() -> Term {
    let atom = Atom::from_utf8(b"badarg").expect("badarg is valid ASCII");
    Term::atom(atom)
}

/// Construct the atom `true` as a `Term` via `Term::atom`.
///
/// # Panics
///
/// Never panics: `"true"` is a fixed ASCII literal, so `Atom::from_utf8`
/// always succeeds.
pub fn true_term() -> Term {
    let atom = Atom::from_utf8(b"true").expect("true is valid ASCII");
    Term::atom(atom)
}

/// Construct the atom `false` as a `Term` via `Term::atom`.
///
/// # Panics
///
/// Never panics: `"false"` is a fixed ASCII literal, so `Atom::from_utf8`
/// always succeeds.
pub fn false_term() -> Term {
    let atom = Atom::from_utf8(b"false").expect("false is valid ASCII");
    Term::atom(atom)
}
