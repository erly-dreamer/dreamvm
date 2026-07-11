//! `dreamvm:` module -- DREAM-native observability BIFs (NIF-3).
//!
//! The `dreamvm:` namespace is first-party (not an OTP module): it exposes
//! DREAM's own runtime introspection. NIF-3 adds `dreamvm:resource_info/0,1`, a
//! live view of the NIF resource types registered via `#[resource]` and their
//! current live-instance counts (the count each type's allocations bumps at
//! construction and decrements at drop -- see `dreamvm_resources`).
//!
//! This is a diagnostic surface, not a BEAM-compat one: there is no OTP
//! `erlang:resource_info` to differentially match. It is a purely additive
//! extension (CLAUDE.md: extensions are additive; pure-BEAM code never calls
//! `dreamvm:*`).

use dreamvm_error::Exception;
use dreamvm_resources::{resource_info_all, resource_info_one};
use dreamvm_term::Term;
use erly_symbols::Atom;

/// An untabled, content-addressed atom term from a first-party name. No interner
/// (the name is compile-time / registry data, bounded by the type set, never by
/// input), so it needs no atom table.
fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

/// `dreamvm:resource_info/0` -- a map `#{TypeName => LiveCount}` over every
/// registered NIF resource type.
///
/// Keys are the atoms each type declared as its `#[resource]` name; values are
/// the current live-instance counts. Types with zero live instances still
/// appear (they are registered at link time), so the key set is stable across
/// calls -- useful for a leak watch (`dreamvm:resource_info()` before/after).
#[dreamvm_bif_macro::bif(module = "dreamvm", name = "resource_info", arity = 0, cost = 1)]
pub fn bif_dreamvm_resource_info_0() -> Result<Term, Exception> {
    let pairs = resource_info_all()
        .into_iter()
        .map(|(name, count)| (atom(name), Term::int(count as i64)))
        .collect();
    Ok(Term::map_from_pairs(pairs))
}

/// `dreamvm:resource_info/1` -- the live-instance count for a single resource type
/// named by an atom, or the atom `undefined` if no such type is registered.
///
/// A non-atom argument is `badarg` (a type error on the caller's part); an
/// atom naming an unregistered type is a legitimate query that answers
/// `undefined` rather than raising.
#[dreamvm_bif_macro::bif(module = "dreamvm", name = "resource_info", arity = 1, cost = 1)]
pub fn bif_dreamvm_resource_info_1(type_name: Term) -> Result<Term, Exception> {
    let name = type_name
        .as_atom()
        .ok_or_else(Exception::badarg_no_interner)?;
    match resource_info_one(name.atom().as_str()) {
        Some(count) => Ok(Term::int(count as i64)),
        None => Ok(atom("undefined")),
    }
}
