//! Constants and utilities for conversion between Rust string-likes and Elixir atoms.

use crate::atoms;
use crate::serde::Error;
use crate::{Encoder, Env, Term, types::atom::Atom};

atoms! {
    /// Serde's absence and unit atom.
    nil,
    /// Rust `Result::Ok` tag.
    ok,
    /// Rust `Result::Err` tag.
    error,
    /// Boolean true atom.
    true_ = "true",
    /// Boolean false atom.
    false_ = "false",
    /// Conventional undefined atom retained from the upstream table.
    undefined,
    /// Non-finite NaN marker used by the configurable serializer internals.
    nan,
    /// Positive-infinity marker used by the configurable serializer internals.
    inf,
    /// Negative-infinity marker used by the configurable serializer internals.
    neg_inf,
    /// Elixir struct-marker map key.
    __struct__,
}

/**
 * Attempts to create an atom term from the provided string (if the atom already exists in the atom table). If not, returns a string term.
 *
 * # Errors
 *
 * Returns [`Error::InvalidStringable`] if `string` cannot be probed as an
 * existing atom (a lookup fault, not an ordinary "atom does not exist yet"
 * outcome, which falls back to a string term instead).
 */
pub fn str_to_term<'a>(env: &Env<'a>, string: &str) -> Result<Term<'a>, Error> {
    match Atom::try_from_bytes(*env, string.as_bytes()) {
        Ok(Some(term)) => Ok(term.encode(*env)),
        Ok(None) => Ok(string.encode(*env)),
        _ => Err(Error::InvalidStringable),
    }
}

/**
 * Attempts to create a `String` from the term.
 *
 * # Errors
 *
 * Returns [`Error::InvalidStringable`] if `term` is not an atom, and
 * [`Error::InvalidAtom`] if it is an atom but its text cannot be decoded.
 */
pub fn term_to_string(term: &Term) -> Result<String, Error> {
    if term.is_atom() {
        term.atom_to_string().or(Err(Error::InvalidAtom))
    } else {
        Err(Error::InvalidStringable)
    }
}
