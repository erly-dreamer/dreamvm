//! Shared test helpers for BIF tests.
//!
//! v0.2: BIFs use `Exception::badarith_no_interner()` and `OnceLock`-cached
//! atoms instead of taking an `&dyn AtomInterner`. The canonical way to
//! construct expected atom Terms in assertions is via `Term::atom`.

// Each function here is used by at least one integration-test binary.
// Not every binary uses every helper, so dead_code warnings are expected and suppressed.
#![allow(dead_code)]

use dreamvm_term::Term;
use erly_symbols::Atom;

/// Construct the atom `badarith` as a `Term` the same way `Exception::badarith_no_interner`
/// does -- via `Term::atom(Atom::from_utf8(b"badarith"))`.
pub fn badarith_term() -> Term {
    let atom = Atom::from_utf8(b"badarith").expect("badarith is valid ASCII");
    Term::atom(atom)
}

/// Construct the atom `badarg` as a `Term` via `Term::atom`.
pub fn badarg_term() -> Term {
    let atom = Atom::from_utf8(b"badarg").expect("badarg is valid ASCII");
    Term::atom(atom)
}

/// Construct the atom `true` as a `Term` via `Term::atom`.
pub fn true_term() -> Term {
    let atom = Atom::from_utf8(b"true").expect("true is valid ASCII");
    Term::atom(atom)
}

/// Construct the atom `false` as a `Term` via `Term::atom`.
pub fn false_term() -> Term {
    let atom = Atom::from_utf8(b"false").expect("false is valid ASCII");
    Term::atom(atom)
}
