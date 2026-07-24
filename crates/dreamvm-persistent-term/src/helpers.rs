//! Shared helpers for persistent_term BIF bodies.
//!
//! Centralises interner-free exception constructors for this module.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Exception constructors
// ---------------------------------------------------------------------------

/// Build a cached `erly_symbols::Atom` for a static ASCII name.
fn cached_atom(
    name: &'static str,
    cell: &'static OnceLock<erly_symbols::Atom>,
) -> erly_symbols::Atom {
    cell.get_or_init(|| {
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("ASCII atom is valid")
    })
    .clone()
}

/// `error:badarg`, raised for a missing key by `persistent_term:get/1`.
///
/// OTP raises bare `badarg` (not `{badkey, K}`) when no term is stored under
/// the requested key, unlike `maps:get/2` which includes the key in the
/// reason:
///
/// ```text
/// 1> persistent_term:get(missing_key).
/// ** exception error: bad argument
/// ```
pub(crate) fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// `error:{badarg, Key}`, the key-carrying variant.
///
/// `get/1` does not use this shape: it raises plain `badarg` per OTP. Kept
/// private so no BIF body accidentally uses the wrong shape.
#[allow(dead_code)]
fn badarg_with_key(key: Term) -> Exception {
    static BADARG: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag = Term::atom(cached_atom("badarg", &BADARG));
    let value = dreamvm_term::Term::tuple(vec![tag, key]);
    Exception::error(value)
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// Construct an atom `Term` from a static ASCII name, using a `OnceLock`
/// cache.
///
/// Used to build map keys for `info/0` without requiring an atom interner.
pub(crate) fn atom_term(name: &'static str, cell: &'static OnceLock<erly_symbols::Atom>) -> Term {
    Term::atom(cached_atom(name, cell))
}
