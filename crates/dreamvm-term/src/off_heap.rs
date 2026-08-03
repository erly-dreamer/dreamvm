//! Detached terms for storage that is not a process GC root.
//!
//! ETS tables, `persistent_term`, and timers can outlive the process that
//! supplies a value. [`OffHeapTerm::detach`] copies that value into
//! heap-independent storage before it is retained. The private field prevents
//! callers from constructing an `OffHeapTerm` without performing the copy.
//!
//! OTP analogue: ETS, persistent_term, and the BIF timer service each
//! `copy_struct` the term into their own heap fragment or literal area, fully
//! independent of the process heap (`db_store_term`, `create_tmo_msg`).
//! [`OffHeapTerm`] is that copy, expressed once as a type.
//!
//! Without `unsafe-arena`, detaching has the same observable value semantics as
//! cloning because terms already use independently owned cells.

use crate::arena::{Arena, OffHeapScope};
use crate::term::Term;

/// A [`Term`] detached from every process-owned collectable region.
///
/// Its only constructor, [`OffHeapTerm::detach`], copies through
/// [`Arena::off_heap`] and runs the debug ownership check. `Deref<Target =
/// Term>` lets read paths borrow the detached value as an ordinary term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffHeapTerm(Term);

/// Why a detached tuple element could not be replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TupleElementError {
    /// The stored value is not a tuple.
    NotTuple,
    /// `position` is not in the tuple's one-based element range.
    OutOfBounds {
        /// Requested one-based position.
        position: usize,
        /// Number of elements in the tuple.
        arity: usize,
    },
}

impl std::fmt::Display for TupleElementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotTuple => f.write_str("stored term is not a tuple"),
            Self::OutOfBounds { position, arity } => write!(
                f,
                "tuple position {position} is outside the one-based range 1..={arity}"
            ),
        }
    }
}

impl std::error::Error for TupleElementError {}

// SAFETY: `OffHeapTerm` can only be created by copying through
// `Arena::off_heap`. That destination never allocates in a process Region:
// cons cells use immutable heap-independent storage and every boxed payload
// uses atomic `Arc` ownership. The private field and detaching mutator preserve
// that invariant, so moving or sharing the owner between threads cannot expose
// a process-local `Rc` or collectable cell.
unsafe impl Send for OffHeapTerm {}
// SAFETY: the same detached-storage invariant applies to shared access. The
// wrapper exposes only `&Term`; its sole mutation API requires `&mut self` and
// detaches the replacement before storing it. A shared HAMT has one derived
// iteration cache: its `OnceLock` is the only mutable field, every candidate
// contains immutable detached handles, and publication makes all racing
// readers reuse one complete snapshot without changing map identity.
unsafe impl Sync for OffHeapTerm {}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<OffHeapTerm>();
};

impl OffHeapTerm {
    /// Certify a term constructed while an [`crate::OffHeapScope`] was active.
    ///
    /// VM boundary transforms use this after rebuilding an already-detached
    /// graph. Keeping the constructor crate-private prevents ordinary callers
    /// from bypassing [`Self::detach`].
    #[inline]
    pub(crate) fn from_detached(term: Term) -> Self {
        term.debug_assert_off_heap("OffHeapTerm::from_detached");
        Self(term)
    }

    /// Detach `t` into heap-independent storage.
    ///
    /// In a debug / test build (or under `DREAMVM_GC_LEAK_POISON`) the
    /// ownership check panics if the result still reaches a process-arena cons
    /// or process-local boxed payload.
    #[inline]
    pub fn detach(t: &Term) -> OffHeapTerm {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_detach_root(crate::tagged::is_heap_word(t.raw_word()));
        if !crate::tagged::is_heap_word(t.raw_word()) {
            return OffHeapTerm(Term::from_raw_word(t.raw_word()));
        }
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

    /// Replace tuple element `pos` (1-based) with `val`, detaching the
    /// replacement first.
    ///
    /// A uniquely owned tuple is updated in place. When another
    /// [`OffHeapTerm`] shares the outer tuple under `unsafe-arena`, this copies
    /// only the tuple slots into a fresh atomic root. Nested detached values
    /// remain immutable and may be shared.
    ///
    /// This is the only mutation used by ETS `update_element` and
    /// `update_counter`. Invalid term types and positions are reported without
    /// changing the stored value.
    ///
    /// # Errors
    ///
    /// Returns [`TupleElementError::NotTuple`] if the stored term is not a
    /// tuple, or [`TupleElementError::OutOfBounds`] if `pos` (one-based) is
    /// not in `1..=arity`.
    #[inline]
    pub fn set_tuple_element(&mut self, pos: usize, val: &Term) -> Result<(), TupleElementError> {
        let crate::repr_view::ReprView::Tuple(elems) = self.0.view() else {
            return Err(TupleElementError::NotTuple);
        };
        let arity = elems.len();
        let Some(index) = pos.checked_sub(1).filter(|&index| index < arity) else {
            return Err(TupleElementError::OutOfBounds {
                position: pos,
                arity,
            });
        };

        let replacement = Self::detach(val).into_term();
        if crate::tagged::boxed_strong_count(self.0.raw_word()) == 1 {
            let crate::repr_view::ReprViewMut::Tuple(elems) = crate::tagged::view_mut(&mut self.0)
            else {
                unreachable!("tuple validation and mutable projection disagree");
            };
            elems[index] = replacement;
            return Ok(());
        }

        // Only the arena representation can reach this branch. Its clone is a
        // shallow atomic-owner bump, so copying the tuple slots is O(arity)
        // rather than a traversal of every nested term.
        let crate::repr_view::ReprView::Tuple(elems) = self.0.view() else {
            unreachable!("tuple validation and shared projection disagree");
        };
        let mut copied: crate::tagged::TupleElems = elems.iter().cloned().collect();
        copied[index] = replacement;
        let _off_heap = OffHeapScope::enter();
        self.0 = crate::tagged::tuple_from_elems(copied);
        Ok(())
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

// `Ord` follows exact BEAM term order, including the integer-before-float
// tie-break for numerically equal values. `cmp_arith` is the separate coercing
// comparison used by BEAM's arithmetic operators.

impl PartialOrd for OffHeapTerm {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OffHeapTerm {
    /// Exact BEAM total term order (`=:=` semantics).
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl OffHeapTerm {
    /// Coercing arithmetic comparison (`==` and ordering operators), where a
    /// numerically equal integer and float compare equal (`1 == 1.0`). This is
    /// named separately because Rust's `Ord` requires an exact total order.
    ///
    /// Delegates to [`Term::cmp_arith`] (OTP's `erl_lt`/`erl_ge`, `exact == 0`).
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

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn cloned_detached_list_releases_its_nested_resource_after_last_drop() {
        use crate::{ErasedResource, ResourceRef};
        use std::any::Any;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        impl ErasedResource for DropProbe {
            fn is_closed(&self) -> bool {
                false
            }

            fn force_close(&self) {}

            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let detached = {
            let resource: Arc<dyn ErasedResource> = Arc::new(DropProbe(Arc::clone(&drops)));
            let source = Term::cons(
                Term::resource(ResourceRef::from_erased(resource, "test::DropProbe")),
                Term::nil(),
            );
            let detached = OffHeapTerm::detach(&source);
            drop(source);
            detached
        };
        let sibling = detached.clone();

        drop(detached);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert!(matches!(sibling.view(), crate::ReprView::Cons(_, _)));

        drop(sibling);
        assert_eq!(
            drops.load(Ordering::Relaxed),
            1,
            "the last detached cons owner must release nested terms"
        );
    }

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

        updated
            .set_tuple_element(2, &Term::int(99))
            .expect("position is in bounds");

        assert_eq!(original, Term::tuple2(Term::int(1), Term::int(2)));
        assert_eq!(updated, Term::tuple2(Term::int(1), Term::int(99)));
    }

    #[test]
    fn tuple_update_rejects_invalid_positions_without_mutating() {
        let original = Term::tuple2(Term::int(1), Term::int(2));
        let mut stored = OffHeapTerm::detach(&original);

        assert_eq!(
            stored.set_tuple_element(0, &Term::int(99)),
            Err(TupleElementError::OutOfBounds {
                position: 0,
                arity: 2
            })
        );
        assert_eq!(
            stored.set_tuple_element(3, &Term::int(99)),
            Err(TupleElementError::OutOfBounds {
                position: 3,
                arity: 2
            })
        );
        assert_eq!(stored, original);
    }

    #[test]
    fn tuple_update_rejects_non_tuple_without_mutating() {
        let original = Term::int(1);
        let mut stored = OffHeapTerm::detach(&original);

        assert_eq!(
            stored.set_tuple_element(1, &Term::int(99)),
            Err(TupleElementError::NotTuple)
        );
        assert_eq!(stored, original);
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
