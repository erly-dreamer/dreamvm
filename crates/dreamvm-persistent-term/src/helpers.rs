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

/// `error:badarg` on a missing key -- matches OTP's `persistent_term:get/1`
/// exception shape.
///
/// OTP raises `badarg` (not `{badkey, K}`) for a missing persistent-term key:
///
/// ```text
/// 1> persistent_term:get(missing_key).
/// ** exception error: bad argument
/// ```
///
/// OTP source: `erts/emulator/beam/erl_bif_persistent.c`
/// `persistent_term_get_2` -- calls `BIF_ERROR(BIF_P, BADARG)` when the key
/// is not found. The raw `BADARG` expands to just `badarg` (no key value in
/// the reason), unlike `maps:get/2` which raises `{badkey, K}`.
///
/// OTP source: `erts/preloaded/src/persistent_term.erl` spec line 192
/// ("This function fails with a `badarg` exception if no term has been stored
/// with the key `Key`").
pub(crate) fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// `error:{badarg, Key}` -- used only if we ever want to return the key in
/// the reason. NOT used by `get/1` (which raises plain `badarg` per OTP).
///
/// Kept private so no BIF body accidentally uses the wrong shape.
#[allow(dead_code)]
fn badarg_with_key(key: Term) -> Exception {
    static BADARG: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag = Term::atom(cached_atom("badarg", &BADARG));
    let value = dreamvm_term::Term(dreamvm_term::Repr::Tuple(Box::new(vec![tag, key])));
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
