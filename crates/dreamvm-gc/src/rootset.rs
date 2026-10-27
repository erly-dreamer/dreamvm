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

// These forms retain the supplied control allocation, not separate root authorities.
enum RootSlotStorage<'a> {
    Imported(Vec<Option<&'a mut RootWord>>),
    Allocated(AllocatorVec<Option<&'a mut RootWord>, OriginAllocator>),
}

impl<'a> std::ops::Deref for RootSlotStorage<'a> {
    type Target = [Option<&'a mut RootWord>];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Imported(slots) => slots,
            Self::Allocated(slots) => slots,
        }
    }
}

impl std::ops::DerefMut for RootSlotStorage<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Imported(slots) => slots,
            Self::Allocated(slots) => slots,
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
    // allocation before handing the view to the selected collector.
    slots: RootSlotStorage<'a>,
    post_rewrite: Option<crate::heap::ProcessRegionPostCollection<'a>>,
}

impl<'a> Rootset<'a> {
    /// Create an empty rootset, pre-sized for `capacity` slots.
    pub fn with_capacity(capacity: usize) -> Self {
        Rootset {
            slots: RootSlotStorage::Imported(Vec::with_capacity(capacity)),
            post_rewrite: None,
        }
    }

    /// Consume one already complete exact-slot allocation.
    ///
    /// This is a scheduler boundary for the typed
    /// root-category seal. It returns `None` if any reserved position was not
    /// filled, so a count mismatch cannot reach the collector as a shortened
    /// root set. The allocation is retained without copying the slot list.
    #[doc(hidden)]
    pub fn from_complete_slots(slots: Vec<Option<&'a mut RootWord>>) -> Option<Self> {
        slots.iter().all(Option::is_some).then_some(Self {
            slots: RootSlotStorage::Imported(slots),
            post_rewrite: None,
        })
    }

    /// Consume a complete slot allocation while retaining its original allocator.
    ///
    /// Returns `None` if any reserved slot is unfilled. The borrowed roots and
    /// their ordering are unchanged; no slot storage is copied.
    #[doc(hidden)]
    pub fn from_complete_allocator_slots(
        slots: AllocatorVec<Option<&'a mut RootWord>, OriginAllocator>,
    ) -> Option<Self> {
        slots.iter().all(Option::is_some).then_some(Self {
            slots: RootSlotStorage::Allocated(slots),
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
        match &mut self.slots {
            RootSlotStorage::Imported(slots) => slots.push(Some(slot)),
            RootSlotStorage::Allocated(slots) => slots.push(Some(slot)),
        }
    }

    /// Append every slot yielded by an iterator of mutable execution words.
    pub fn extend<I>(&mut self, slots: I)
    where
        I: IntoIterator<Item = &'a mut RootWord>,
    {
        let incoming = slots.into_iter().map(Some);
        match &mut self.slots {
            RootSlotStorage::Imported(slots) => slots.extend(incoming),
            RootSlotStorage::Allocated(slots) => slots.extend(incoming),
        }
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
