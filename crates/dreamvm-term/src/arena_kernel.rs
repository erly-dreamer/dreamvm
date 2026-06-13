//! C4 copying-collector S2 -- the cons raw-pointer primitives the Cheney kernel
//! is built on. UNSAFE, behind the `unsafe-arena` feature, NOT wired to the live
//! GC (that is S3's ownership flip).
//!
//! # What this is
//!
//! The third audited `#[allow(unsafe_code)]` module in `dreamvm-term` (after
//! `tagged` and `cons_pool`), compiled only under `unsafe-arena`. It exposes the
//! minimum raw-cons surface the copying collector in `dreamvm-gc` needs to build
//! `Region` / `evacuate` / the two-cursor Cheney scan / `bulk_reclaim`:
//!
//! - [`ConsWord`] -- a classified view of a `Term`'s raw word: is it a cons
//!   pointer, and if so what is its [`ConsPtr`]?
//! - [`ConsPtr`] -- a provenance-carrying wrapper over a `*mut ConsCell`, with
//!   head/tail read/write, the [`TAG_MOVED`] forwarding-mark read/write, and the
//!   re-tag-into-a-`Term`-word operation. The provenance discipline of `tagged.rs`
//!   (expose at allocation, recover with `with_exposed_provenance_mut`, NEVER
//!   bit-copy a tagged word across a relocation) is preserved exactly.
//! - [`Slab`] -- a fixed-size, region-private backing store the collector
//!   bump-allocates to-space cells out of and discards wholesale on
//!   `bulk_reclaim`.
//!
//! # Why these primitives live HERE, not in `dreamvm-gc`
//!
//! The forwarding mark reuses a *reserved primary tag* ([`TAG_MOVED`] = `0b111`)
//! in the from-space cell's `head` word, and the re-tag synthesises a `0b001`
//! cons word from a fresh to-space pointer -- both are operations on the cons
//! *representation*, which is owned exclusively by this crate (`tagged.rs`). The
//! provenance round-trip (`expose_provenance` at the to-space slab, recover via
//! `with_exposed_provenance_mut`) is the identical idiom `cons_alloc` /
//! `cons_ptr` already use; co-locating the S2 primitives with that idiom keeps
//! the provenance discipline in ONE place and lets the `dreamvm-gc` collector be
//! a safe orchestration layer over a typed facade (no raw `*mut ConsCell` or
//! int-to-ptr casts leak above this module). Design section 4.1: "the slab pool
//! already owns the slab allocation + provenance machinery; the collector
//! extends it."
//!
//! # The forwarding-mark discipline (design section 2.3)
//!
//! `evacuate` copies the 16-byte cell to to-space, then overwrites the
//! *from-space* cell's `head` word with a [`TAG_MOVED`]-tagged sentinel and its
//! `tail` word with the *exposed* to-space address. A second visit to the same
//! from-space cell reads the mark and recovers the forwarding pointer from the
//! `tail` word -- this is how sharing and cycles copy each cell exactly once. The
//! mark lives only between a cell's evacuation and from-space's bulk discard; it
//! is never observable outside a GC pass (`tagged::classify` panics on it).
//!
//! # Provenance (the load-bearing correctness point)
//!
//! NEVER bit-copy a tagged cons `u64` across a relocation. [`Slab::bump`] exposes
//! the to-space cell's provenance once; [`ConsPtr::retag_word`] synthesises the
//! to-space `Term` word from `to_ptr.expose_provenance() | TAG_CONS`; recovery is
//! always `with_exposed_provenance_mut`. A from-space word's provenance is
//! from-space's and must not address a to-space cell. `cargo +nightly miri test
//! -p dreamvm-gc` (and this module's own tests) validate no provenance violation,
//! no UAF, no double-evacuate.

use crate::tagged::{ConsCell, TAG_CONS, TAG_MASK};
use crate::term::Term;

/// `0b111` -- the GC's internal "this cell has been moved" forwarding mark, one
/// of the reserved primary tags (`tagged.rs` reserves `0b011`/`0b100`/`0b101`/
/// `0b111`). Written into a from-space cell's `head` word after evacuation; the
/// forwarding pointer rides in the `tail` word. Never observable outside a GC
/// pass -- `tagged::classify` panics on it (resilience.md: a corrupted
/// discriminant is a DREAM bug, panic-worthy).
pub const TAG_MOVED: u64 = 0b111;

/// A classified view of a `Term`'s raw word, for the collector's evacuate-and-
/// rewrite step. Only the cons case carries a relocatable pointer; everything
/// else (immediates, boxed payloads) is left untouched by the cons trace (boxed
/// payloads are *scanned* for interior cons by the collector, but are not
/// themselves moved -- design section 4.4).
#[derive(Debug, Clone, Copy)]
pub enum ConsWord {
    /// A `0b001` cons pointer into some heap -- the only relocatable shape.
    Cons(ConsPtr),
    /// Any non-cons word (immediate, nil, non_value, or a `0b000` boxed
    /// pointer). The collector does not relocate these.
    Other,
}

/// Classify a raw `Term` word for the cons trace. SAFE: pure bit inspection; the
/// returned [`ConsPtr`] is a thin pointer wrapper whose *deref* is the unsafe
/// operation, contracted on each method. The collector passes words it reads
/// from cells / slots; the word<->Term boundary stays inside this crate.
#[inline]
pub fn classify_word(w: u64) -> ConsWord {
    if w & TAG_MASK == TAG_CONS {
        // SAFETY: the word is `0b001`-tagged, so masking off the tag and
        // recovering via exposed provenance yields the live cons pointer
        // (identical to `tagged::cons_ptr`). The pointer's *use* is contracted
        // on `ConsPtr`'s methods, not here.
        ConsWord::Cons(ConsPtr::from_cons_word(w))
    } else {
        ConsWord::Other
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
/// arena-resident storage (and the S2 tests' from-space graph builder).
#[inline]
pub fn into_word(t: Term) -> u64 {
    t.into_raw_forget()
}

/// Wrap a raw word as a `Term`, taking ownership of whatever it addresses. The
/// inverse of [`into_word`]; the caller becomes responsible for the word's
/// payload (must `forget` it if the real owner is an arena cell). The collector
/// (and S2 tests) use this to project a relocated word as a `Term` for the
/// public `view()` / `as_cons()` reads.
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
/// `ptr::write` (not assignment) is load-bearing: an assignment Drops the old
/// value. This is the in-place root-rewrite the Cheney scan performs after
/// evacuating a slot's cell (design section 2.1, 2.3).
#[inline]
pub fn rewrite_slot(slot: &mut Term, new_word: u64) {
    let dst: *mut Term = slot;
    // SAFETY: `dst` is a valid, aligned, unique `&mut Term`; `ptr::write` stores
    // a fresh `Term` over it without reading/dropping the old value.
    unsafe {
        dst.write(Term::from_raw_word(new_word));
    }
}

/// A provenance-carrying handle to a 16-byte [`ConsCell`], the unit the copying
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
        // PTR_MASK is `!TAG_MASK`; recover via exposed provenance (NO int-to-ptr
        // cast). This mirrors `tagged::cons_ptr` exactly.
        let addr = (w & !TAG_MASK) as usize;
        ConsPtr {
            ptr: core::ptr::with_exposed_provenance_mut(addr),
        }
    }

    /// The cell's `head` word, by copy. Does NOT take ownership of any payload
    /// the word points at (the collector reads it to classify, then either
    /// rewrites it in to-space or follows it).
    ///
    /// # Safety
    /// `self` points at a live, initialized [`ConsCell`] (a from-space cell not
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
    /// to-space cell, never the last owner of a boxed payload (design section
    /// 2.3: cons cells do not own their boxed heads; the boxed generational
    /// `Vec` does). Using `ptr::write` (not assignment) is load-bearing: an
    /// assignment would Drop the old `head`, double-freeing the just-relocated
    /// cell.
    ///
    /// # Safety
    /// `self` points at a live, initialized [`ConsCell`] uniquely accessible to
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
    /// `self` points at a live, initialized from-space [`ConsCell`].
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
    /// `self` points at a from-space [`ConsCell`] for which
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
    /// `self` is a live from-space [`ConsCell`] whose 16 bytes have already been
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
    /// exposing its provenance and OR-ing in [`TAG_CONS`] -- the identical idiom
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
    ///   dead words. A dead cons cell owns nothing: its head/tail's real owners
    ///   are reached-or-not by the trace independently (design section 2.3).
    /// - A TO-space slab's live cells are owned by the live heap at S3, so this
    ///   `Drop` does not run while they are live; in S2 (isolated) the test owns
    ///   the whole region and drops it only after asserting.
    ///
    /// So we free the raw backing buffer directly (`dealloc`) rather than
    /// reconstituting a `Box<[ConsCell]>` (whose drop would run each cell's field
    /// drops). `bump`'s unbumped placeholder cells hold inert nil words; the
    /// bumped cells hold collector-accounted words. Either way, no `Term::Drop`.
    fn drop(&mut self) {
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
// Region -- the bump arena (C4 S3b component 1: moved DOWN from `dreamvm-gc`)
// ---------------------------------------------------------------------------

/// Cons cells per [`Region`] slab. Matches the `cons_pool` slab granularity
/// (4096 cells = 64 KiB): one allocation amortised across many cells, and the
/// region rolls to a fresh slab when one fills.
const REGION_SLAB_CELLS: usize = 4096;

/// A from-space or to-space arena: a growable sequence of bump-allocated
/// [`Slab`]s holding cons cells. A `Region` is process-local and torn down
/// stop-the-world, so no cross-thread machinery is needed -- the simpler
/// bump-and-discard is exactly the from-space-discard the Cheney scan wants
/// (design section 6: the collector reclaims regions wholesale, vs the
/// `cons_pool`'s per-cell free-list).
///
/// As to-space, the collector's `evacuate` bumps cells into it. As from-space,
/// it owns the cells the trace relocates *out of* and is discarded by
/// [`bulk_reclaim`](Region::bulk_reclaim).
///
/// # Why this type lives in `dreamvm-term`, not `dreamvm-gc` (S3b component 1)
///
/// `Region` is only a `Vec<Slab>` + a `usize`, and [`Slab`] / [`ConsPtr`]
/// already live here at layer 4. The S3b flip teaches `cons_alloc`
/// (`tagged.rs`, layer 4) to bump the running process's `Region` for every
/// in-slot cons allocation; `cons_alloc` cannot name a layer-6 type, so
/// `Region` must live at layer 4 (the layer DAG forbids `dreamvm-term ->
/// dreamvm-gc`). The Cheney *scan* (`evacuate` / `cheney_collect`) stays in
/// `dreamvm-gc::collector` operating on this relocated type -- "pool = how
/// slabs are allocated; collector = when cells are reclaimed", now a layer
/// boundary (design section 6, 9.2).
pub struct Region {
    /// The slabs, in allocation order. `slabs[i]`'s cells precede `slabs[i+1]`'s
    /// in the global cell index, so the Cheney scan walks them in order.
    slabs: Vec<Slab>,
    /// Per-slab capacity (cells). Constant for the region's life.
    slab_cells: usize,
}

impl Region {
    /// A fresh, empty region with the default slab granularity.
    pub fn new() -> Region {
        Region {
            slabs: Vec::new(),
            slab_cells: REGION_SLAB_CELLS,
        }
    }

    /// A fresh region with an explicit slab size -- for tests that want to force
    /// the multi-slab roll-over path with a handful of cells.
    pub fn with_slab_cells(slab_cells: usize) -> Region {
        assert!(slab_cells > 0, "a region slab must hold at least one cell");
        Region {
            slabs: Vec::new(),
            slab_cells,
        }
    }

    /// Total cons cells handed out across all slabs (the global bump extent).
    pub fn len(&self) -> usize {
        self.slabs.iter().map(Slab::len).sum()
    }

    /// Whether the region has handed out no cells.
    pub fn is_empty(&self) -> bool {
        self.slabs.iter().all(Slab::is_empty)
    }

    /// Bump-allocate one cell carrying `head_word`/`tail_word`, rolling to a
    /// fresh slab when the current one is full. Returns a [`ConsPtr`] to the
    /// newly-written cell.
    pub fn bump(&mut self, head_word: u64, tail_word: u64) -> ConsPtr {
        if let Some(last) = self.slabs.last_mut()
            && let Some(p) = last.bump(head_word, tail_word)
        {
            return p;
        }
        // No slab, or the last one is full: allocate a fresh slab and bump it.
        let mut slab = Slab::with_capacity(self.slab_cells);
        let p = slab
            .bump(head_word, tail_word)
            .expect("a fresh slab always has room for the first cell");
        self.slabs.push(slab);
        p
    }

    /// The cell at global index `idx` (across slabs in order), or `None` past the
    /// bump extent. The Cheney scan walks `[0, alloc)` through this.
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

    /// Discard from-space wholesale: drop every slab, freeing all cells'
    /// backing memory in bulk (design section 2.2 step 6). Dead cells -- never
    /// visited by the trace -- cost zero per-cell work; the forwarding shadows
    /// of live cells (now copied to to-space) are discarded with them.
    ///
    /// This consumes the region. After it, no `ConsPtr` into this from-space is
    /// valid -- which is sound because the Cheney scan has already rewritten
    /// every live reference to point into to-space.
    pub fn bulk_reclaim(self) {
        // Dropping `self` drops each `Slab`, whose `Drop` frees the backing
        // allocation as raw memory (no per-cell `Term::Drop` -- the words are
        // forwarding marks or dead words the collector has accounted; design
        // section 2.3). Explicit for intent.
        drop(self);
    }
}

impl Default for Region {
    fn default() -> Region {
        Region::new()
    }
}

/// Bump one cons cell carrying `head_word`/`tail_word` into the `Region` the
/// type-erased `current_arena` pointer addresses, returning the freshly-written
/// [`ConsPtr`]. The S3b flip's `cons_alloc` calls this for every in-slot cons
/// allocation: the deref of the opaque `current_arena` pointer (installed by
/// `ProcessHeap::young_region_ptr` -> `set_current_arena`) lives HERE, in the
/// crate that owns `Region`, so `tagged.rs` never names a layer-6 type and the
/// raw cast stays inside this audited module (design section 9.2).
///
/// # Safety
///
/// `arena` MUST be a live `*mut Region` minted by
/// `ProcessHeap::young_region_ptr` for a `ProcessHeap` that is still alive. The
/// boxed `Region` pointee is move-stable across a `Process` relocation (S3a',
/// section 8.1 option B), so a pointer captured at context-IN stays valid for
/// the whole slot even across a mid-slot `ProcessTable` rehash. The running
/// scheduler thread holds the only `&mut` to that process this slot
/// (`ProcessHeap` is `Send + !Sync`), so the `&mut Region` taken here does not
/// alias a live borrow.
#[inline]
pub unsafe fn region_bump(arena: *mut (), head_word: u64, tail_word: u64) -> ConsPtr {
    debug_assert!(!arena.is_null(), "region_bump on a null arena pointer");
    // SAFETY: by the contract `arena` addresses a live, move-stable boxed
    // `Region` and the caller (the running scheduler thread) holds the only
    // `&mut` to the owning process, so this exclusive borrow does not alias.
    let region: &mut Region = unsafe { &mut *(arena as *mut Region) };
    region.bump(head_word, tail_word)
}

/// Recover a `&Region` from the type-erased `*mut ()` the scheduler arena seam
/// installs (`ProcessHeap::young_region_ptr` -> `set_current_arena`), and report
/// whether it has handed out no cells.
///
/// This is the deref side of the arena seam (C4 S3a' / S3b): it lives in the
/// crate that owns `Region` (S3b component 1 moved `Region` here from
/// `dreamvm-gc`), so the `current_arena` pointer's concrete type is re-derived
/// at the same home as the `region_bump` allocation side.
///
/// At S3a' it backs the slot-stable-arena precondition test
/// (`dreamvm-process::boxed_young_region_survives_table_rehash`): after a
/// `ProcessTable` rehash, the installed pointer must still deref to the live
/// (empty) boxed `Region`.
///
/// # Safety / contract
///
/// `ptr` MUST be a pointer returned by `ProcessHeap::young_region_ptr` for a
/// `ProcessHeap` that is still alive (the boxed `Region` has not been dropped).
/// The boxed `Region`'s heap address is stable across a `Process` move, so a
/// pointer captured before a table rehash is still valid after it -- which is
/// the property this function exists to check. The caller holds the only `&mut`
/// to that process this slot (`ProcessHeap` is `Send + !Sync`), so the shared
/// borrow taken here does not alias a live `&mut Region`.
pub fn region_is_empty_via_ptr(ptr: *mut ()) -> bool {
    assert!(!ptr.is_null(), "arena pointer must be non-null");
    // SAFETY: by the contract `ptr` addresses a live, boxed `Region` minted by
    // `ProcessHeap::young_region_ptr`; the boxed allocation is move-stable, so
    // the pointer is valid here. We take a shared borrow for a read-only query
    // and do not retain it past the call.
    let region: &Region = unsafe { &*(ptr as *const Region) };
    region.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_distinguishes_cons_from_other() {
        let list = Term::cons(Term::int(1), Term::nil());
        assert!(matches!(classify_word(slot_word(&list)), ConsWord::Cons(_)));
        assert!(matches!(
            classify_word(slot_word(&Term::int(7))),
            ConsWord::Other
        ));
        assert!(matches!(
            classify_word(slot_word(&Term::nil())),
            ConsWord::Other
        ));
        assert!(matches!(
            classify_word(slot_word(&Term::tuple(vec![Term::int(1)]))),
            ConsWord::Other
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
}
