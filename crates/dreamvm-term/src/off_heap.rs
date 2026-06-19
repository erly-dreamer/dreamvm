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
}
