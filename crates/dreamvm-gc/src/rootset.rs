//! The GC rootset: the complete set of in-place-rewritable term slots a
//! collection traces from.
//!
//! # What a root is
//!
//! A root is a mutable location holding an `ExecutionWord`, not a copy of its
//! value. This mirrors OTP's `setup_rootset`: collection rewrites the live
//! register and stack slots after relocating a cell.
//!
//! # Why mutable slots
//!
//! The RegionSet collector rewrites each root after relocation.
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

use allocator_api2::vec::Vec as AllocatorVec;
use dreamvm_alloc::OriginAllocator;
use dreamvm_term::ExecutionWord as RootWord;

// Heap forms retain their original allocation route and allocator. Inline storage
// carries the same borrowed slots only until the current rootset is dropped.
enum RootSlotBackend<'a, Word> {
    Inline(usize),
    Global(Vec<Option<&'a mut Word>>),
    Allocated(AllocatorVec<Option<&'a mut Word>, OriginAllocator>),
}

/// Borrowed slot backing shared by the scheduler seal and collector rootset.
///
/// Small inventories use inline seats without capturing an allocator. Wider
/// inventories keep their admitting allocator. Only the active backing holds
/// references; the inline seats are empty when a heap backing is active.
/// Slots never survive their original mutable borrow or enter worker scratch.
#[doc(hidden)]
pub struct RootSlotBuffer<'a, Word> {
    inline: [Option<&'a mut Word>; 64],
    backend: RootSlotBackend<'a, Word>,
}

impl<'a, Word> RootSlotBuffer<'a, Word> {
    /// Reserve exactly `len` empty seats for one complete mutable inventory.
    /// Returns `None` on a heap allocation refusal. Filling and verifying the
    /// seats remain the caller's responsibility.
    #[must_use]
    pub fn try_with_len(len: usize) -> Option<Self> {
        let backend = if len <= 64 {
            RootSlotBackend::Inline(len)
        } else {
            let mut slots = AllocatorVec::new_in(dreamvm_alloc::capture_allocator());
            slots.try_reserve_exact(len).ok()?;
            slots.resize_with(len, || None);
            RootSlotBackend::Allocated(slots)
        };
        Some(Self {
            inline: std::array::from_fn(|_| None),
            backend,
        })
    }

    fn push(&mut self, slot: &'a mut Word) {
        match &mut self.backend {
            RootSlotBackend::Inline(len) if *len < self.inline.len() => {
                self.inline[*len] = Some(slot);
                *len += 1;
            }
            RootSlotBackend::Inline(len) => {
                let mut slots = AllocatorVec::with_capacity_in(
                    self.inline.len() * 2,
                    dreamvm_alloc::capture_allocator(),
                );
                slots.extend(self.inline[..*len].iter_mut().map(Option::take));
                slots.push(Some(slot));
                self.backend = RootSlotBackend::Allocated(slots);
            }
            RootSlotBackend::Global(slots) => slots.push(Some(slot)),
            RootSlotBackend::Allocated(slots) => slots.push(Some(slot)),
        }
    }

    fn extend(&mut self, incoming: impl Iterator<Item = &'a mut Word>) {
        match &mut self.backend {
            RootSlotBackend::Global(slots) => slots.extend(incoming.map(Some)),
            RootSlotBackend::Allocated(slots) => slots.extend(incoming.map(Some)),
            RootSlotBackend::Inline(_) => {
                for slot in incoming {
                    self.push(slot);
                }
            }
        }
    }
}

impl<'a, Word> std::ops::Deref for RootSlotBuffer<'a, Word> {
    type Target = [Option<&'a mut Word>];
    fn deref(&self) -> &Self::Target {
        match &self.backend {
            RootSlotBackend::Inline(len) => &self.inline[..*len],
            RootSlotBackend::Global(slots) => slots,
            RootSlotBackend::Allocated(slots) => slots,
        }
    }
}

impl<Word> std::ops::DerefMut for RootSlotBuffer<'_, Word> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match &mut self.backend {
            RootSlotBackend::Inline(len) => &mut self.inline[..*len],
            RootSlotBackend::Global(slots) => slots,
            RootSlotBackend::Allocated(slots) => slots,
        }
    }
}

/// The complete set of in-place-rewritable term-slot roots for one collection.
///
/// Holds mutable word slots borrowed from the process's register file, stack,
/// dictionary, mailbox, and exception state. The lifetime `'a`
/// ties the rootset to those borrows: a `Rootset` is built at a GC point,
/// consumed by the collection, and dropped before the borrows are needed
/// elsewhere.
///
/// The selected collector rewrites these slots after relocating reachable
/// cells.
pub struct Rootset<'a> {
    // `Option<&mut RootWord>` has the same pointer-sized representation as
    // `&mut RootWord`. The complete-slot constructor lets the scheduler's typed
    // category seal place one mutable enumeration directly into its final
    // backing before handing the view to the selected collector.
    slots: RootSlotBuffer<'a, RootWord>,
    post_rewrite: Option<crate::heap::ProcessRegionPostCollection<'a>>,
}

impl<'a> Rootset<'a> {
    /// Create an empty rootset, pre-sized for `capacity` slots.
    pub fn with_capacity(capacity: usize) -> Self {
        Rootset {
            slots: RootSlotBuffer {
                inline: std::array::from_fn(|_| None),
                backend: if capacity <= 64 {
                    RootSlotBackend::Inline(0)
                } else {
                    RootSlotBackend::Global(Vec::with_capacity(capacity))
                },
            },
            post_rewrite: None,
        }
    }

    /// Consume the scheduler's complete slot backing without copying its seats.
    /// Returns `None` if any declared seat is unfilled.
    #[doc(hidden)]
    pub fn from_complete_slot_buffer(slots: RootSlotBuffer<'a, RootWord>) -> Option<Self> {
        slots.iter().all(Option::is_some).then_some(Self {
            slots,
            post_rewrite: None,
        })
    }

    /// Retain the semantic refresh derived from this exact complete inventory.
    #[doc(hidden)]
    pub fn retain_post_rewrite(&mut self, refresh: crate::heap::ProcessRegionPostCollection<'a>) {
        assert!(self.post_rewrite.is_none());
        self.post_rewrite = Some(refresh);
    }

    pub(crate) fn take_flat_merge_refresh(
        &mut self,
    ) -> Option<dreamvm_term::RegionSetFlatMergeCollectionRefresh<'a>> {
        self.post_rewrite.as_mut()?.take_flat_merge_refresh()
    }

    pub(crate) fn publish_rewritten(
        &mut self,
        owner: &dreamvm_term::RegionSetOwner,
        lease: &dreamvm_term::SchedulerTermLease,
        rewritten: &[RootWord],
    ) {
        assert!(rewritten.len() >= self.len());
        for (slot, word) in self.slots_mut().zip(rewritten.iter().copied()) {
            **slot = word;
        }
        if let Some(refresh) = self.post_rewrite.take() {
            refresh.run(owner, lease, None, &rewritten[..self.len()]);
        }
    }

    /// Append a single root slot.
    pub fn push(&mut self, slot: &'a mut RootWord) {
        self.slots.push(slot);
    }

    /// Append every slot yielded by an iterator of mutable execution words.
    pub fn extend<I>(&mut self, slots: I)
    where
        I: IntoIterator<Item = &'a mut RootWord>,
    {
        self.slots.extend(slots.into_iter());
    }

    /// Number of root slots.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the rootset is empty.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Iterate the roots as shared words.
    ///
    /// Collection uses [`slots_mut`][Rootset::slots_mut] to rewrite slots.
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
    #[doc(hidden)]
    pub fn copied_word(&self, ordinal: usize) -> Option<RootWord> {
        self.slots
            .get(ordinal)
            .and_then(Option::as_ref)
            .map(|slot| **slot)
    }

    /// Lend one selected mutable slot by its verified global ordinal.
    #[doc(hidden)]
    pub fn slot_mut(&mut self, ordinal: usize) -> Option<&mut RootWord> {
        self.slots
            .get_mut(ordinal)
            .and_then(Option::as_mut)
            .map(|slot| &mut **slot)
    }

    /// Iterate the roots as mutable words.
    ///
    /// Collection rewrites admitted slots after replacing the RegionSet owner.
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

#[cfg(test)]
mod inline_slot_tests {
    use super::*;

    #[test]
    fn inline_and_heap_seats_preserve_the_original_mutable_locations() {
        for len in [0, 1, 64, 65] {
            let mut words = vec![3_u64; len];
            let mut slots = RootSlotBuffer::try_with_len(len).unwrap();
            assert_eq!(
                matches!(slots.backend, RootSlotBackend::Inline(_)),
                len <= 64
            );
            for (seat, word) in slots.iter_mut().zip(&mut words) {
                *seat = Some(word);
            }
            for seat in slots.iter_mut() {
                **seat.as_mut().unwrap() += 7;
            }
            drop(slots);
            assert_eq!(words, vec![10; len]);
        }
    }

    #[test]
    fn incomplete_inline_and_heap_seats_cannot_form_a_rootset() {
        for len in [1, 64, 65] {
            let slots = RootSlotBuffer::<RootWord>::try_with_len(len).unwrap();
            assert!(Rootset::from_complete_slot_buffer(slots).is_none());
        }
    }

    #[test]
    fn extending_a_full_inline_buffer_moves_each_original_slot_once() {
        let mut words = vec![1_u64; 65];
        let mut slots = RootSlotBuffer::try_with_len(0).unwrap();
        slots.extend(words.iter_mut());
        assert!(matches!(slots.backend, RootSlotBackend::Allocated(_)));
        assert!(slots.inline.iter().all(Option::is_none));
        for seat in slots.iter_mut() {
            **seat.as_mut().unwrap() += 1;
        }
        drop(slots);
        assert_eq!(words, vec![2; 65]);
    }

    #[test]
    fn standalone_rootset_keeps_small_slots_inline_and_spills_without_losing_roots() {
        let proof = dreamvm_term::execution_word_proof();
        let mut words = [proof.nil(); 65];
        let mut roots = Rootset::with_capacity(64);
        assert!(roots.is_empty());
        let (prefix, tail) = words.split_at_mut(64);
        roots.extend(prefix.iter_mut());
        assert!(matches!(roots.slots.backend, RootSlotBackend::Inline(64)));
        roots.extend(tail.iter_mut());
        assert_eq!(roots.len(), 65);
        assert!(matches!(roots.slots.backend, RootSlotBackend::Allocated(_)));
        for slot in roots.slots_mut() {
            **slot = proof.small(55).unwrap();
        }
        drop(roots);
        assert_eq!(words, [proof.small(55).unwrap(); 65]);
    }
}
