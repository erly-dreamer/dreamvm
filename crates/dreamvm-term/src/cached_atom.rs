//! Process-wide cached constant atoms -- the hot BIF-return / control-flow set.
//!
//! # Why this exists
//!
//! DREAM atoms are BOXED (`Boxed::Atom(AtomIndex)`, an `Rc`/`Arc`-refcounted
//! heap payload -- see the `tagged.rs` module-level deviation note on why N3
//! kept atoms boxed rather than immediate). Constructing one via
//! [`Term::atom`](crate::Term::atom) is a heap allocation plus an `Arc<str>`
//! refcount bump. On a return-`ok` storm (`counters:add`: 1.2M `ok` returns in
//! the perf row, `docs/perf/runs/counters-perop-cost-2026-07-10.md`) that
//! per-call alloc dominates.
//!
//! These helpers cache the fully-built boxed `Term` for the handful of atoms
//! that dominate BIF returns and interpreter control flow, and hand out a
//! `.clone()` -- one refcount bump, NO allocation, NO `Arc<str>` bump, and no
//! deallocation on drop (the cache keeps the payload alive).
//!
//! # The atomic-box requirement (arc A)
//!
//! The cache lives in a process-independent `static` shared by EVERY scheduler
//! thread, so the cached box MUST be ATOMICALLY (`Arc`) refcounted:
//! [`with_shared_boxes`](crate::with_shared_boxes) is the idiom (the same one
//! module-literal lowering and the JIT `shim_store_bool` `true`/`false` cache
//! use). A process-local (`Rc`) box in a shared `static` refcount-races across
//! scheduler threads into a double-free (the mix-compile `malloc(): unaligned
//! tcache chunk` corruption; arc A, `docs/perf/experiments/arc-a-refcount.md`).
//! `cached_atoms_are_atomically_boxed` pins this.
//!
//! # Representation identity
//!
//! Each cached atom is built through [`Term::atom`](crate::Term::atom), so it is
//! UNTABLED (index 0, generation [`UNTABLED_GEN`](crate::UNTABLED_GEN)) exactly
//! like a fresh `Term::atom(...)`. Equality, hashing, and `Display` all delegate
//! to the canonical `erly_symbols::Atom` (string content), so a cached `ok` is
//! indistinguishable from a freshly-built one to every consumer -- the same
//! guarantee the counters / atomics BIFs already relied on for their local
//! caches. Callers that need a TABLE slot pinned (`.index()` as a live lookup
//! key) must not use these; the only supported operations are `==`, `Hash`,
//! `Display`, pattern-match, store, and send -- which is the whole BIF-return
//! surface.

use std::sync::OnceLock;

use erly_symbols::Atom;

use crate::term::Term;
use crate::with_shared_boxes;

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
                        // Atomic (`Arc`) box: the cell is shared across scheduler
                        // threads, so a process-local `Rc` box would refcount-race
                        // (arc A). `Atom::known` is safe for these compile-time
                        // names (all well under the 255-char cap).
                        with_shared_boxes(|| Term::atom(Atom::known($name)))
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
    fn cached_atoms_are_atomically_boxed() {
        // The cache is a cross-scheduler-shared `static`; a process-local `Rc`
        // box would refcount-race into a double-free (arc A). Every cached atom
        // must be atomically boxed so it is safe to clone/drop across scheduler
        // threads. This mirrors the JIT `store_bool_caches_thread_shareable_terms`
        // guard for the `true`/`false` cache.
        assert!(
            Term::cached_ok().is_atomically_boxed(),
            "cached `ok` must be atomically boxed (safe cross-scheduler clone/drop; arc A)"
        );
        assert!(
            Term::cached_undefined().is_atomically_boxed(),
            "cached `undefined` must be atomically boxed (arc A)"
        );
        assert!(
            Term::cached_down().is_atomically_boxed(),
            "cached `DOWN` must be atomically boxed (arc A)"
        );
    }

    #[test]
    fn cached_atom_displays_as_its_name() {
        assert_eq!(format!("{}", Term::cached_ok()), "ok");
        assert_eq!(format!("{}", Term::cached_infinity()), "infinity");
    }
}
