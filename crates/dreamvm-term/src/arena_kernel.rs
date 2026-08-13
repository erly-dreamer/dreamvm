//! Raw cons-cell primitives for DREAM's copying collector.
//!
//! This module is available with the `unsafe-arena` feature.
//! [`ConsWord`](crate::arena_kernel::ConsWord) classifies a raw term word,
//! [`ConsPtr`](crate::arena_kernel::ConsPtr) provides contracted access to a
//! cons cell, and [`Slab`](crate::arena_kernel::Slab) and
//! [`Region`](crate::arena_kernel::Region) own bump-allocated cells. The
//! collector uses [`TAG_MOVED`](crate::arena_kernel::TAG_MOVED) to mark a
//! from-space cell after relocation.
//!
//! # Pointer provenance
//!
//! A tagged cons word must not be copied unchanged across relocation because
//! its pointer provenance belongs to from-space.
//! [`Slab::bump`](crate::arena_kernel::Slab::bump) exposes the fresh cell's
//! provenance, and
//! [`ConsPtr::retag_word`](crate::arena_kernel::ConsPtr::retag_word) creates the
//! new tagged word from that pointer. The unsafe methods on
//! [`ConsPtr`](crate::arena_kernel::ConsPtr) state the lifetime and exclusivity
//! requirements for each dereference.

use crate::tagged::{
    Boxed, CONS_SHARED_FLAG, ConsCell, TAG_BOXED, TAG_CONS, TAG_MASK, boxed_is_atomic,
};
use crate::term::Term;
use std::collections::HashSet;
use std::hash::BuildHasher;

/// `0b111` -- the GC's internal "this cell has been moved" forwarding mark, one
/// of the reserved primary tags (`tagged.rs` reserves `0b011`/`0b100`/`0b101`/
/// `0b111`). Written into a from-space cell's `head` word after evacuation; the
/// forwarding pointer rides in the `tail` word. Never observable outside a GC
/// pass -- `tagged::classify` panics on it (resilience.md: a corrupted
/// discriminant is a DREAM bug, panic-worthy).
pub const TAG_MOVED: u64 = 0b111;

/// A classified view of a `Term`'s raw word, for the collector's evacuate-and-
/// rewrite step. Only the cons case carries a relocatable pointer. A boxed word
/// is not relocated, but its interior `Term` slots are
/// recursed into for its interior cons cells via
/// [`visit_boxed_interior_slots`]; the collector dispatches on this so it never
/// re-derives a raw primary tag (the tag constants live here, in the crate that
/// owns the cons representation). Immediates are left untouched.
#[derive(Debug, Clone, Copy)]
pub enum ConsWord {
    /// A `0b001` cons pointer into some heap -- the only relocatable shape.
    Cons(ConsPtr),
    /// An immutable, atomically reference-counted off-heap cons cell. Its
    /// complete closure was detached before crossing the process boundary, so
    /// the collector must neither relocate it nor mutate its interior slots.
    Shared,
    /// An immutable, atomically reference-counted off-heap boxed payload. As
    /// with [`ConsWord::Shared`], the collector must not obtain a mutable
    /// reference to it or scan its detached interior in place.
    SharedBoxed,
    /// A `0b000` boxed payload pointer. The box is not moved, but its interior
    /// `Term` slots (tuple elements, map keys/values, fun env) are scanned for
    /// arena-resident cons via [`visit_boxed_interior_slots`]. The word carries
    /// through so the caller can pass it to the interior walk.
    Boxed(u64),
    /// An immediate (small int, nil, non_value). Inert to the trace.
    Other,
}

/// Classify a raw `Term` word for the cons trace. SAFE: pure bit inspection; the
/// returned [`ConsPtr`] is a thin pointer wrapper whose *deref* is the unsafe
/// operation, contracted on each method. The collector passes words it reads
/// from cells / slots; the word<->Term boundary stays inside this crate.
#[inline]
pub fn classify_word(w: u64) -> ConsWord {
    match w & TAG_MASK {
        TAG_CONS if w & CONS_SHARED_FLAG != 0 => ConsWord::Shared,
        // SAFETY: the word is `0b001`-tagged, so masking off the tag and
        // recovering via exposed provenance yields the live cons pointer
        // (identical to `tagged::cons_ptr`). The pointer's *use* is contracted
        // on `ConsPtr`'s methods, not here.
        TAG_CONS => ConsWord::Cons(ConsPtr::from_cons_word(w)),
        TAG_BOXED if boxed_is_atomic(w) => ConsWord::SharedBoxed,
        // A `0b000` boxed pointer: not relocated, but recursed into for interior
        // cons. (`TAG_BOXED` is `0b000`; nil / non_value are `0b110`, ints
        // `0b010`, so the only `0b000`-tagged words are live boxed pointers.)
        TAG_BOXED => ConsWord::Boxed(w),
        _ => ConsWord::Other,
    }
}

/// Read a root slot's raw word (the collector classifies it, then rewrites the
/// slot via [`rewrite_slot`]). SAFE: a `Term` is a single word; this copies it
/// without transferring ownership.
#[inline]
pub fn slot_word(slot: &Term) -> u64 {
    slot.raw_word()
}

/// Consume a `Term`, yielding its raw word and forgetting the `Term` so its
/// `Drop` does not free the payload -- ownership transfers to whoever places the
/// word into a cell / slot. The collector's seam for moving an owned term into
/// arena-resident storage.
#[inline]
pub fn into_word(t: Term) -> u64 {
    t.into_raw_forget()
}

/// Wrap a raw word as a `Term`, taking ownership of whatever it addresses. The
/// inverse of [`into_word`]; the caller becomes responsible for the word's
/// payload (must `forget` it if the real owner is an arena cell). The collector
/// uses this to project a relocated word as a `Term` for public inspection.
///
/// # Safety
/// `w` MUST be a valid `Term` encoding (a `tagged::*_alloc` output, an
/// immediate, or a re-tagged arena pointer from [`ConsPtr::retag_word`]). The
/// resulting `Term` is treated as owning the payload, so the caller must ensure
/// exactly one owner (typically by `forget`ting this `Term` when an arena cell
/// is the real owner).
#[inline]
pub unsafe fn from_word(w: u64) -> Term {
    Term::from_raw_word(w)
}

/// Overwrite a root `&mut Term` slot with a relocated word WITHOUT running the
/// old `Term`'s Drop. The old word addresses a from-space cell the collector has
/// already relocated (or an unchanged immediate / boxed word); dropping it would
/// double-free the just-copied cell. The slot's new owner is to-space.
///
/// `ptr::write`, not assignment: an assignment would Drop the old value. This is the in-place root-rewrite the Cheney scan performs after
/// evacuating a slot's cell.
#[inline]
pub fn rewrite_slot(slot: &mut Term, new_word: u64) {
    let dst: *mut Term = slot;
    // SAFETY: `dst` is a valid, aligned, unique `&mut Term`; `ptr::write` stores
    // a fresh `Term` over it without reading/dropping the old value.
    unsafe {
        dst.write(Term::from_raw_word(new_word));
    }
}

/// Visit every interior `Term` slot of the boxed payload that the `0b000` word
/// `w` addresses, calling `visit` on each as a `&mut Term`. The collector's
/// `visit` reads the slot's word, evacuates any cons into to-space, and rewrites
/// the slot -- exactly the root/scan-slot contract `cheney_collect` runs via
/// [`slot_word`] / [`rewrite_slot`]. The BOX itself is never moved (it stays
/// heap-owned); only its interior cons cells relocate, and
/// their slots are rewritten in place inside the still-owned box.
///
/// The Term-bearing `Boxed` variants are exactly `Tuple` (elements), `Map`
/// (a [`crate::SortedMap`]'s keys + values), and `Fun` (the captured `env`
/// vector). `HamtMap` is not visited because its keys and values are copied to
/// heap-independent storage before insertion; a debug assertion guards against
/// an arena cons leaking into a structurally shared map. The
/// other ten variants (`BigInt`/`Float`/`Atom`/`Ref`/`Port`/`Resource`/`Pid`/
/// `Binary`/`BitBinary`/`MatchContext`) carry no interior `Term` and are inert.
///
/// # Safety
///
/// `w` MUST be a live `0b000` boxed word UNIQUELY owned by the collector during
/// the stop-the-world scan: no other `&mut`/`&` to the same `Boxed` may exist.
/// The `&mut Boxed` recovered here via the private boxed-word helper does not
/// alias because the GC holds the only handle to this process's heap this slot
/// (`ProcessHeap` is `Send + !Sync`). The `visit` callback may itself recurse
/// into nested boxed words through `evacuate_word`; termination is inherited
/// from the cons forwarding mark (a cons cell is forwarded-once, so a cycle
/// through a box copies each cell exactly once).
#[inline]
pub unsafe fn visit_boxed_interior_slots(w: u64, visit: &mut dyn FnMut(&mut Term)) {
    debug_assert_eq!(
        w & TAG_MASK,
        TAG_BOXED,
        "visit_boxed_interior_slots on a non-boxed word"
    );
    // SAFETY: by the contract `w` is a live boxed word uniquely owned by the
    // collector this scan, so `boxed_mut` yields a valid, unique `&mut Boxed`.
    let boxed: &mut Boxed = unsafe { crate::tagged::boxed_mut(w) };
    match boxed {
        // A tuple's elements are interior `Term` slots; each may hold an arena
        // cons whose cell the collector evacuates + whose slot it rewrites.
        Boxed::Tuple(elems) => {
            for e in elems.iter_mut() {
                visit(e);
            }
        }
        // A small (sorted-Vec) map's keys AND values are interior slots. The
        // rewrite is value-preserving (design section 9.9.0: `Term: Ord` is
        // value-based and never reads a cell address), so the strictly-ascending
        // key invariant is PRESERVED -- no re-sort needed. `entries_mut` is the
        // `pub(crate)` accessor scoped to exactly this caller (section 9.9.6).
        Boxed::Map(sm) => {
            for (k, v) in sm.entries_mut() {
                visit(k);
                visit(v);
            }
        }
        // A closure's captured free-variable vector holds interior slots.
        Boxed::Fun(c) => {
            for e in c.env.iter_mut() {
                visit(e);
            }
        }
        // A native record's field VALUES are interior `Term` slots (like a
        // tuple's elements); the field-name atoms are immediates. The moving
        // collector evacuates any interior cons and rewrites the value slot.
        Boxed::NativeRecord(rec) => {
            for (_, v) in rec.fields.iter_mut() {
                visit(v);
            }
        }
        // HamtMap interiors are off-heap `Box`-RAII (design section 9.9.2), never
        // arena-resident, so there is NOTHING to evacuate: the arm is a no-op and
        // -- decisively -- it NEVER calls `visit`, so it never rewrites an
        // interior word of a structurally-shared HAMT node (which would alias
        // every clone of the map, in this process and in others / ETS /
        // persistent_term -- a UAF the in-place trace cannot fix, section 9.9.2).
        // The tripwire below guards against the off-heap promotion being
        // incomplete once C2 makes the arena live: every interior word must be
        // off-arena. At C1.5 (flip OFF) no word is arena-resident, so it is
        // vacuously satisfied; the version that can fail lands with C2's
        // construction-path off-heap promotion (the deferred C1.6 work).
        // `map` is consumed only by the debug_assertions tripwire below, so
        // release builds would flag it unused (dev-profile clippy never sees
        // this: debug_assertions is on there).
        #[cfg_attr(not(debug_assertions), allow(unused_variables))]
        Boxed::HamtMap(map) =>
        {
            #[cfg(debug_assertions)]
            for (k, v) in map.map.iter() {
                debug_assert!(
                    !word_is_arena_cons(slot_word(k)) && !word_is_arena_cons(slot_word(v)),
                    "C1.5 invariant: a HamtMap interior must be off-heap Box-RAII cons, \
                     never arena-resident (design section 9.9.6); an arena cons leaked \
                     into a shared map and would be invisible to the in-place trace"
                );
            }
        }
        // No interior `Term`: inert to the trace.
        Boxed::BigInt(_)
        | Boxed::Float(_)
        | Boxed::Ref(_)
        | Boxed::MagicRef(..)
        | Boxed::Port(_)
        | Boxed::Resource(_)
        | Boxed::Pid(_)
        | Boxed::Binary(_)
        | Boxed::BitBinary(_)
        | Boxed::MatchContext(_) => {}
    }
}

/// Debug-only tripwire predicate for [`visit_boxed_interior_slots`]'s HamtMap
/// arm: is `w` a cons word that addresses a live arena [`Region`] (as opposed to
/// the off-heap pool / `Box`-RAII form a HamtMap interior must use)?
///
/// When no process arena is installed, no cons word is arena-resident and this
/// returns `false`. With process arenas enabled, it catches construction paths
/// that leak a collectable cons into a structurally shared map. It also returns
/// `false` for every non-cons word.
#[cfg(debug_assertions)]
fn word_is_arena_cons(w: u64) -> bool {
    // A cons word whose cell lies in the CURRENTLY-INSTALLED young `Region` is
    // arena-resident. HAMT interiors use heap-independent storage, so one must never be
    // in the installed arena -- if one is, a construction path forgot the
    // off-heap copy (a UAF waiting to happen, since the in-place trace skips
    // HamtMap).
    //
    // The check is against the currently-installed arena only (the running
    // process's young region during construction, or the from-space during a
    // GC) -- a process's old region or a sibling's region is not consulted (no
    // global region registry exists, and it would be unsound to deref one). That
    // covers the construction-site leak the tripwire exists to catch: a HamtMap
    // built in a process slot whose interior landed in that slot's young region.
    // Non-cons words are never arena cons.
    if w & TAG_MASK != TAG_CONS {
        return false;
    }
    if w & CONS_SHARED_FLAG != 0 {
        return false;
    }
    let arena = crate::arena::current_arena_ptr();
    if arena.is_null() || arena == crate::arena::copy_into_sentinel() {
        return false;
    }
    let addr = (w & !TAG_MASK) as usize;
    // SAFETY: a non-null, non-sentinel `current_arena` is a live `*mut Region`
    // the scheduler installed (move-stable boxed pointee, S3a'); the running
    // thread holds the only `&mut` to it, so this shared borrow does not alias.
    let region: &Region = unsafe { &*(arena as *const Region) };
    region.owns_addr(addr)
}

/// A provenance-carrying handle to a 16-byte cons cell, the unit the copying
/// collector relocates. Wraps a `*mut ConsCell` recovered via exposed
/// provenance; every deref is a contracted `unsafe` operation discharged behind
/// a safe method here so the `dreamvm-gc` collector never writes `unsafe`.
#[derive(Debug, Clone, Copy)]
pub struct ConsPtr {
    ptr: *mut ConsCell,
}

impl ConsPtr {
    /// Recover the cons pointer from a `0b001`-tagged word (the `cons_ptr`
    /// idiom: mask the tag, recover provenance). Caller guarantees `w` is a live
    /// `0b001` cons word.
    #[inline]
    fn from_cons_word(w: u64) -> ConsPtr {
        // Bit 48 marks heap-independent shared cells; strip it alongside the
        // primary tag before recovering provenance. This mirrors
        // `tagged::cons_ptr` exactly.
        let addr = (w & !TAG_MASK & !CONS_SHARED_FLAG) as usize;
        ConsPtr {
            ptr: core::ptr::with_exposed_provenance_mut(addr),
        }
    }

    /// The cell's `head` word, by copy. Does NOT take ownership of any payload
    /// the word points at (the collector reads it to classify, then either
    /// rewrites it in to-space or follows it).
    ///
    /// # Safety
    /// `self` points at a live, initialized cons cell (a from-space cell not
    /// yet overwritten by a forwarding mark, or a to-space cell). The read does
    /// not move out -- the underlying word stays owned by the cell.
    #[inline]
    pub unsafe fn head_word(self) -> u64 {
        // SAFETY (delegated): live, initialized cell per the contract; reading
        // the `head` field copies its `u64` without transferring ownership.
        unsafe { (*self.ptr).head.raw_word() }
    }

    /// The cell's `tail` word, by copy. See [`head_word`](ConsPtr::head_word).
    ///
    /// # Safety
    /// As [`head_word`](ConsPtr::head_word).
    #[inline]
    pub unsafe fn tail_word(self) -> u64 {
        // SAFETY (delegated): live, initialized cell per the contract.
        unsafe { (*self.ptr).tail.raw_word() }
    }

    /// Overwrite the cell's `head` word in place (the collector's slot-rewrite:
    /// after evacuating the head's cons cell, write back the re-tagged to-space
    /// word). The previous word is overwritten WITHOUT running its Drop -- the
    /// collector only rewrites cons pointers it has already relocated to a live
    /// to-space cell, never the last owner of a boxed payload. Using
    /// `ptr::write` rather than assignment is required: an
    /// assignment would Drop the old `head`, double-freeing the just-relocated
    /// cell.
    ///
    /// # Safety
    /// `self` points at a live, initialized cons cell uniquely accessible to
    /// the collector during the stop-the-world scan (no aliasing `&mut`). `w` is
    /// a valid `Term` word.
    #[inline]
    pub unsafe fn set_head_word(self, w: u64) {
        // SAFETY (delegated): unique, live cell per the contract; `ptr::write`
        // stores the raw word in place without reading/dropping the old value.
        unsafe {
            core::ptr::addr_of_mut!((*self.ptr).head).write(Term::from_raw_word(w));
        }
    }

    /// Overwrite the cell's `tail` word in place. See
    /// [`set_head_word`](ConsPtr::set_head_word).
    ///
    /// # Safety
    /// As [`set_head_word`](ConsPtr::set_head_word).
    #[inline]
    pub unsafe fn set_tail_word(self, w: u64) {
        // SAFETY (delegated): unique, live cell per the contract.
        unsafe {
            core::ptr::addr_of_mut!((*self.ptr).tail).write(Term::from_raw_word(w));
        }
    }

    /// Is this cell forwarded (already evacuated this cycle)? Reads the `head`
    /// word's primary tag and tests it against [`TAG_MOVED`].
    ///
    /// # Safety
    /// `self` points at a live, initialized from-space cons cell.
    #[inline]
    pub unsafe fn is_forwarded(self) -> bool {
        // SAFETY (delegated): live cell per the contract; read the head word.
        let head = unsafe { self.head_word() };
        head & TAG_MASK == TAG_MOVED
    }

    /// Read the forwarding pointer from an already-forwarded from-space cell: the
    /// `tail` word holds the exposed to-space address. Recover it via exposed
    /// provenance (NOT an int-to-ptr cast).
    ///
    /// # Safety
    /// `self` points at a from-space cons cell for which
    /// [`is_forwarded`](ConsPtr::is_forwarded) returned `true`; the stored
    /// to-space address is live (its slab is retained until `bulk_reclaim`).
    #[inline]
    pub unsafe fn forwarded_to(self) -> ConsPtr {
        // SAFETY (delegated): a forwarded cell's `tail` word is the exposed
        // to-space address `mark_forwarded` wrote; recover the pointer.
        let addr = unsafe { self.tail_word() } as usize;
        ConsPtr {
            ptr: core::ptr::with_exposed_provenance_mut(addr),
        }
    }

    /// Write the forwarding mark into this (from-space) cell after its contents
    /// have been copied to `to`: the `head` word becomes a [`TAG_MOVED`]
    /// sentinel and the `tail` word the *exposed* to-space address. A later
    /// visit reads the mark ([`is_forwarded`](ConsPtr::is_forwarded)) and
    /// recovers `to` ([`forwarded_to`](ConsPtr::forwarded_to)).
    ///
    /// The old head/tail words are overwritten WITHOUT running Drop -- they were
    /// already `ptr::copy`d into the to-space cell, which now owns them, and a
    /// from-space cons cell never owns its head/tail payloads anyway (design
    /// section 2.3). The overwrite is a raw word store.
    ///
    /// # Safety
    /// `self` is a live from-space cons cell whose 16 bytes have already been
    /// copied to `to`; called exactly once per cell per cycle.
    #[inline]
    pub unsafe fn mark_forwarded(self, to: ConsPtr) {
        let to_addr = to.ptr.expose_provenance() as u64;
        // SAFETY (delegated): unique live from-space cell per the contract.
        // `ptr::write` stores the raw word without reading (so no Drop runs on
        // the bytes already copied to to-space).
        unsafe {
            core::ptr::addr_of_mut!((*self.ptr).head).write(Term::from_raw_word(TAG_MOVED));
            core::ptr::addr_of_mut!((*self.ptr).tail).write(Term::from_raw_word(to_addr));
        }
    }

    /// Synthesise the `0b001`-tagged `Term` word that addresses THIS cell, by
    /// exposing its provenance and OR-ing in the cons tag -- the identical idiom
    /// `cons_alloc` uses. This is how a relocated cell's new to-space address is
    /// written back into a root/scan slot WITHOUT bit-copying a from-space word
    /// (the provenance violation the design forbids).
    #[inline]
    pub fn retag_word(self) -> u64 {
        (self.ptr.expose_provenance() as u64) | TAG_CONS
    }

    /// Raw address (for debug / identity comparison in tests). NOT for deref.
    #[inline]
    pub fn addr(self) -> usize {
        self.ptr.addr()
    }
}

/// A fixed-size, region-private backing store for to-space (and from-space) cons
/// cells. UNLIKE the `cons_pool` slabs, a `Slab` is owned wholesale by one
/// [`crate::arena_kernel`] consumer (the collector's `Region`), bump-allocated,
/// and discarded in one operation on `bulk_reclaim` -- no free-list, no
/// cross-thread `Arc`, no per-cell accounting. A `Region` is process-local and
/// torn down stop-the-world, so the slab pool's cross-thread teardown machinery
/// is unnecessary here; the simpler bump-and-discard is exactly the
/// from-space-discard the Cheney scan wants.
pub struct Slab {
    /// Raw base of the `[ConsCell; capacity]` array (from `Box::into_raw`).
    base: *mut ConsCell,
    /// Number of cells handed out so far (the bump cursor).
    cursor: usize,
    /// Total cells the slab can hold.
    capacity: usize,
}

impl Slab {
    /// Allocate a fresh slab holding `capacity` cons cells. The backing array is
    /// boxed (8-aligned, `ConsCell` is `repr(C)` of two `u64`s) and its
    /// provenance exposed once at construction so every [`ConsPtr`] derived from
    /// a bump is soundly recoverable via exposed provenance.
    pub fn with_capacity(capacity: usize) -> Slab {
        // Build an uninitialized-but-inert backing array. Cells are never read
        // before `bump` writes them (the cursor gates every handout), so a zero/
        // nil fill is immaterial; we fill with nil words for tidiness.
        let cells: Box<[ConsCell]> = (0..capacity)
            .map(|_| ConsCell {
                head: Term::nil(),
                tail: Term::nil(),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let base = Box::into_raw(cells) as *mut ConsCell;
        // Expose the allocation's provenance once (the `SlabStore::new` idiom):
        // every `ConsPtr` later handed out from `base.add(i)` carries this
        // exposed provenance, so `with_exposed_provenance_mut` recovery is sound.
        let _ = (base as *const ConsCell).expose_provenance();
        Slab {
            base,
            cursor: 0,
            capacity,
        }
    }

    /// Bump-allocate one cell, copying `head`/`tail` *words* into it, and return
    /// a [`ConsPtr`] to it. Returns `None` when the slab is full (the `Region`
    /// rolls to a fresh slab).
    ///
    /// The 16 bytes are written as RAW WORDS (no Drop, no re-derivation of the
    /// payloads): the collector hands the from-space head/tail words straight
    /// through; the to-space cell becomes the live owner of whatever those words
    /// addressed, and the from-space cell is about to be forwarding-marked, so
    /// the words are moved, not duplicated.
    #[inline]
    pub fn bump(&mut self, head_word: u64, tail_word: u64) -> Option<ConsPtr> {
        if self.cursor >= self.capacity {
            return None;
        }
        let idx = self.cursor;
        self.cursor += 1;
        // SAFETY: `idx < capacity` (checked above), so `base.add(idx)` is in
        // bounds of the boxed allocation; `base` is live for the slab's life.
        // We `ptr::write` the cell (no Drop of the inert nil placeholder beyond
        // a no-op immediate drop) with the raw words.
        let cell = unsafe { self.base.add(idx) };
        unsafe {
            core::ptr::addr_of_mut!((*cell).head).write(Term::from_raw_word(head_word));
            core::ptr::addr_of_mut!((*cell).tail).write(Term::from_raw_word(tail_word));
        }
        // Expose this cell's provenance (sub-derived from the slab's exposed
        // base) so the returned `ConsPtr`'s later `retag_word` / recovery round-
        // trip is sound.
        let _ = (cell as *const ConsCell).expose_provenance();
        Some(ConsPtr { ptr: cell })
    }

    /// A [`ConsPtr`] to the `idx`-th already-bumped cell, for the Cheney scan
    /// cursor (which walks `[base, alloc)` in order). Returns `None` past the
    /// bump cursor.
    #[inline]
    pub fn cell_at(&self, idx: usize) -> Option<ConsPtr> {
        if idx >= self.cursor {
            return None;
        }
        // SAFETY: `idx < cursor <= capacity`, so the cell is in bounds AND was
        // written by a prior `bump` (initialized).
        let cell = unsafe { self.base.add(idx) };
        Some(ConsPtr { ptr: cell })
    }

    /// Number of cells handed out (the bump cursor / scan extent).
    #[inline]
    pub fn len(&self) -> usize {
        self.cursor
    }

    /// Whether `addr` falls within this slab's backing `[ConsCell; capacity]`
    /// allocation. This is the collector's constant-time per-slab from-space
    /// check, not a scan of individual cells. A cell address is
    /// `base + i*size_of::<ConsCell>()`; the half-open range
    /// `[base, base + capacity*16)` covers exactly this slab's cells.
    #[inline]
    pub fn owns_addr(&self, addr: usize) -> bool {
        let (base, end) = self.addr_range();
        addr >= base && addr < end
    }

    /// The slab's `[base, end)` cell-address range.
    #[inline]
    pub fn addr_range(&self) -> (usize, usize) {
        let base = self.base.addr();
        (
            base,
            base + self.capacity * core::mem::size_of::<ConsCell>(),
        )
    }

    /// Whether no cell has been handed out.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cursor == 0
    }
}

impl Drop for Slab {
    /// Reclaim the backing array WITHOUT running any per-cell `Term::Drop`. A
    /// slab's cells hold only raw words the collector has already accounted, so
    /// dropping them as `Term`s would double-free:
    ///
    /// - A discarded FROM-space slab's cells are forwarding marks (`TAG_MOVED` +
    ///   a raw address word -- both immediates, no-op drops) or never-visited
    ///   dead words. A dead cons cell owns nothing: its head and tail payloads
    ///   are accounted for independently by the trace.
    /// - A to-space slab's live cells are owned by the live heap, so this `Drop`
    ///   does not run while they are live.
    ///
    /// So we free the raw backing buffer directly (`dealloc`) rather than
    /// reconstituting a `Box<[ConsCell]>` (whose drop would run each cell's field
    /// drops). `bump`'s unbumped placeholder cells hold inert nil words; the
    /// bumped cells hold collector-accounted words. Either way, no `Term::Drop`.
    fn drop(&mut self) {
        // C8 diagnostic (DREAMVM_GC_LEAK_POISON): instead of freeing, overwrite
        // every cell's words with a recognizable POISON sentinel and LEAK the
        // backing allocation. A stale pointer into this reclaimed slab then reads
        // the poison DETERMINISTICALLY (not whatever the reallocator handed back),
        // so a dangling-read crash surfaces the SAME poison word every run -- the
        // signature that pinpoints a missed root / non-root holder. The poison
        // word `0xC8C8C8C8C8C8C8C3` carries a `0b011` reserved tag so `classify`
        // panics on it loudly with a stable value.
        if std::env::var_os("DREAMVM_GC_LEAK_POISON").is_some() {
            const POISON: u64 = 0xC8C8_C8C8_C8C8_C8C3;
            // C9: record this freed range so a per-op scan can attribute a
            // dangling pointer into it to the cross-process escape, even after
            // the owning process exited.
            #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
            {
                let (base, end) = self.addr_range();
                crate::arena::record_freed_range(base, end);
            }
            for i in 0..self.capacity {
                // SAFETY: `i < capacity`, in bounds of the live boxed allocation;
                // raw word writes, no Drop (the cells hold accounted words).
                unsafe {
                    let cell = self.base.add(i);
                    core::ptr::addr_of_mut!((*cell).head).write(Term::from_raw_word(POISON));
                    core::ptr::addr_of_mut!((*cell).tail).write(Term::from_raw_word(POISON));
                }
            }
            return; // leak: the allocation is intentionally not freed.
        }
        // SAFETY: `base` came from `Box::into_raw` of a `Box<[ConsCell]>` of
        // `capacity` cells in `with_capacity`, reconstructed here exactly once.
        // We free the raw byte buffer WITHOUT running each `ConsCell`'s field
        // drops: a from-space slab's words are forwarding marks / dead words the
        // collector has already accounted (their payloads were moved to to-space
        // or are unreachable), so running `Term::Drop` per slot would double-free
        // a relocated payload. Rebuild as a `Box<[ManuallyDrop<ConsCell>]>`-
        // equivalent by deallocating the raw allocation directly.
        unsafe {
            let layout = std::alloc::Layout::array::<ConsCell>(self.capacity)
                .expect("slab layout is valid (built by with_capacity)");
            std::alloc::dealloc(self.base as *mut u8, layout);
        }
    }
}

// SAFETY: a `Slab` owns its backing allocation exclusively; the raw `*mut
// ConsCell` `base` is never shared across threads while live (a `Region`, and
// thus its slabs, is process-local and accessed only by the stop-the-world
// collector on one scheduler thread). The cells carry only `Term` words, which
// are themselves `Send` by the crate's existing contract.
unsafe impl Send for Slab {}

// ---------------------------------------------------------------------------
// Region -- the process-local bump arena
// ---------------------------------------------------------------------------

/// Cons cells per [`Region`] slab. Matches the `cons_pool` slab granularity
/// (4096 cells = 64 KiB): one allocation amortised across many cells, and the
/// region rolls to a fresh slab when one fills.
const REGION_SLAB_CELLS: usize = 4096;

/// A from-space or to-space arena: a growable sequence of bump-allocated
/// [`Slab`]s holding cons cells. A `Region` is process-local and torn down
/// stop-the-world, so no cross-thread machinery is needed -- the simpler
/// bump-and-discard matches the Cheney collector's wholesale from-space
/// reclamation.
///
/// As to-space, the collector's `evacuate` bumps cells into it. As from-space,
/// it owns the cells the trace relocates *out of* and is discarded by
/// [`bulk_reclaim`](Region::bulk_reclaim).
///
/// # Layering
///
/// Term allocation needs to name the region but cannot depend on the higher
/// `dreamvm-gc` layer. This crate therefore owns the storage primitive;
/// `dreamvm-gc` owns the policy for tracing and reclaiming it.
pub struct Region {
    /// The slabs, in allocation order. `slabs[i]`'s cells precede `slabs[i+1]`'s
    /// in the global cell index, so the Cheney scan walks them in order.
    slabs: Vec<Slab>,
    /// Per-slab capacity (cells). Constant for the region's life.
    slab_cells: usize,
    /// Running count of cells handed out across all slabs, maintained by
    /// [`bump`](Region::bump) so [`len`](Region::len) is O(1). A region only ever
    /// grows (slabs are never dropped individually -- the whole region is
    /// discarded by [`bulk_reclaim`](Region::bulk_reclaim)), so `bump` is the sole
    /// mutation and a single `+= 1` keeps this exact. Invariant:
    /// `total_len == slabs.iter().map(Slab::len).sum()`.
    total_len: usize,
    /// Process-local boxed allocations made while this region was young.
    /// Records carry accounting provenance only; Rc/Arc remains the payload
    /// owner. Duplicate addresses are permitted because an allocation may die
    /// and the allocator may reuse its address before the next collection.
    boxed_allocations: Vec<BoxAllocation>,
    /// Sum of `words` across `boxed_allocations`, maintained incrementally.
    boxed_words: usize,
    /// Sum of `binary_words` across `boxed_allocations`, maintained
    /// incrementally. This is the generation's contribution to OTP's binary
    /// virtual heap (`MSO(p).overhead` for young, `p->bin_old_vheap` for old):
    /// off-heap refc payload that the ordinary word ledger cannot see, because
    /// a refc binary costs a fixed handful of heap words no matter how many
    /// megabytes it retains.
    boxed_binary_words: usize,
    /// Whether any cell has ever been bumped with a word whose ownership needs
    /// an individual destructor: a boxed payload or a flagged shared cons cell.
    /// Ordinary arena cons and immediates remain bulk-reclaimable. `bump` tracks
    /// this conservatively so [`reclaim_dead`](crate) may skip its dead-cell walk
    /// only for regions that contain no individually-owned references.
    saw_destructor_word: bool,
}

#[derive(Debug, Clone, Copy)]
struct BoxAllocation {
    addr: usize,
    words: usize,
    /// Off-heap refc binary payload this box retains, in BEAM words
    /// (OTP's `orig_size / sizeof(Eterm)`). Recorded at registration so the
    /// figure travels with the record: a promotion moves the record verbatim,
    /// and the surviving payload is therefore known without re-walking terms.
    binary_words: usize,
}

/// Physical boxed words retained and discarded while relocating a region's
/// allocation ledger.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub struct BoxWordTally {
    /// Shallow boxed words whose allocations remain reachable.
    pub kept: usize,
    /// Shallow boxed words whose allocations are unreachable.
    pub dropped: usize,
    /// Off-heap refc binary payload, in BEAM words, retained by the surviving
    /// allocations. The collector charges this to the destination generation's
    /// binary virtual heap; the payload behind dropped records is released
    /// with them.
    pub kept_binary: usize,
}

impl Region {
    /// A fresh, empty region with the default slab granularity.
    pub fn new() -> Region {
        Region {
            slabs: Vec::new(),
            slab_cells: REGION_SLAB_CELLS,
            total_len: 0,
            boxed_allocations: Vec::new(),
            boxed_words: 0,
            boxed_binary_words: 0,
            saw_destructor_word: false,
        }
    }

    /// A fresh region with an explicit slab size -- for tests that want to force
    /// the multi-slab roll-over path with a handful of cells.
    ///
    /// # Panics
    ///
    /// Panics if `slab_cells` is zero. A zero-cell slab could never satisfy the
    /// first `bump`, so the roll-over loop would spin allocating empty slabs
    /// forever; rejecting it here turns a hang into an immediate, located
    /// failure. This is a caller contract, not a runtime condition.
    pub fn with_slab_cells(slab_cells: usize) -> Region {
        assert!(slab_cells > 0, "a region slab must hold at least one cell");
        Region {
            slabs: Vec::new(),
            slab_cells,
            total_len: 0,
            boxed_allocations: Vec::new(),
            boxed_words: 0,
            boxed_binary_words: 0,
            saw_destructor_word: false,
        }
    }

    /// Total cons cells handed out across all slabs (the global bump extent).
    /// O(1): a running count maintained by [`bump`](Region::bump), NOT an
    /// O(slabs) per-call sum. The Cheney scan (`cheney_collect_with_start`)
    /// re-reads this every cursor iteration and `reclaim_dead` reads it once per
    /// collection, so the O(slabs) sum surfaced as ~2% self-time (`Region::len`)
    /// on GC-heavy rows; the running count removes it.
    #[inline]
    pub fn len(&self) -> usize {
        self.total_len
    }

    /// Physical process-heap occupancy in BEAM words.
    ///
    /// Every cons cell occupies two words. Boxed allocations contribute their
    /// shallow footprint; referenced children have their own cons cells or box
    /// records, so this sum does not count a nested allocation twice.
    #[inline]
    pub fn word_len(&self) -> usize {
        self.total_len
            .saturating_mul(2)
            .saturating_add(self.boxed_words)
    }

    /// Register a separately allocated process-local box in this generation.
    ///
    /// `words` is the box's shallow BEAM-word footprint; `binary_words` is the
    /// off-heap refc binary payload it retains, in BEAM words (0 for every box
    /// that retains none). Both are shallow: nested boxes register their own
    /// allocations, so a recursive sum would double count.
    #[inline]
    pub fn register_box(&mut self, addr: usize, words: usize, binary_words: usize) {
        self.boxed_allocations.push(BoxAllocation {
            addr,
            words,
            binary_words,
        });
        self.boxed_words = self.boxed_words.saturating_add(words);
        self.boxed_binary_words = self.boxed_binary_words.saturating_add(binary_words);
    }

    /// Off-heap refc binary payload retained by this generation's live box
    /// records, in BEAM words.
    ///
    /// This is the arena analogue of OTP's `MSO(p).overhead` (young region) and
    /// `p->bin_old_vheap` (old region): the budget that makes a process holding
    /// megabytes of binary in a nearly-empty heap collect anyway.
    #[inline]
    pub fn boxed_binary_words(&self) -> usize {
        self.boxed_binary_words
    }

    /// Move this region's live box records to `to`, returning exact source-word
    /// accounting. `live` contains the distinct box addresses found by the
    /// trace and is consumed as records claim them.
    ///
    /// Records are examined newest-first so an allocator-reused address names
    /// its latest still-live allocation; older records at that address are
    /// garbage from before the reuse. The retained records are restored to
    /// allocation order before appending to the destination generation.
    pub fn relocate_live_boxes_to<S: BuildHasher>(
        &mut self,
        live: &mut HashSet<usize, S>,
        to: &mut Region,
    ) -> BoxWordTally {
        let before = self.boxed_words;
        let mut kept = Vec::new();
        for allocation in self.boxed_allocations.drain(..).rev() {
            if live.remove(&allocation.addr) {
                kept.push(allocation);
            }
        }
        kept.reverse();
        let (kept_words, kept_binary) =
            kept.iter()
                .fold((0usize, 0usize), |(words, binary), allocation| {
                    (
                        words.saturating_add(allocation.words),
                        binary.saturating_add(allocation.binary_words),
                    )
                });
        self.boxed_words = 0;
        // The source generation keeps no box records, so its binary virtual
        // heap empties with them: the payload behind a dropped record is
        // released when the record's `Rc` owner dies.
        self.boxed_binary_words = 0;
        to.boxed_words = to.boxed_words.saturating_add(kept_words);
        to.boxed_binary_words = to.boxed_binary_words.saturating_add(kept_binary);
        to.boxed_allocations.extend(kept);
        BoxWordTally {
            kept: kept_words,
            dropped: before.saturating_sub(kept_words),
            kept_binary,
        }
    }

    /// Whether any cell in this region has owned a boxed word or shared cons
    /// reference. When `false`, `reclaim_dead` has no per-word destructor to run
    /// and can skip the dead-cell walk for the common pure-list case.
    #[inline]
    pub fn saw_destructor_word(&self) -> bool {
        self.saw_destructor_word
    }

    /// Whether the region has handed out no cons or boxed allocations.
    pub fn is_empty(&self) -> bool {
        self.total_len == 0 && self.boxed_allocations.is_empty()
    }

    /// Whether `addr` is the base of a cons cell this region owns (any slab's
    /// range). The minor collector evacuates cells in the young region and
    /// leaves old or heap-independent cells in place. This performs one range
    /// check per slab at collection time, never on the cons allocation path.
    #[inline]
    pub fn owns_addr(&self, addr: usize) -> bool {
        self.slabs.iter().any(|s| s.owns_addr(addr))
    }

    /// The `[base, end)` address range of each slab, for the generational scan's
    /// from-space predicate. The collector captures these by value so its
    /// predicate closure borrows no `Region` (keeping the from-space borrow
    /// short and the `dreamvm-gc::heap` field-borrow split clean). Cheap: one
    /// entry per slab (cells / 4096).
    #[inline]
    pub fn slab_ranges(&self) -> Vec<(usize, usize)> {
        self.slabs.iter().map(|s| s.addr_range()).collect()
    }

    /// Bump-allocate one cell carrying `head_word`/`tail_word`, rolling to a
    /// fresh slab when the current one is full. Returns a [`ConsPtr`] to the
    /// newly-written cell.
    ///
    /// # Panics
    ///
    /// Panics if the freshly-rolled slab rejects the first cell, which would
    /// mean a slab was constructed with zero capacity. `Region::new` and
    /// [`Region::with_slab_cells`] both refuse that, so reaching this is an
    /// invariant break inside the region rather than anything a caller can
    /// provoke.
    pub fn bump(&mut self, head_word: u64, tail_word: u64) -> ConsPtr {
        // Every call hands out exactly one cell, so the running length grows by
        // one regardless of whether we bumped the last slab or rolled a fresh one
        // (keeps `len()` O(1); see the `total_len` invariant).
        self.total_len += 1;
        // Record words that retain an individually-owned allocation. Bitwise
        // operators keep the common pure-arena-list path branchless.
        let needs_drop = |word: u64| {
            (word & TAG_MASK == TAG_BOXED)
                | ((word & TAG_MASK == TAG_CONS) & (word & CONS_SHARED_FLAG != 0))
        };
        self.saw_destructor_word |= needs_drop(head_word) | needs_drop(tail_word);
        if let Some(last) = self.slabs.last_mut()
            && let Some(p) = last.bump(head_word, tail_word)
        {
            #[cfg(feature = "test-observability")]
            crate::storage_observation::record_cons_allocation(
                crate::storage_observation::TermConsStorage::ProcessRegion,
            );
            return p;
        }
        // No slab, or the last one is full: allocate a fresh slab and bump it.
        let mut slab = Slab::with_capacity(self.slab_cells);
        let p = slab
            .bump(head_word, tail_word)
            .expect("a fresh slab always has room for the first cell");
        self.slabs.push(slab);
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_cons_allocation(
            crate::storage_observation::TermConsStorage::ProcessRegion,
        );
        p
    }

    /// The cell at global index `idx` (across slabs in order), or `None` past the
    /// bump extent. The Cheney scan walks `[0, alloc)` through this.
    ///
    /// O(slabs): it re-walks the slab list from the front. A caller sweeping the
    /// whole extent (`reclaim_dead`, the missed-root scan) must use
    /// [`Self::cells`]
    /// instead -- `for idx in 0..len { cell_at(idx) }` is O(cells * slabs), a
    /// quadratic on a large multi-slab region.
    pub fn cell_at(&self, idx: usize) -> Option<ConsPtr> {
        let mut base = 0usize;
        for slab in &self.slabs {
            let n = slab.len();
            if idx < base + n {
                return slab.cell_at(idx - base);
            }
            base += n;
        }
        None
    }

    /// Every bumped cell in bump order (`[0, alloc)`), walking the slabs
    /// sequentially -- O(cells) total.
    ///
    /// The whole-extent sweep every full-region walker wants. Unlike repeated
    /// [`Self::cell_at`] (which re-walks the slab list from the front on each index, so
    /// a `for idx in 0..len` loop is O(cells * slabs) = O(cells^2 / slab_cells)),
    /// this advances one slab cursor, so sweeping a large cons region -- e.g. a
    /// list-mode socket recv that conses one cell per payload byte -- is linear.
    ///
    /// # Panics
    ///
    /// The returned iterator panics if a slab reports a length its own
    /// `cell_at` will not serve. Each index comes from `0..slab.len()` on the
    /// same slab being indexed, so this is an invariant break inside the slab
    /// rather than a caller condition.
    pub fn cells(&self) -> impl Iterator<Item = ConsPtr> + '_ {
        self.slabs
            .iter()
            .flat_map(|slab| (0..slab.len()).map(move |i| slab.cell_at(i).expect("i < slab.len()")))
    }

    /// Seed a [`RegionScanCursor`] at global bump index `start` for the Cheney
    /// to-space scan. `start` is the pre-existing extent a minor GC must not
    /// re-scan (0 for a fresh to-space). O(slabs) once -- amortised to O(1) per
    /// cell over the whole scan, versus [`cell_at`](Region::cell_at)'s O(slabs)
    /// on EVERY scanned cell (the promoted-list quadratic: a large live cons
    /// structure survives into to-space and the front-walk repeats per cell).
    ///
    /// `start <= len()`. When `start == len()` the cursor sits at the frontier --
    /// its [`cell`](RegionScanCursor::cell) is `None` until the scan bumps a cell
    /// there -- which is exactly where a minor GC's scan begins (the roots are
    /// evacuated past `start` first, then the cursor chases the growing extent).
    pub fn scan_cursor(&self, start: usize) -> RegionScanCursor {
        debug_assert!(
            start <= self.total_len,
            "scan cursor seeded past the extent"
        );
        let mut slab_idx = 0;
        let mut local_idx = start;
        // Walk full slabs off the front until `local_idx` lands inside a slab, or
        // we reach the last slab -- which the cursor never advances past, because
        // the frontier lives there (only the last slab grows during the scan).
        // Non-last slabs are full at `slab_cells`, so this is O(slabs), run once.
        while slab_idx + 1 < self.slabs.len() && local_idx >= self.slabs[slab_idx].len() {
            local_idx -= self.slabs[slab_idx].len();
            slab_idx += 1;
        }
        RegionScanCursor {
            slab_idx,
            local_idx,
        }
    }

    /// Discard from-space wholesale: drop every slab, freeing all cells'
    /// backing memory in bulk. Dead cells -- never
    /// visited by the trace -- cost zero per-cell work; the forwarding shadows
    /// of live cells (now copied to to-space) are discarded with them.
    ///
    /// This consumes the region. After it, no `ConsPtr` into this from-space is
    /// valid. That is sound because the Cheney scan has already rewritten every
    /// live reference to point into to-space.
    pub fn bulk_reclaim(self) {
        // Dropping `self` drops each `Slab`, whose `Drop` frees the backing
        // allocation as raw memory. There is no per-cell `Term::Drop`: the
        // words are forwarding marks or dead words the collector has accounted
        // for (design section 2.3). Explicit for intent.
        drop(self);
    }
}

impl Default for Region {
    fn default() -> Region {
        Region::new()
    }
}

/// A resumable cursor over a [`Region`]'s bumped cells, for the Cheney to-space
/// scan. Holds a `(slab index, in-slab offset)` position instead of a global
/// index, so deriving the current cell is O(1) -- versus
/// [`Region::cell_at`](Region::cell_at), which re-walks the slab list from the
/// front on every call (O(slabs), and O(cells * slabs) across a whole scan: the
/// promoted-list quadratic where a large LIVE cons structure survives into
/// to-space).
///
/// It survives to-space GROWTH during the scan -- the scan's own `evacuate`
/// bumps interior cells into to-space, appending to the last slab and pushing
/// fresh slabs. That is sound because (a) slab backing allocations never move
/// (each is a separate `Box`), so a [`ConsPtr`] re-derived from the cursor stays
/// valid across a slab-`Vec` reallocation, and (b) only the LAST slab ever
/// grows: once a newer slab is pushed, every earlier slab is frozen full, so a
/// position the cursor has already crossed never shifts. The collector advances
/// the cursor in lockstep with the scan and re-queries the cell AFTER each
/// `evacuate` (never holding it across the `&mut to_space` borrow), preserving
/// the collector's borrow discipline. See `cheney_collect_with_start`.
#[derive(Debug, Clone, Copy)]
pub struct RegionScanCursor {
    /// Index into `Region::slabs` of the slab the cursor currently sits in.
    slab_idx: usize,
    /// Offset of the current cell within `slabs[slab_idx]`.
    local_idx: usize,
}

impl RegionScanCursor {
    /// The cell at the cursor's current position, or `None` when the cursor has
    /// reached the region's bump frontier (every cell up to `len()` scanned).
    /// O(1): index the slab `Vec`, then `Slab::cell_at` (a `base.add`). The slab
    /// `Vec` may have reallocated since the cursor was seeded, but the cursor
    /// holds indices, not pointers, so re-indexing recovers the (unmoved) cell.
    #[inline]
    pub fn cell(&self, region: &Region) -> Option<ConsPtr> {
        region.slabs.get(self.slab_idx)?.cell_at(self.local_idx)
    }

    /// Advance one cell in global bump order, rolling into the next slab when the
    /// current one is exhausted at the cursor. O(1) amortised (each roll crosses
    /// one full slab exactly once). Never rolls off the LAST slab: it is the one
    /// the scan's evacuation grows, so the frontier lives there and the next cell
    /// may still appear at this position after more cells are bumped.
    #[inline]
    pub fn advance(&mut self, region: &Region) {
        self.local_idx += 1;
        while self.slab_idx + 1 < region.slabs.len()
            && self.local_idx >= region.slabs[self.slab_idx].len()
        {
            self.local_idx -= region.slabs[self.slab_idx].len();
            self.slab_idx += 1;
        }
    }
}

/// Bump one cons cell carrying `head_word`/`tail_word` into the `Region` the
/// type-erased `current_arena` pointer addresses, returning the freshly-written
/// [`ConsPtr`]. The S3b flip's `cons_alloc` calls this for every in-slot cons
/// allocation: the deref of the opaque `current_arena` pointer (installed by
/// `ProcessHeap::young_region_ptr` -> `enter_current_arena`) lives HERE, in the
/// crate that owns `Region`, so `tagged.rs` never names a layer-6 type and the
/// raw cast stays inside this module.
///
/// # Safety
///
/// `arena` MUST be a live `*mut Region` minted by
/// `ProcessHeap::young_region_ptr` for a `ProcessHeap` that is still alive. The
/// `Region` pointee is the `young` field inside the boxed `HeapRegions` pair
/// and is move-stable across a `Process` relocation, so a pointer captured
/// when the process is scheduled stays valid for the whole slot even
/// across a mid-slot `ProcessTable` rehash. The running scheduler thread holds
/// the only `&mut` to that process this slot (`ProcessHeap` is `Send + !Sync`),
/// so the `&mut Region` taken here does not alias a live borrow.
#[inline]
pub unsafe fn region_bump(arena: *mut (), head_word: u64, tail_word: u64) -> ConsPtr {
    debug_assert!(!arena.is_null(), "region_bump on a null arena pointer");
    // SAFETY: by the contract `arena` addresses a live, move-stable `Region`
    // inside the boxed region pair and the caller (the running scheduler
    // thread) holds the only `&mut` to the owning process, so this exclusive
    // borrow does not alias.
    let region: &mut Region = unsafe { &mut *(arena as *mut Region) };
    region.bump(head_word, tail_word)
}

/// Register a process-local box in the Region behind the installed arena.
///
/// The pointer comes from the guarded current-arena seam; misuse is an internal
/// scheduler invariant violation, the same contract as [`region_bump`].
#[inline]
pub fn region_register_box(arena: *mut (), addr: usize, words: usize, binary_words: usize) {
    debug_assert!(
        !arena.is_null(),
        "region_register_box on a null arena pointer"
    );
    let region: &mut Region = unsafe { &mut *(arena as *mut Region) };
    region.register_box(addr, words, binary_words);
}

/// Read physical occupancy through an installed, type-erased Region pointer.
///
/// The pointer comes from the guarded current-arena seam; misuse is an internal
/// scheduler invariant violation, the same contract as [`region_bump`].
#[inline]
pub fn region_word_len_via_ptr(ptr: *mut ()) -> usize {
    debug_assert!(!ptr.is_null(), "region_word_len_via_ptr on null");
    let region: &Region = unsafe { &*(ptr as *const Region) };
    region.word_len()
}

/// Address component of a live boxed word, excluding DREAM's tag and atomic
/// refcount flag.
#[inline]
pub fn boxed_word_addr(word: u64) -> usize {
    crate::tagged::boxed_addr(word)
}

/// Recover a `&Region` from the type-erased `*mut ()` the scheduler arena seam
/// installs (`ProcessHeap::young_region_ptr` -> `enter_current_arena`), and report
/// whether it has handed out no cells.
///
/// The pointer's concrete type is recovered in this crate because this crate
/// owns [`Region`]. This also lets process tests verify that a table rehash does
/// not invalidate the installed region pointer.
///
/// # Safety / contract
///
/// `ptr` MUST be a pointer returned by `ProcessHeap::young_region_ptr` for a
/// `ProcessHeap` that is still alive (the boxed region pair has not been
/// dropped). The `young` field's heap address is stable across a `Process`
/// move, so a pointer captured before a table rehash is still valid after it.
/// This is the property this function exists to check. The caller holds the
/// only `&mut` to that process this slot (`ProcessHeap` is `Send + !Sync`), so
/// the shared borrow taken here does not alias a live `&mut Region`.
///
/// # Panics
///
/// Panics if `ptr` is null. A null here means the caller lost track of which
/// process owns the region, and the alternative is dereferencing it, so the
/// assertion converts an undefined-behaviour path into a located failure.
pub fn region_is_empty_via_ptr(ptr: *mut ()) -> bool {
    assert!(!ptr.is_null(), "arena pointer must be non-null");
    // SAFETY: by the contract `ptr` addresses a live `Region` inside the boxed
    // region pair minted by `ProcessHeap::young_region_ptr`; the boxed
    // allocation is move-stable, so
    // the pointer is valid here. We take a shared borrow for a read-only query
    // and do not retain it past the call.
    let region: &Region = unsafe { &*(ptr as *const Region) };
    region.is_empty()
}

/// Whether the `Region` behind the type-erased arena pointer `ptr` currently owns
/// a cons cell at `addr` (any of its live slabs). The deref side of the off-heap
/// store checker (`Term::debug_assert_off_heap`): it asks "is this stored cell in
/// the running slot's young `Region`?" -- the precise escape the boundary guard
/// forbids, read live (no captured-range staleness) against the same arena pointer
/// the scheduler installed at context-IN.
///
/// # Safety / contract
///
/// `ptr` MUST be a live arena pointer from `ProcessHeap::young_region_ptr` (the
/// same contract as [`region_is_empty_via_ptr`] / [`region_bump`]): a move-stable
/// boxed `Region` whose process is alive, with the running scheduler thread
/// holding the only `&mut`. The shared borrow taken here is read-only and not
/// retained past the call.
pub fn region_owns_addr_via_ptr(ptr: *mut (), addr: usize) -> bool {
    debug_assert!(!ptr.is_null(), "arena pointer must be non-null");
    // SAFETY: contract as documented above; read-only borrow not retained.
    let region: &Region = unsafe { &*(ptr as *const Region) };
    region.owns_addr(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReprView;

    #[test]
    fn classify_distinguishes_shared_cons_boxed_and_immediate() {
        let list = Term::cons(Term::int(1), Term::nil());
        #[cfg(not(feature = "safe-cons-box"))]
        assert!(matches!(classify_word(slot_word(&list)), ConsWord::Shared));
        #[cfg(feature = "safe-cons-box")]
        assert!(matches!(classify_word(slot_word(&list)), ConsWord::Cons(_)));
        #[cfg(not(feature = "safe-cons-box"))]
        let shared_box = crate::tagged::with_shared_boxes(|| Term::tuple(vec![Term::int(1)]));
        #[cfg(not(feature = "safe-cons-box"))]
        assert!(matches!(
            classify_word(slot_word(&shared_box)),
            ConsWord::SharedBoxed
        ));
        // Immediates classify as Other (inert to the trace).
        assert!(matches!(
            classify_word(slot_word(&Term::int(7))),
            ConsWord::Other
        ));
        assert!(matches!(
            classify_word(slot_word(&Term::nil())),
            ConsWord::Other
        ));
        // A boxed payload (tuple) classifies as Boxed (C1.5): the box is not
        // relocated, but the trace recurses into its interior cons.
        assert!(matches!(
            classify_word(slot_word(&Term::tuple(vec![Term::int(1)]))),
            ConsWord::Boxed(_)
        ));
    }

    #[test]
    fn slab_bump_round_trips_words() {
        let mut slab = Slab::with_capacity(4);
        let p = slab
            .bump(
                Term::int(5).into_raw_forget(),
                Term::nil().into_raw_forget(),
            )
            .expect("slab has room");
        // SAFETY: `p` is a freshly-bumped, initialized cell.
        unsafe {
            assert_eq!(crate::tagged::small_decode(p.head_word()), 5);
            assert!(!p.is_forwarded());
        }
        assert_eq!(slab.len(), 1);
    }

    #[test]
    fn slab_full_returns_none() {
        let mut slab = Slab::with_capacity(2);
        assert!(slab.bump(6, 6).is_some());
        assert!(slab.bump(6, 6).is_some());
        assert!(slab.bump(6, 6).is_none());
    }

    #[test]
    fn forwarding_mark_round_trips() {
        // A from-space cell, a to-space cell; mark the from-space cell forwarded
        // to the to-space one and recover it.
        let mut to_slab = Slab::with_capacity(2);
        let mut from_slab = Slab::with_capacity(2);
        let to = to_slab
            .bump(Term::int(99).into_raw_forget(), 6)
            .expect("room");
        let from = from_slab
            .bump(Term::int(1).into_raw_forget(), 6)
            .expect("room");
        // SAFETY: both cells are live, initialized, uniquely owned here.
        unsafe {
            assert!(!from.is_forwarded());
            from.mark_forwarded(to);
            assert!(from.is_forwarded());
            let recovered = from.forwarded_to();
            assert_eq!(recovered.addr(), to.addr());
            // The recovered pointer derefs to the to-space cell's contents.
            assert_eq!(crate::tagged::small_decode(recovered.head_word()), 99);
        }
    }

    #[test]
    fn retag_word_is_a_cons_word_addressing_the_cell() {
        let mut slab = Slab::with_capacity(2);
        let p = slab.bump(6, 6).expect("room");
        let w = p.retag_word();
        assert_eq!(w & TAG_MASK, TAG_CONS);
        // The word masks back to the cell's address.
        assert_eq!((w & !TAG_MASK) as usize, p.addr());
    }

    // -- Region (S3b component 1: moved here from `dreamvm-gc::collector`) --

    #[test]
    fn region_bumps_and_counts_across_slabs() {
        // A tiny slab forces the roll-over path; the global cell count and the
        // cross-slab `cell_at` indexing must both be correct.
        let mut region = Region::with_slab_cells(3);
        assert!(region.is_empty());
        let mut ptrs = Vec::new();
        for n in 0..7i64 {
            ptrs.push(region.bump(
                Term::int(n).into_raw_forget(),
                Term::nil().into_raw_forget(),
            ));
        }
        assert_eq!(region.len(), 7);
        assert!(!region.is_empty());
        // `cell_at` walks the slabs in order: cell `i` carries int `i`.
        for (i, p) in ptrs.iter().enumerate() {
            let at = region.cell_at(i).expect("cell within extent");
            assert_eq!(at.addr(), p.addr(), "cell_at(i) addresses the i-th bump");
            // SAFETY: a freshly-bumped, initialized cell.
            unsafe {
                assert_eq!(crate::tagged::small_decode(at.head_word()), i as i64);
            }
        }
        assert!(region.cell_at(7).is_none(), "past the bump extent is None");
        region.bulk_reclaim();
    }

    #[test]
    fn region_word_len_counts_cons_and_shallow_boxes_once() {
        let mut from = Region::new();
        from.bump(
            Term::int(1).into_raw_forget(),
            Term::nil().into_raw_forget(),
        );
        from.register_box(0x1000, 3, 0);
        from.register_box(0x2000, 5, 0);
        assert_eq!(from.len(), 1, "one cons cell in the scan extent");
        assert_eq!(from.word_len(), 10, "2 cons words + 3 + 5 box words");

        let mut live = HashSet::from([0x2000]);
        let mut to = Region::new();
        let tally = from.relocate_live_boxes_to(&mut live, &mut to);
        assert_eq!(
            tally,
            BoxWordTally {
                kept: 5,
                dropped: 3,
                kept_binary: 0
            }
        );
        assert_eq!(from.word_len(), 2, "source retains only its cons extent");
        assert_eq!(to.word_len(), 5, "live box keeps its shallow size");
    }

    #[test]
    fn binary_overhead_follows_the_surviving_box_records() {
        // The binary virtual heap is a second, independent budget: a box's
        // shallow word footprint says nothing about the payload it retains.
        let mut from = Region::new();
        from.register_box(0x1000, 8, 4_096);
        from.register_box(0x2000, 8, 1_024);
        assert_eq!(from.boxed_binary_words(), 5_120);
        assert_eq!(
            from.word_len(),
            16,
            "payload is NOT physical heap occupancy"
        );

        let mut live = HashSet::from([0x2000]);
        let mut to = Region::new();
        let tally = from.relocate_live_boxes_to(&mut live, &mut to);

        assert_eq!(
            tally,
            BoxWordTally {
                kept: 8,
                dropped: 8,
                kept_binary: 1_024
            }
        );
        assert_eq!(from.boxed_binary_words(), 0, "source releases its payload");
        assert_eq!(to.boxed_binary_words(), 1_024, "survivor carries its own");
    }

    #[test]
    fn newest_record_claims_an_allocator_reused_box_address() {
        let mut from = Region::new();
        from.register_box(0x1000, 3, 0);
        from.register_box(0x1000, 7, 0);
        let mut live = HashSet::from([0x1000]);
        let mut to = Region::new();

        let tally = from.relocate_live_boxes_to(&mut live, &mut to);

        assert_eq!(
            tally,
            BoxWordTally {
                kept: 7,
                dropped: 3,
                kept_binary: 0
            }
        );
        assert_eq!(to.word_len(), 7);
    }

    #[test]
    fn cached_len_tracks_the_per_slab_sum_across_rollovers() {
        // `len()` is an O(1) running count; prove it stays exactly equal to the
        // O(slabs) per-slab-cursor sum it replaced, across the multi-slab
        // roll-over path (tiny slabs force fresh-slab allocation every 3 cells).
        let mut region = Region::with_slab_cells(3);
        assert_eq!(region.len(), 0);
        for n in 0..20i64 {
            region.bump(
                Term::int(n).into_raw_forget(),
                Term::nil().into_raw_forget(),
            );
            // The cached count and the ground-truth sum agree after every bump,
            // including the exact roll-over boundaries (3, 6, 9, ...).
            let ground_truth: usize = region.slabs.iter().map(Slab::len).sum();
            assert_eq!(region.len(), ground_truth, "cached len == per-slab sum");
            assert_eq!(region.len(), (n + 1) as usize);
        }
        region.bulk_reclaim();
    }

    #[test]
    fn cells_yields_every_bumped_cell_in_order_across_slabs() {
        // `cells` is the O(cells) whole-extent sweep `reclaim_dead` uses in place
        // of `for i in 0..len { cell_at(i) }` (which is O(cells * slabs)). It must
        // visit EXACTLY the bumped cells, in bump order, across the slab boundary.
        let mut region = Region::with_slab_cells(3); // 7 cells => 3 slabs (3+3+1)
        let mut ptrs = Vec::new();
        for n in 0..7i64 {
            ptrs.push(region.bump(
                Term::int(n).into_raw_forget(),
                Term::nil().into_raw_forget(),
            ));
        }
        let seen: Vec<_> = region.cells().collect();
        assert_eq!(seen.len(), 7, "one iterator item per bumped cell");
        for (i, (cell, bumped)) in seen.iter().zip(ptrs.iter()).enumerate() {
            assert_eq!(
                cell.addr(),
                bumped.addr(),
                "cells()[{i}] addresses the i-th bump (bump order preserved across slabs)"
            );
            // SAFETY: a freshly-bumped, initialized cell.
            unsafe {
                assert_eq!(crate::tagged::small_decode(cell.head_word()), i as i64);
            }
        }
        // An empty region yields nothing (no slabs allocated).
        let empty = Region::new();
        assert_eq!(empty.cells().count(), 0);
        region.bulk_reclaim();
    }

    #[test]
    fn scan_cursor_tracks_cell_at_across_slab_boundaries_and_mid_scan_appends() {
        // The Cheney to-space scan derives each scanned cell through a
        // `RegionScanCursor` instead of the O(slabs) `cell_at(scan_idx)`. Pin the
        // equivalence the collector relies on: for EVERY global index the cursor
        // addresses the same cell as `cell_at`, and it stays correct when the
        // region GROWS mid-scan -- the alloc/scan chase, where `evacuate` bumps
        // interior cells into to-space, appending to the last slab and pushing
        // fresh slabs the cursor must cross INTO. Tiny slabs (3 cells) force the
        // multi-slab roll-over path with a handful of cells.
        let mut region = Region::with_slab_cells(3);
        for n in 0..4i64 {
            region.bump(
                Term::int(n).into_raw_forget(),
                Term::nil().into_raw_forget(),
            );
        }

        // Chase the frontier exactly as `cheney_collect_with_start` does: while
        // the cursor is below `len()`, cross-check it against `cell_at`, GROW the
        // region (a new cell moves the frontier and, at a boundary, pushes a fresh
        // slab under the cursor), then advance. Growth is bounded so the cursor
        // eventually catches the frontier and the loop terminates.
        let mut cursor = region.scan_cursor(0);
        let mut scan_idx = 0usize;
        let mut appended = 4i64;
        while scan_idx < region.len() {
            assert_eq!(
                cursor.cell(&region).map(ConsPtr::addr),
                region.cell_at(scan_idx).map(ConsPtr::addr),
                "cursor addresses cell_at({scan_idx}) mid-scan",
            );
            if appended < 20 {
                region.bump(
                    Term::int(appended).into_raw_forget(),
                    Term::nil().into_raw_forget(),
                );
                appended += 1;
            }
            cursor.advance(&region);
            scan_idx += 1;
        }
        // The cursor caught the frontier exactly at `len()` -- one visit per cell.
        assert_eq!(scan_idx, region.len());
        assert_eq!(
            cursor.cell(&region).map(ConsPtr::addr),
            None,
            "at the frontier the cursor yields no cell",
        );

        // A cursor seeded at a NON-zero start (the minor-GC promote case, where
        // `scan_start` skips the pre-existing old prefix) lands on exactly
        // `cell_at(start)` for every valid start, including slab boundaries.
        for start in 0..region.len() {
            assert_eq!(
                region.scan_cursor(start).cell(&region).map(ConsPtr::addr),
                region.cell_at(start).map(ConsPtr::addr),
                "scan_cursor({start}) addresses cell_at({start})",
            );
        }
        // Seeded at `len()` the cursor is already at the frontier.
        assert_eq!(
            region
                .scan_cursor(region.len())
                .cell(&region)
                .map(ConsPtr::addr),
            None,
        );

        region.bulk_reclaim();
    }

    #[test]
    fn region_bump_via_type_erased_ptr_round_trips() {
        // The S3b `cons_alloc` seam: `region_bump` derefs the type-erased
        // `*mut ()` arena pointer and bumps it, exactly as the flip's cons path
        // will. A boxed `Region` (the slot-stable S3a' shape) is the live owner.
        let mut region = Box::new(Region::new());
        let arena: *mut () = (&raw mut *region) as *mut ();
        // SAFETY: `arena` addresses the live boxed `Region`; this thread holds
        // the only borrow.
        let p = unsafe {
            region_bump(
                arena,
                Term::int(42).into_raw_forget(),
                Term::nil().into_raw_forget(),
            )
        };
        // SAFETY: freshly-bumped, initialized cell.
        unsafe {
            assert_eq!(crate::tagged::small_decode(p.head_word()), 42);
        }
        assert_eq!(region.len(), 1);
        // The empty-query deref side agrees the region is now non-empty.
        assert!(!region_is_empty_via_ptr(arena));
        region.bulk_reclaim();
    }

    #[test]
    fn region_is_empty_via_ptr_reads_a_fresh_region_empty() {
        let mut region = Box::new(Region::new());
        let arena: *mut () = (&raw mut *region) as *mut ();
        assert!(region_is_empty_via_ptr(arena));
        region.bulk_reclaim();
    }

    // -- visit_boxed_interior_slots (C1.5: the boxed-interior trace primitive) --
    //
    // These exercise the primitive directly (no Cheney scan): does it hand the
    // collector each interior `Term` slot as a `&mut Term`, and does a rewrite
    // through that slot stick? The full evacuate-and-rewrite integration is in
    // `dreamvm-gc::collector` (which owns `Region` + the scan); here we prove the
    // seam.

    /// A boxed word for the test: a `0b000`-tagged pointer to `boxed`. The caller
    /// keeps the owning `Term` alive for the borrow.
    fn boxed_word_of(t: &Term) -> u64 {
        slot_word(t)
    }

    #[test]
    fn visits_every_tuple_element_slot() {
        // {1, 2, 3}: three interior immediate slots; the visitor sees all three.
        let t = Term::tuple(vec![Term::int(1), Term::int(2), Term::int(3)]);
        let w = boxed_word_of(&t);
        let mut seen: Vec<i64> = Vec::new();
        // SAFETY: `w` is a live boxed word uniquely borrowed via `&t` for the
        // call; no other handle exists.
        unsafe {
            visit_boxed_interior_slots(w, &mut |slot| {
                seen.push(slot.as_int().expect("immediate int element"));
            });
        }
        assert_eq!(seen, vec![1, 2, 3]);
    }

    #[test]
    fn rewrites_a_tuple_interior_slot_in_place() {
        // The collector's contract: read the slot's word, compute a new word,
        // `rewrite_slot`. Here we just overwrite each element with its successor
        // and confirm the box now holds the rewritten values (the box itself is
        // never moved -- its word is the same before and after).
        let t = Term::tuple(vec![Term::int(10), Term::int(20)]);
        let w_before = boxed_word_of(&t);
        // SAFETY: `w_before` is a live boxed word; `&mut t` is the unique owner.
        unsafe {
            visit_boxed_interior_slots(w_before, &mut |slot| {
                let v = slot.as_int().expect("int");
                rewrite_slot(slot, slot_word(&Term::int(v + 1)));
            });
        }
        let w_after = boxed_word_of(&t);
        assert_eq!(w_before, w_after, "the box's address (word) is unchanged");
        let elems = t.as_tuple().expect("tuple");
        assert_eq!(elems[0].as_int(), Some(11));
        assert_eq!(elems[1].as_int(), Some(21));
    }

    #[test]
    fn visits_sorted_map_keys_and_values() {
        // #{1 => 10, 2 => 20}: a small (SortedMap) map. The visitor sees keys
        // AND values, in key-then-value order per entry.
        let m = Term::map_from_pairs(vec![
            (Term::int(1), Term::int(10)),
            (Term::int(2), Term::int(20)),
        ]);
        let w = boxed_word_of(&m);
        let mut seen: Vec<i64> = Vec::new();
        // SAFETY: live boxed word, unique borrow via `&m`.
        unsafe {
            visit_boxed_interior_slots(w, &mut |slot| {
                seen.push(slot.as_int().expect("int key/value"));
            });
        }
        assert_eq!(seen, vec![1, 10, 2, 20]);
    }

    #[test]
    fn visits_fun_env_slots() {
        // A FunClosure whose captured env is [7, 8]; the visitor sees both.
        let closure = crate::FunClosure {
            module: crate::AtomIndex::pack("m".parse().expect("atom"), 0, 0),
            function: crate::AtomIndex::pack("f".parse().expect("atom"), 0, 0),
            arity: 0,
            fun_label: 0,
            env: vec![Term::int(7), Term::int(8)],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: crate::FunKind::Local,
            creator: None,
        };
        let f = Term::fun(closure);
        let w = boxed_word_of(&f);
        let mut seen: Vec<i64> = Vec::new();
        // SAFETY: live boxed word, unique borrow via `&f`.
        unsafe {
            visit_boxed_interior_slots(w, &mut |slot| {
                seen.push(slot.as_int().expect("int env var"));
            });
        }
        assert_eq!(seen, vec![7, 8]);
    }

    #[test]
    fn hamt_map_arm_never_calls_visit() {
        // A HamtMap (> 32 entries forces the HAMT representation). The off-heap
        // decision (design section 9.9.2) means its interiors are never
        // arena-resident, so the arm is a NO-OP -- decisively, it never calls
        // `visit` (which would rewrite a structurally-shared node, aliasing every
        // clone). We assert zero visits.
        let pairs: Vec<(Term, Term)> = (0..40i64)
            .map(|n| (Term::int(n), Term::int(n * 10)))
            .collect();
        let m = Term::map_from_pairs(pairs);
        // Confirm it really is a HamtMap (the > 32 promotion fired).
        assert!(
            matches!(m.view(), ReprView::HamtMap(_)),
            "a 40-entry map promotes to the HAMT representation"
        );
        let w = boxed_word_of(&m);
        let mut visit_count = 0usize;
        // SAFETY: live boxed word, unique borrow via `&m`.
        unsafe {
            visit_boxed_interior_slots(w, &mut |_slot| {
                visit_count += 1;
            });
        }
        assert_eq!(
            visit_count, 0,
            "the HamtMap arm must never call visit (off-heap interiors, section 9.9.2)"
        );
        // The map is value-identical (untouched) and a clone still shares.
        let cloned = m.clone();
        assert_eq!(m, cloned);
    }

    #[test]
    fn non_term_bearing_boxed_visits_nothing() {
        // A binary carries no interior `Term`; the visitor is never called.
        let b = Term::binary(vec![1, 2, 3]);
        let w = boxed_word_of(&b);
        let mut visit_count = 0usize;
        // SAFETY: live boxed word, unique borrow via `&b`.
        unsafe {
            visit_boxed_interior_slots(w, &mut |_slot| visit_count += 1);
        }
        assert_eq!(visit_count, 0);
    }
}
