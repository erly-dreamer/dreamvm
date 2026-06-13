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
//! The current structural-`=:=` collector only *reads* roots (it tests young
//! terms for `=:=` against the root set). It could take values. But the
//! copying collector (C4 S2/S3) must **rewrite** each root slot with the
//! relocated to-space pointer after evacuating its cell. Structuring the
//! rootset as `&mut Term` slots now -- ahead of the Cheney scan -- means the
//! later flip rewrites roots through these same slots with no further
//! plumbing change. It also eliminates the deep-spine value snapshot the old
//! root-gathering built on every collection (a fresh `Vec<Term>` cloning every
//! live list spine), which is the immediate, measurable S0 win.
//!
//! # Completeness is a correctness invariant
//!
//! Under the structural-`=:=` model an incomplete rootset was masked: a term
//! reachable only from (say) the mailbox happened to compare `=:=`-equal to a
//! register root often enough that the omission did not surface. Under a
//! tracing collector an omitted root is a use-after-free, so the rootset MUST
//! be complete. [`Rootset`] is built from the full OTP root set:
//!
//! - the X registers (live extent),
//! - the Y stack / call-stack frames (live extent),
//! - the process dictionary (key and value slots),
//! - the on-heap message queue (mailbox),
//! - the caught-stacktrace term (OTP `c_p->ftrace`).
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
/// The slots are `&mut` so the copying collector (C4 S2/S3) can rewrite each
/// root's tagged pointer in place after relocating its cell. The current
/// structural-`=:=` collector only reads them; the mutability is the seam the
/// later Cheney scan needs, structured now so the flip is local.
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
    /// The structural-`=:=` liveness pass reads roots through this; it never
    /// needs to mutate, so it borrows the slots immutably. The copying
    /// collector uses [`slots_mut`][Rootset::slots_mut] instead.
    pub fn iter(&self) -> impl Iterator<Item = &Term> {
        self.slots.iter().map(|slot| &**slot)
    }

    /// Iterate the roots as the `&mut Term` slots they are.
    ///
    /// This is the in-place-rewrite seam the copying collector needs: after
    /// evacuating a slot's cell to to-space, the collector overwrites the slot
    /// with the re-tagged to-space pointer through this `&mut`. Unused by the
    /// current structural collector (which only reads); present so S2/S3 wire
    /// through it with no signature change.
    pub fn slots_mut(&mut self) -> impl Iterator<Item = &mut &'a mut Term> {
        self.slots.iter_mut()
    }
}
