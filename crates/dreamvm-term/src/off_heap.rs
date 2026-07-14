//! Detached terms for storage that is not a process GC root.
//!
//! ETS tables, `persistent_term`, and timers can outlive the process that
//! supplies a value. [`OffHeapTerm::detach`] copies that value into
//! heap-independent storage before it is retained. The private field prevents
//! callers from constructing an `OffHeapTerm` without performing the copy.
//!
//! OTP analogue: ETS, persistent_term, and the BIF timer service each
//! `copy_struct` the term into their own heap fragment / literal area, fully
//! independent of the process heap (`erl_db_util.c::db_store_term`,
//! `erl_bif_persistent.c`, `erl_hl_timer.c::create_tmo_msg`). [`OffHeapTerm`] is
//! that copy, expressed once as a type.
//!
//! Without `unsafe-arena`, detaching has the same observable value semantics as
//! cloning because terms already use independently owned cells.

use crate::arena::Arena;
use crate::term::Term;

/// A [`Term`] detached from every process-owned collectable region.
///
/// Its only constructor, [`OffHeapTerm::detach`], copies through
/// [`Arena::off_heap`] and runs the debug ownership check. `Deref<Target =
/// Term>` lets read paths borrow the detached value as an ordinary term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffHeapTerm(Term);

// SAFETY: `OffHeapTerm` can only be created by copying through
// `Arena::off_heap`. That destination never allocates in a process Region:
// cons cells use immutable heap-independent storage and every boxed payload
// uses atomic `Arc` ownership. The private field and detaching mutator preserve
// that invariant, so moving or sharing the owner between threads cannot expose
// a process-local `Rc` or collectable cell.
unsafe impl Send for OffHeapTerm {}
// SAFETY: the same detached-storage invariant applies to shared access. The
// wrapper exposes only `&Term`; its sole mutation API requires `&mut self` and
// detaches the replacement before storing it.
unsafe impl Sync for OffHeapTerm {}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<OffHeapTerm>();
};

impl OffHeapTerm {
    /// Detach `t` into heap-independent storage.
    ///
    /// In a debug / test build (or under `DREAMVM_GC_LEAK_POISON`) the
    /// the ownership check panics if the result still reaches a collectable
    /// process-region cell.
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

    /// Replace tuple element `pos` (1-based) with `val`, detaching both the
    /// tuple and the replacement first. The fresh root preserves value
    /// semantics when another [`OffHeapTerm`] clone shares the old root.
    ///
    /// This is the only mutation used by ETS `update_element` and
    /// `update_counter`. A no-op if the inner term is not a tuple, matching the
    /// pre-validated ETS call site.
    #[inline]
    pub fn set_tuple_element(&mut self, pos: usize, val: &Term) {
        // Under `unsafe-arena`, cloning an off-heap boxed term shares its
        // atomic `Arc<Boxed>` root. An `&mut OffHeapTerm` is therefore not by
        // itself proof that the pointed-to tuple is unique. Re-detaching makes
        // a fresh root before `view_mut` creates a mutable payload reference.
        let mut root = Self::detach(&self.0).into_term();
        let replacement = Self::detach(val).into_term();
        // `root` came from a fresh detach and has one atomic root owner. Use the
        // crate-private projection directly so public `Term::view_mut`'s COW
        // step does not turn this off-heap value back into process-local storage.
        if let crate::repr_view::ReprViewMut::Tuple(elems) = crate::tagged::view_mut(&mut root) {
            elems[pos - 1] = replacement;
            self.0 = root;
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

impl std::borrow::Borrow<Term> for OffHeapTerm {
    #[inline]
    fn borrow(&self) -> &Term {
        self.as_term()
    }
}

impl std::hash::Hash for OffHeapTerm {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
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

    /// Updating one clone must not mutate a sibling that shares the same
    /// atomic boxed root under `unsafe-arena`.
    #[test]
    fn tuple_update_preserves_clone_value_semantics() {
        let original = OffHeapTerm::detach(&Term::tuple2(Term::int(1), Term::int(2)));
        let mut updated = original.clone();

        updated.set_tuple_element(2, &Term::int(99));

        assert_eq!(original, Term::tuple2(Term::int(1), Term::int(2)));
        assert_eq!(updated, Term::tuple2(Term::int(1), Term::int(99)));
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
