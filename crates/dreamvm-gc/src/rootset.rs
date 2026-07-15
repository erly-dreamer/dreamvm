//! The GC rootset: the complete set of in-place-rewritable term slots a
//! collection traces from.
//!
//! # What a root is
//!
//! A root is a *mutable location holding a `Term` word* -- not a copy of the
//! term. This mirrors OTP's `Roots{ v: Eterm*, sz }` (`erl_gc.c:2585`,
//! `setup_rootset`): a root is a pointer into the live register / stack array,
//! so the collector can rewrite the slot in place after it relocates a cell
//! (the forwarding step). DREAM's [`Rootset`] holds `&mut Term` slot
//! references for exactly that reason.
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
//! `group_leader`, and `parent`. In DREAM these are *identity* values
//! (`SeqTraceToken`, `Option<ErlPid>`), not heap-bearing `Term`s -- they
//! carry no collectable cons spine -- so they are deliberately not term roots.
//! See the `dreamvm-sched` root-gathering site, which is the layer that owns
//! the field borrows and documents this mapping in full.

use dreamvm_term::Term;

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
    slots: Vec<&'a mut Term>,
}

impl<'a> Rootset<'a> {
    /// Create an empty rootset, pre-sized for `capacity` slots.
    pub fn with_capacity(capacity: usize) -> Self {
        Rootset {
            slots: Vec::with_capacity(capacity),
        }
    }

    /// Append a single root slot.
    pub fn push(&mut self, slot: &'a mut Term) {
        self.slots.push(slot);
    }

    /// Append every slot yielded by an iterator of `&mut Term`.
    pub fn extend<I>(&mut self, slots: I)
    where
        I: IntoIterator<Item = &'a mut Term>,
    {
        self.slots.extend(slots);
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
    pub fn iter(&self) -> impl Iterator<Item = &Term> {
        self.slots.iter().map(|slot| &**slot)
    }

    /// Iterate the roots as the `&mut Term` slots they are.
    ///
    /// This is the in-place-rewrite seam the arena collector uses: after
    /// evacuating a slot's cell to to-space, the collector overwrites the slot
    /// with the re-tagged to-space pointer through this `&mut`. The snapshot
    /// collector only reads roots through [`iter`](Self::iter).
    pub fn slots_mut(&mut self) -> impl Iterator<Item = &mut &'a mut Term> {
        self.slots.iter_mut()
    }
}
