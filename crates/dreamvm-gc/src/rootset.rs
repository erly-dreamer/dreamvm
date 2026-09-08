//! The GC rootset: the complete set of in-place-rewritable term slots a
//! collection traces from.
//!
//! # What a root is
//!
//! A root is a *mutable location holding a `Term` word* -- not a copy of the
//! term. This mirrors OTP's `setup_rootset`: a root is a pointer into the live
//! register / stack array (`Roots{ v: Eterm*, sz }`), so the collector can
//! rewrite the slot in place after it relocates a cell (the forwarding step).
//! DREAM's [`Rootset`] holds `&mut Term` slot references for exactly that
//! reason.
//!
//! # Why `&mut` slots, not value clones
//!
//! The snapshot collector reads roots for structural liveness. The arena
//! collector evacuates cons cells and rewrites each root with its relocated
//! pointer. One mutable-slot shape supports both implementations without
//! cloning a live term graph merely to describe the roots.
//!
//! # Completeness is a correctness invariant
//!
//! Under a tracing collector an omitted root can become a use-after-free after
//! from-space is reclaimed. The scheduler must include every process-resident
//! heap-bearing term. The common roots include:
//!
//! - the X registers and Y stack,
//! - the process dictionary (key and value slots),
//! - the on-heap message queue (mailbox),
//! - caught stacktrace and exception terms,
//! - parked continuations and pending runtime terms.
//!
//! OTP's `setup_rootset` additionally lists `seq_trace_token`,
//! `group_leader`, and `parent`. DREAM's group leader and parent are identity
//! values (`Option<ErlPid>`), so they are deliberately not term roots. A
//! sequence-trace token can retain a heap-bearing label, however. Its label is
//! therefore a collectable root while the token is active or owned by an inbox
//! entry.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::ExecutionWord as RootWord;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term as RootWord;

/// The complete set of in-place-rewritable term-slot roots for one collection.
///
/// Holds `&mut Term` slot references borrowed from the process's register
/// file, stack, dictionary, mailbox, and exception state. The lifetime `'a`
/// ties the rootset to those borrows: a `Rootset` is built at a GC point,
/// consumed by the collection, and dropped before the borrows are needed
/// elsewhere.
///
/// The snapshot collector reads these slots; the arena collector rewrites each
/// tagged pointer in place after relocating its cell.
pub struct Rootset<'a> {
    // `Option<&mut RootWord>` has the same pointer-sized representation as
    // `&mut RootWord`. The complete-slot constructor lets the scheduler's typed
    // category seal place one mutable enumeration directly into its final
    // allocation before handing the view to the selected collector.
    slots: Vec<Option<&'a mut RootWord>>,
}

impl<'a> Rootset<'a> {
    /// Create an empty rootset, pre-sized for `capacity` slots.
    pub fn with_capacity(capacity: usize) -> Self {
        Rootset {
            slots: Vec::with_capacity(capacity),
        }
    }

    /// Consume one already complete exact-slot allocation.
    ///
    /// This is a workspace-internal migration seam for the scheduler's typed
    /// root-category seal. It returns `None` if any reserved position was not
    /// filled, so a count mismatch cannot reach the collector as a shortened
    /// root set. The allocation is retained without copying the slot list.
    #[doc(hidden)]
    pub fn from_complete_slots(slots: Vec<Option<&'a mut RootWord>>) -> Option<Self> {
        slots.iter().all(Option::is_some).then_some(Self { slots })
    }

    /// Append a single root slot.
    pub fn push(&mut self, slot: &'a mut RootWord) {
        self.slots.push(Some(slot));
    }

    /// Append every slot yielded by an iterator of `&mut Term`.
    pub fn extend<I>(&mut self, slots: I)
    where
        I: IntoIterator<Item = &'a mut RootWord>,
    {
        self.slots.extend(slots.into_iter().map(Some));
    }

    /// Append every heap-bearing slot from an examined iterator.
    ///
    /// Small integers, atoms, nil, and the internal non-value sentinel are
    /// immediate words. A moving collection cannot trace or rewrite them, so
    /// an owner that has already examined its complete storage may omit those
    /// slots without weakening root completeness. Boxed terms remain roots
    /// because their stable outer allocation can contain process-heap terms.
    /// Returns the number of slots appended.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn extend_heap_bearing<I>(&mut self, slots: I) -> usize
    where
        I: IntoIterator<Item = &'a mut RootWord>,
    {
        slots
            .into_iter()
            .filter(|slot| !slot.is_immediate())
            .map(|slot| {
                self.slots.push(Some(slot));
            })
            .count()
    }

    /// Number of root slots.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the rootset is empty.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Iterate the roots as shared `&Term` references.
    ///
    /// The snapshot collector reads roots through this and matches each root
    /// occurrence to at most one `=:=` candidate; it never needs to mutate the
    /// slots. The copying collector uses [`slots_mut`][Rootset::slots_mut]
    /// instead.
    ///
    /// # Panics
    ///
    /// Panics if the rootset's internal complete-slot invariant is violated.
    /// Public constructors either append a present slot or reject an incomplete
    /// sealed allocation.
    pub fn iter(&self) -> impl Iterator<Item = &RootWord> {
        self.slots.iter().map(|slot| {
            &**slot
                .as_ref()
                .expect("a collector rootset contains only complete slots")
        })
    }

    /// Copy one selected execution word by its verified global ordinal.
    ///
    /// This purpose-private indexed projection keeps repeated stopped
    /// descendant fulfillment O(1). The returned inert word grants no owner
    /// or root authority and is requalified by the term operation before use.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn copied_word(&self, ordinal: usize) -> Option<RootWord> {
        self.slots
            .get(ordinal)
            .and_then(Option::as_ref)
            .map(|slot| **slot)
    }

    /// Lend one selected mutable slot by its verified global ordinal.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn slot_mut(&mut self, ordinal: usize) -> Option<&mut RootWord> {
        self.slots
            .get_mut(ordinal)
            .and_then(Option::as_mut)
            .map(|slot| &mut **slot)
    }

    /// Iterate the roots as the `&mut Term` slots they are.
    ///
    /// This is the in-place-rewrite interface the arena collector uses: after
    /// evacuating a slot's cell to to-space, the collector overwrites the slot
    /// with the re-tagged to-space pointer through this `&mut`. The snapshot
    /// collector only reads roots through [`iter`](Self::iter).
    ///
    /// # Panics
    ///
    /// Panics if the rootset's internal complete-slot invariant is violated.
    /// Public constructors either append a present slot or reject an incomplete
    /// sealed allocation.
    pub fn slots_mut(&mut self) -> impl Iterator<Item = &mut &'a mut RootWord> {
        self.slots.iter_mut().map(|slot| {
            slot.as_mut()
                .expect("a collector rootset contains only complete slots")
        })
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::{ReprView, Term};

    #[test]
    fn heap_bearing_extension_omits_only_immediate_words() {
        let mut small = Term::int(42);
        let mut atom = Term::atom("ok".parse().expect("valid atom"));
        let mut nil = Term::nil();
        let mut non_value = Term::NON_VALUE;
        let mut float = Term::float(1.5);
        let mut list = Term::cons(Term::int(1), Term::nil());

        let mut roots = Rootset::with_capacity(2);
        let appended = roots.extend_heap_bearing([
            &mut small,
            &mut atom,
            &mut nil,
            &mut non_value,
            &mut float,
            &mut list,
        ]);

        assert_eq!(appended, 2);
        assert_eq!(roots.len(), 2);
        assert!(matches!(
            roots.iter().next().map(Term::view),
            Some(ReprView::Float(1.5))
        ));
        assert!(matches!(
            roots.iter().nth(1).map(Term::view),
            Some(ReprView::Cons(_, _))
        ));
    }

    #[test]
    fn complete_slot_constructor_reuses_the_sealed_allocation() {
        assert_eq!(
            std::mem::size_of::<Option<&mut Term>>(),
            std::mem::size_of::<&mut Term>(),
            "the completeness marker must not widen each root slot"
        );
        let mut left = Term::int(1);
        let mut right = Term::int(2);
        let slots = vec![Some(&mut left), Some(&mut right)];
        let allocation = slots.as_ptr();

        let mut roots = Rootset::from_complete_slots(slots).expect("complete slots");

        assert_eq!(roots.slots.as_ptr(), allocation);
        **roots.slots_mut().next().expect("first slot") = Term::int(3);
        drop(roots);
        assert_eq!(left.as_int(), Some(3));
    }

    #[test]
    fn incomplete_slot_constructor_fails_closed() {
        let mut value = Term::int(1);
        assert!(
            Rootset::from_complete_slots(vec![Some(&mut value), None]).is_none(),
            "a reserved hole cannot become a collector rootset"
        );
    }
}
