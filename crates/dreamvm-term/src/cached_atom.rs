//! Process-wide cached constant atoms -- the hot BIF-return / control-flow set.
//!
//! # Why this exists
//!
//! Atoms are immediate words (`(registry_index << 3) | TAG_ATOM`),
//! so constructing one via [`Term::atom`](crate::Term::atom) no longer allocates
//! -- but it still does a process-global [`crate::atom_registry`] intern lookup
//! (an `RwLock` read + hash probe) per call to recover the canonical index. On a
//! profiled `counters:add` loop, 1.2 million `ok` returns made that lookup
//! measurable.
//!
//! These helpers cache the canonical registry index for the handful of atoms
//! that dominate BIF returns and interpreter control flow, then encode a fresh
//! immediate word on each call. That is a bare integer operation with no
//! registry lookup, allocation, or drop work.
//!
//! # Cross-scheduler safety
//!
//! The cache lives in a process-independent `static` shared by every scheduler
//! thread. It stores only a `u32` registry index, never the process-local
//! [`Term`] wrapper. Immediate atoms carry no allocation or refcount.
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
/// by its own process-wide `OnceLock<u32>` registry index.
macro_rules! cached_atoms {
    ($($(#[$doc:meta])* $method:ident => $name:literal),+ $(,)?) => {
        impl Term {
            $(
                $(#[$doc])*
                #[doc = concat!("Returns the process-wide cached `",
                    $name, "` immediate atom; see the module docs.")]
                #[inline]
                pub fn $method() -> Term {
                    static CELL: OnceLock<u32> = OnceLock::new();
                    let index = *CELL.get_or_init(|| {
                        // `Atom::known` is safe for these compile-time names
                        // (all are below the 255-character atom limit).
                        crate::atom_registry::intern_atom(&Atom::known($name)).index()
                    });
                    Term::from_raw_word(crate::tagged::atom_encode(index))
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

impl Term {
    /// Read this term as an exact BEAM boolean.
    ///
    /// Returns `Some(true)` for the atom `true`, `Some(false)` for the atom
    /// `false`, and `None` for every other term. BEAM booleans are atoms rather
    /// than a separate term type.
    ///
    /// Immediate atom words carry the process-wide canonical registry index.
    /// Comparing those words with the cached canonical boolean words avoids an
    /// atom-registry projection and string comparison on guard hot paths while
    /// remaining independent of any one VM's atom-admission table.
    #[inline]
    pub fn as_boolean(&self) -> Option<bool> {
        let word = self.raw_word();
        if word & crate::tagged::TAG_MASK != crate::tagged::TAG_ATOM {
            return None;
        }
        if word == Self::cached_true().raw_word() {
            Some(true)
        } else if word == Self::cached_false().raw_word() {
            Some(false)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AtomIndex;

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
        // Idempotent: the OnceLock hands out the same canonical index every time.
        assert_eq!(Term::cached_ok(), Term::cached_ok());
    }

    #[test]
    fn cached_atoms_are_shareable_immediates() {
        // The cache is a cross-scheduler-shared `static`. Immediate atoms carry
        // no refcount, so they are trivially safe to clone/drop across scheduler
        // threads -- `is_atomically_owned()` reports `true` for a non-boxed word,
        // which is exactly the cross-scheduler-share safety the cache needs
        // (the arc-A boxed-atom double-free class does not exist for immediates).
        assert!(
            Term::cached_ok().is_atomically_owned(),
            "cached `ok` is an immediate word -- safe cross-scheduler clone/drop"
        );
        assert!(
            Term::cached_undefined().is_atomically_owned(),
            "cached `undefined` is an immediate word"
        );
        assert!(
            Term::cached_down().is_atomically_owned(),
            "cached `DOWN` is an immediate word"
        );
    }

    #[test]
    fn cached_atom_displays_as_its_name() {
        assert_eq!(format!("{}", Term::cached_ok()), "ok");
        assert_eq!(format!("{}", Term::cached_infinity()), "infinity");
    }

    #[test]
    fn boolean_projection_uses_canonical_immediate_identity() {
        assert_eq!(Term::cached_true().as_boolean(), Some(true));
        assert_eq!(Term::cached_false().as_boolean(), Some(false));
        assert_eq!(Term::cached_ok().as_boolean(), None);
        assert_eq!(Term::int(1).as_boolean(), None);

        // Packed AtomIndex fields are not atom identity. Term construction
        // re-canonicalizes them through the process registry, after which the
        // exact immediate-word check must still recognize the boolean.
        let forged_packing = AtomIndex::pack(Atom::known("true"), 12_345, 7);
        assert_eq!(Term::atom_indexed(forged_packing).as_boolean(), Some(true));
    }
}
