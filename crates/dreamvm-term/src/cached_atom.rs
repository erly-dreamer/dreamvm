//! Process-wide cached constant atoms -- the hot BIF-return / control-flow set.
//!
//! # Why this exists
//!
//! Atoms are IMMEDIATE words (task #40 flip: `(registry_index << 3) | TAG_ATOM`),
//! so constructing one via [`Term::atom`](crate::Term::atom) no longer allocates
//! -- but it still does a process-global [`crate::atom_registry`] intern lookup
//! (an `RwLock` read + hash probe) per call to recover the canonical index. On a
//! return-`ok` storm (`counters:add`: 1.2M `ok` returns in the perf row,
//! `docs/perf/runs/counters-perop-cost-2026-07-10.md`) that per-call lookup adds
//! up.
//!
//! These helpers cache the fully-built immediate `Term` for the handful of atoms
//! that dominate BIF returns and interpreter control flow, and hand out a
//! `.clone()` -- a bare word copy, with NO registry lookup, NO allocation, and a
//! no-op drop.
//!
//! # Cross-scheduler safety
//!
//! The cache lives in a process-independent `static` shared by EVERY scheduler
//! thread. Immediate atoms carry no refcount, so a cached atom is trivially safe
//! to clone/drop across scheduler threads -- the arc-A boxed-atom double-free
//! class (a process-local `Rc` box in a shared `static`) does not exist for
//! immediates. `cached_atoms_are_shareable_immediates` pins this.
//!
//! # Representation identity
//!
//! Each cached atom is built through [`Term::atom`](crate::Term::atom), so it
//! carries the canonical registry index exactly like a fresh `Term::atom(...)`.
//! Equality, hashing, and `Display` all delegate to the canonical
//! `erly_symbols::Atom` (string content), so a cached `ok` is indistinguishable
//! from a freshly-built one to every consumer.

use std::sync::OnceLock;

use erly_symbols::Atom;

use crate::term::Term;

/// Define one `Term`-returning associated fn per cached atom name, each backed
/// by its own process-wide `OnceLock<Term>`.
macro_rules! cached_atoms {
    ($($(#[$doc:meta])* $method:ident => $name:literal),+ $(,)?) => {
        impl Term {
            $(
                $(#[$doc])*
                #[doc = concat!("Returns a clone of the process-wide cached `",
                    $name, "` atom (atomically boxed; see the module docs).")]
                #[inline]
                pub fn $method() -> Term {
                    static CELL: OnceLock<Term> = OnceLock::new();
                    CELL.get_or_init(|| {
                        // An immediate atom word (no box, no refcount): shared
                        // safely across scheduler threads. `Atom::known` is safe
                        // for these compile-time names (all under the 255-char cap).
                        Term::atom(Atom::known($name))
                    })
                    .clone()
                }
            )+
        }
    };
}

cached_atoms! {
    /// The single most common BIF return and gen_server reply tag.
    cached_ok => "ok",
    /// The `{error, _}` / catch tag.
    cached_error => "error",
    /// The boolean `true` (guard BIFs, comparisons, `and`/`or`).
    cached_true => "true",
    /// The boolean `false`.
    cached_false => "false",
    /// The `undefined` default (ETS misses, proplist defaults, gen defaults).
    cached_undefined => "undefined",
    /// The `badarg` exception reason (the dominant BIF error).
    cached_badarg => "badarg",
    /// The `$gen_call` protocol tag.
    cached_gen_call => "$gen_call",
    /// The `$gen_cast` protocol tag.
    cached_gen_cast => "$gen_cast",
    /// The gen_server `reply` tag.
    cached_reply => "reply",
    /// The gen_server `noreply` tag.
    cached_noreply => "noreply",
    /// The `EXIT` / trap-exit signal tag.
    cached_exit => "EXIT",
    /// The `normal` process-exit reason.
    cached_normal => "normal",
    /// The `DOWN` monitor-message tag.
    cached_down => "DOWN",
    /// The empty-list-vs-atom sentinel `nil` name (distinct from `[]`).
    cached_value => "value",
    /// The `infinity` timeout.
    cached_infinity => "infinity",
    /// The `timeout` reason.
    cached_timeout => "timeout",
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_atom_equals_fresh_atom() {
        // A cached atom must be `==` to a freshly-built one: equality delegates
        // to the canonical `erly_symbols::Atom` string content.
        assert_eq!(Term::cached_ok(), Term::atom(Atom::known("ok")));
        assert_eq!(Term::cached_error(), Term::atom(Atom::known("error")));
        assert_eq!(Term::cached_badarg(), Term::atom(Atom::known("badarg")));
        assert_eq!(
            Term::cached_gen_call(),
            Term::atom(Atom::known("$gen_call"))
        );
    }

    #[test]
    fn distinct_names_are_not_equal() {
        assert_ne!(Term::cached_ok(), Term::cached_error());
        assert_ne!(Term::cached_true(), Term::cached_false());
    }

    #[test]
    fn repeated_calls_return_equal_terms() {
        // Idempotent: the OnceLock hands out equal clones every time.
        assert_eq!(Term::cached_ok(), Term::cached_ok());
    }

    #[test]
    fn cached_atoms_are_shareable_immediates() {
        // The cache is a cross-scheduler-shared `static`. Immediate atoms carry
        // no refcount, so they are trivially safe to clone/drop across scheduler
        // threads -- `is_atomically_boxed()` reports `true` for a non-boxed word,
        // which is exactly the cross-scheduler-share safety the cache needs
        // (the arc-A boxed-atom double-free class does not exist for immediates).
        assert!(
            Term::cached_ok().is_atomically_boxed(),
            "cached `ok` is an immediate word -- safe cross-scheduler clone/drop"
        );
        assert!(
            Term::cached_undefined().is_atomically_boxed(),
            "cached `undefined` is an immediate word"
        );
        assert!(
            Term::cached_down().is_atomically_boxed(),
            "cached `DOWN` is an immediate word"
        );
    }

    #[test]
    fn cached_atom_displays_as_its_name() {
        assert_eq!(format!("{}", Term::cached_ok()), "ok");
        assert_eq!(format!("{}", Term::cached_infinity()), "infinity");
    }
}
