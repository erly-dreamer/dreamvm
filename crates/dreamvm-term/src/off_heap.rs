//! [`OffHeapTerm`]: the shared off-heap-detach primitive for non-root storage.
//!
//! # Why this exists
//!
//! Several VM data structures outlive the process that writes into them and are
//! NOT GC roots: ETS tables, the persistent_term store, and the timer wheel.
//! Under the C4 copying-collector flip (`unsafe-arena`) a term written by a
//! process is arena-resident in that process's collectable young `Region`; the
//! process's next slot-boundary minor GC bulk-reclaims those cells. A value left
//! sharing such a cell dangles the moment the writer GCs -- the recurring
//! ownership-boundary use-after-free class (ETS object-writer, heir-data,
//! timer-message). The fix is always the same: `copy_into(Arena::off_heap())`
//! detaches the value into the heap-independent, table-owned `Box`-RAII form
//! before it crosses into non-root storage.
//!
//! [`OffHeapTerm`] makes that detach the ONLY way to construct a stored value.
//! Its single field is private and its sole constructor [`OffHeapTerm::detach`]
//! runs the `copy_into(off_heap())` + [`Term::debug_assert_off_heap`] tripwire,
//! so a write path cannot store a process-collectable cell without going through
//! the detach -- the use-after-free class becomes a *type error*, not a runtime
//! hazard. `Deref<Target = Term>` lets every read site treat a `&OffHeapTerm` as
//! a `&Term` unchanged.
//!
//! This is the audit's "guard 2" (the compile-time half) generalised: ETS's
//! `Stored` and persistent_term's `OffHeap` re-base onto this primitive, and the
//! timer wheel adopts it so its detach is unskippable at compile time.
//!
//! OTP analogue: ETS, persistent_term, and the BIF timer service each
//! `copy_struct` the term into their own heap fragment / literal area, fully
//! independent of the process heap (`erl_db_util.c::db_store_term`,
//! `erl_bif_persistent.c`, `erl_hl_timer.c::create_tmo_msg`). [`OffHeapTerm`] is
//! that copy, expressed once as a type.
//!
//! Flip-OFF (`safe-cons-box` / `unsafe-arena` off): `copy_into(off_heap())` is
//! `clone()` (the `Box`-RAII path), so the shipped default build is
//! byte-identical -- the type is a behaviour-preserving wrapper there.

use crate::arena::Arena;
use crate::term::Term;

/// A [`Term`] GUARANTEED to be off-heap: table-owned `Box`-RAII / literal cells,
/// never any process's collectable young `Region`.
///
/// The compile-time half of the ownership-boundary escape guard ([`Term::
/// debug_assert_off_heap`] is the runtime half). The single field is private and
/// the sole constructor [`OffHeapTerm::detach`] runs `copy_into(Arena::off_heap())`
/// followed by the debug tripwire, so non-root storage (ETS, persistent_term,
/// the timer wheel) can only hold a value that went through the detach. That
/// makes the use-after-free class (a write storing a shared `clone` that dangles
/// after the writer GCs) a *type error*, not a runtime hazard.
/// `Deref<Target = Term>` lets read sites treat a `&OffHeapTerm` as a `&Term`
/// unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffHeapTerm(Term);

impl OffHeapTerm {
    /// Detach `t` into the table-owned off-heap arena and wrap it. The ONLY
    /// constructor: every value entering non-root storage passes through this
    /// `copy_into(Arena::off_heap())` (byte-identical to `clone` under flip-OFF).
    ///
    /// In a debug / test build (or under `DREAMVM_GC_LEAK_POISON`) the
    /// `debug_assert_off_heap` tripwire panics loudly here if the detached term
    /// still shares a collectable young-`Region` cell, turning a forgotten
    /// detach into a pinpointed failure AT the store instead of a later
    /// use-after-free far from the cause.
    #[inline]
    pub fn detach(t: &Term) -> OffHeapTerm {
        let off = t.copy_into(&mut Arena::off_heap());
        off.debug_assert_off_heap("OffHeapTerm::detach");
        OffHeapTerm(off)
    }

    /// Borrow the inner off-heap term (reads: copy-out, key extraction,
    /// match-spec, comparison).
    #[inline]
    pub fn as_term(&self) -> &Term {
        &self.0
    }

    /// Unwrap to the inner off-heap term by value (e.g. the timer fire path
    /// handing the stored `dest` / `msg` back to the scheduler).
    #[inline]
    pub fn into_term(self) -> Term {
        self.0
    }

    /// Replace tuple element `pos` (1-based) with `val`, DETACHING `val` first so
    /// the stored value stays fully off-heap. The only in-place mutator (ETS
    /// `update_element` / `update_counter`); the detach keeps the off-heap
    /// guarantee intact, so there is no `&mut Term` escape. A no-op if the inner
    /// term is not a tuple (matching the pre-validated ETS call site).
    #[inline]
    pub fn set_tuple_element(&mut self, pos: usize, val: &Term) {
        let detached = val.copy_into(&mut Arena::off_heap());
        detached.debug_assert_off_heap("OffHeapTerm::set_tuple_element");
        if let crate::repr_view::ReprViewMut::Tuple(elems) = self.0.view_mut() {
            elems[pos - 1] = detached;
        }
    }
}

impl std::ops::Deref for OffHeapTerm {
    type Target = Term;
    #[inline]
    fn deref(&self) -> &Term {
        &self.0
    }
}

// ---------------------------------------------------------------------------
// The universal EXACT term order (v0.8 B6 term services)
// ---------------------------------------------------------------------------
//
// `OffHeapTerm` is the shipped owning, heap-independent term shape (the design's
// `OwnedTerm` -- the B1 rename sweeps the name). Being ONE concrete type, it can
// carry BEAM's heterogeneous total order as a real `Ord` impl, which the
// VM-internal `Term(u64)` word cannot expose across the interop boundary. That
// is what lets native code hold a `BTreeMap<OwnedTerm, V>` / `sort_by` / do range
// queries whose iteration agrees byte-for-byte with `ets:ordered_set`.
//
// This is EXACT (`=:=`-family) order only. It delegates to the already
// source-anchored `Term: Ord` (`erts/emulator/beam/utils.c` `erts_cmp_compound`,
// `exact == 1`), so the same rank ladder and tie-breaks apply:
//   numbers < atoms < refs < funs < ports < pids < tuples < maps < nil
//           < lists < binaries
// and the two well-known traps `Term: Ord` already handles are inherited intact:
//   - the exact int-before-float tie-break on a numeric tie (`1` < `1.0`), which
//     is what makes the order TOTAL (differs from the coercing operators -- use
//     `cmp_arith` for `==`-family semantics);
//   - map ordering by SIZE first, then keys, then values, where flatmap keys are
//     compared in ATOM-INDEX order, not name order (`utils.c:1999`), and small
//     (flatmap) vs large (hashmap) maps share this size-first rule.
// The coercing arithmetic order (`==`) is the explicit [`OffHeapTerm::cmp_arith`]
// below -- never overloaded onto these operators.

impl PartialOrd for OffHeapTerm {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OffHeapTerm {
    /// The BEAM total term order (EXACT, `=:=`-family). Delegates to
    /// [`Term::cmp`], which is source-anchored to `erts_cmp_compound`
    /// (`exact == 1`); see the module note above for the rank ladder and the
    /// int-before-float / flatmap-key-index traps it inherits.
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl OffHeapTerm {
    /// The coercing ARITHMETIC comparison (`==`-family: the `<` / `=<` / `>=`
    /// / `>` operators), where a numerically-equal integer and float compare
    /// `Equal` (`1` and `1.0`). This is DELIBERATELY a named method, never the
    /// `Ord`/`PartialOrd` operators: those carry the EXACT total order (see
    /// [`Ord`] above), and silently overloading them onto the coercing order
    /// would make `BTreeMap<OffHeapTerm, _>` disagree with `ets:ordered_set`.
    ///
    /// Delegates to [`Term::cmp_arith`] (`erts/emulator/beam/erl_arith.c`
    /// `erl_lt`/`erl_ge`, `exact == 0`).
    #[inline]
    pub fn cmp_arith(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp_arith(&other.0)
    }
}

/// `OffHeapTerm == Term` so storage backends can compare a stored value against
/// a raw term (e.g. ETS `delete_object` retain-by-equality) without unwrapping.
impl PartialEq<Term> for OffHeapTerm {
    #[inline]
    fn eq(&self, other: &Term) -> bool {
        &self.0 == other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A constructed value passes `debug_assert_off_heap` -- the detach put it
    /// off-heap. Under flip-OFF the checker is a vacuous no-op; under flip-ON it
    /// confirms `copy_into(off_heap())` actually escaped the collectable arena.
    /// Either way this must NOT panic.
    #[test]
    fn detached_value_is_off_heap() {
        let live = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        let off = OffHeapTerm::detach(&live);
        // The sole constructor already asserts; re-assert through the borrow to
        // document the invariant the type carries.
        off.as_term().debug_assert_off_heap("OffHeapTerm test");
        assert_eq!(off, live, "detach is value-preserving (copy_into == clone)");
    }

    /// `into_term` round-trips the stored value back out unchanged.
    #[test]
    fn into_term_round_trips() {
        let t = Term::tuple(vec![Term::int(7), Term::nil()]);
        let off = OffHeapTerm::detach(&t);
        assert_eq!(off.into_term(), t);
    }

    /// `Deref` lets a `&OffHeapTerm` read as a `&Term` at any read site.
    #[test]
    fn deref_reads_as_term() {
        let t = Term::int(42);
        let off = OffHeapTerm::detach(&t);
        // Deref coercion: call a `Term` method straight on `&OffHeapTerm`.
        assert_eq!(*off, t);
    }

    use std::cmp::Ordering;

    fn off(t: Term) -> OffHeapTerm {
        OffHeapTerm::detach(&t)
    }

    /// The EXACT order (the `Ord` operators) puts a numerically-equal integer
    /// BEFORE a float -- the int-before-float tie-break that keeps the order
    /// total. This is the trap `lists:sort/1` (arithmetic) cannot express, so
    /// the differential oracle in `tests/ord_oracle.rs` deliberately avoids
    /// cross-type numeric ties and this pins the divergence directly.
    #[test]
    fn exact_order_puts_int_before_equal_float() {
        assert_eq!(
            off(Term::int(1)).cmp(&off(Term::float(1.0))),
            Ordering::Less
        );
        assert_eq!(
            off(Term::float(1.0)).cmp(&off(Term::int(1))),
            Ordering::Greater
        );
        // ... while unequal cross-type numbers order by value, same as arith.
        assert_eq!(
            off(Term::int(1)).cmp(&off(Term::float(1.5))),
            Ordering::Less
        );
    }

    /// The coercing ARITHMETIC order (`cmp_arith`) treats the same
    /// numerically-equal integer and float as `Equal` -- the `==`-family
    /// semantics, never overloaded onto the `Ord` operators above.
    #[test]
    fn cmp_arith_treats_equal_int_and_float_as_equal() {
        assert_eq!(
            off(Term::int(1)).cmp_arith(&off(Term::float(1.0))),
            Ordering::Equal
        );
        assert_eq!(
            off(Term::float(1.0)).cmp_arith(&off(Term::int(1))),
            Ordering::Equal
        );
        assert_eq!(
            off(Term::int(2)).cmp_arith(&off(Term::float(1.0))),
            Ordering::Greater
        );
    }
}
