//! C4 copying-collector S2 -- the isolated Cheney copying kernel.
//!
//! UNSAFE (behind `unsafe-arena`), Miri-gated, ISOLATED: this module builds the
//! reachability-tracing copying collector's core -- [`Region`], [`evacuate`],
//! the two-cursor [`cheney_collect`] scan, and [`Region::bulk_reclaim`] -- and
//! tests it standalone against hand-built cons graphs. It is **NOT yet called by
//! the live GC**; the ownership flip (cons `Drop` no-op, cons `Clone` word copy,
//! `gc_minor`/`gc_major` routed through this scan) is the S3 chunk. See
//! `docs/design/c4-copying-collector.md` (sections 2, 4, 8 -- step S2).
//!
//! # The algorithm (design section 2.2, mirroring OTP `do_minor`)
//!
//! A copying collector relocates the *live* cons cells reachable from a small
//! rootset into a fresh to-space, forwarding each pointer as it goes; dead cells
//! are never visited and their memory is reclaimed in bulk when from-space is
//! discarded. The two-cursor Cheney invariant over to-space:
//!
//! ```text
//!   [base, scan)   fully processed (cells whose head/tail are rewritten)
//!   [scan, alloc)  copied-but-unscanned (live, but interior pointers stale)
//!   [alloc, end)   free
//! ```
//!
//! 1. **Evacuate roots.** For each root slot holding a cons pointer into
//!    from-space, [`evacuate`] it (copy to to-space, leave a forwarding mark in
//!    from-space) and rewrite the slot with the re-tagged to-space word.
//! 2. **Scan to-space.** While `scan < alloc`: read the cell at `scan`; for its
//!    `head` and `tail` words, evacuate-and-rewrite the same way; advance
//!    `scan`. This discovers the transitive cons closure, copying each cell
//!    exactly once (the forwarding mark dedups shared / cyclic substructure).
//! 3. **Reclaim from-space** wholesale (`bulk_reclaim`): drop its slabs. Dead
//!    cells cost zero per-cell work.
//!
//! # The forwarding-mark dedup (the load-bearing correctness property)
//!
//! A cell reached twice -- shared sub-spines, `[X | X]`, cycles -- is copied
//! ONCE. The first [`evacuate`] copies it and writes a `TAG_MOVED` mark into the
//! from-space cell; every later [`evacuate`] of the same from-space cell reads
//! the mark and returns the stored forwarding pointer. This is the property the
//! structural-`=:=` model never had to get right (it never moved anything); it
//! is the Miri- and unit-tested invariant this kernel exists to establish.
//!
//! # Boxed payloads are NOT moved (design section 4.4)
//!
//! This kernel relocates cons cells only. A `head` word that is a `0b000` boxed
//! pointer is left as-is (the collector would, at S3, *scan through* a boxed
//! tuple to find interior cons cells, but never relocate the box). In the S2
//! isolated kernel the cons trace simply ignores non-cons words -- it copies the
//! cons spine and leaves immediates / boxed words byte-identical, which is
//! exactly what the live collector must do for a list whose elements are ints or
//! boxed terms.

use dreamvm_term::Term;
use dreamvm_term::arena_kernel::{ConsPtr, ConsWord, Slab, classify_word, rewrite_slot, slot_word};

/// Cons cells per to-space slab. Matches the `cons_pool` slab granularity
/// (4096 cells = 64 KiB): one allocation amortised across many cells, and the
/// Region rolls to a fresh slab when one fills.
const REGION_SLAB_CELLS: usize = 4096;

/// A from-space or to-space arena: a growable sequence of bump-allocated
/// [`Slab`]s holding cons cells. A `Region` is process-local and torn down
/// stop-the-world, so no cross-thread machinery is needed -- the simpler
/// bump-and-discard is exactly the from-space-discard the Cheney scan wants
/// (design section 6: the collector reclaims regions wholesale, vs the
/// `cons_pool`'s per-cell free-list).
///
/// As to-space, [`evacuate`] bumps cells into it. As from-space, it owns the
/// cells the trace relocates *out of* and is discarded by [`bulk_reclaim`].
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
    /// newly-written to-space cell.
    fn bump(&mut self, head_word: u64, tail_word: u64) -> ConsPtr {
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
    fn cell_at(&self, idx: usize) -> Option<ConsPtr> {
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

/// Recover a `&Region` from the type-erased `*mut ()` the scheduler arena seam
/// installs (`ProcessHeap::young_region_ptr` -> `set_current_arena`), and report
/// whether it has handed out no cells.
///
/// This is the deref side of the arena seam (C4 S3a' / S3b): `dreamvm-term`
/// (layer 4) cannot name `Region` (layer 6), so the installed `current_arena`
/// pointer is opaque there; the concrete type is re-derived HERE, in the crate
/// that owns `Region`, exactly as the design section 5 specifies ("the deref
/// lives in `dreamvm-gc` which can name `Region`"). The S3b flip's
/// `cons_alloc`-consults-`current_arena` path will recover the `Region` the same
/// way to bump it.
///
/// At S3a' it backs the slot-stable-arena precondition test
/// (`boxed_young_region_survives_table_rehash`): after a `ProcessTable` rehash,
/// the installed pointer must still deref to the live (empty) boxed `Region`.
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
#[cfg(feature = "unsafe-arena")]
pub fn region_is_empty_via_ptr(ptr: *mut ()) -> bool {
    assert!(!ptr.is_null(), "arena pointer must be non-null");
    // SAFETY: by the contract `ptr` addresses a live, boxed `Region` minted by
    // `ProcessHeap::young_region_ptr`; the boxed allocation is move-stable, so
    // the pointer is valid here. We take a shared borrow for a read-only query
    // and do not retain it past the call.
    let region: &Region = unsafe { &*(ptr as *const Region) };
    region.is_empty()
}

/// Relocate one from-space cons cell into `to_space`, returning the to-space
/// [`ConsPtr`]. The `MOVE_CONS` analogue (design section 2.2 step 4):
///
/// - If `from` already carries a forwarding mark (copied earlier this cycle),
///   return the stored forwarding pointer -- this is the copy-once / dedup
///   property for shared and cyclic substructure.
/// - Else: bump a cell in `to_space`, copy the 16-byte head/tail *words* into
///   it, write the `TAG_MOVED` forwarding mark + the to-space address into the
///   from-space cell, and return the to-space pointer.
///
/// The head/tail words are moved through as raw words; their interior cons
/// pointers (if any) are still from-space addresses at this point and are fixed
/// up later when the Cheney scan reaches this to-space cell.
pub fn evacuate(from: ConsPtr, to_space: &mut Region) -> ConsPtr {
    // SAFETY: `from` is a live from-space cons cell (the caller -- a root slot or
    // a scan-cursor word classified `ConsWord::Cons` -- guarantees it). Reading
    // the forwarding state and the head/tail words does not move out.
    unsafe {
        if from.is_forwarded() {
            return from.forwarded_to();
        }
        let head_word = from.head_word();
        let tail_word = from.tail_word();
        let to = to_space.bump(head_word, tail_word);
        // Mark the from-space cell forwarded to `to`; a second visit short-
        // circuits above. This is the dedup that makes shared/cyclic graphs copy
        // each cell exactly once.
        from.mark_forwarded(to);
        to
    }
}

/// Evacuate the cons pointer in `word` (if it is one) into `to_space`, returning
/// the rewritten word (the re-tagged to-space cons word, or `word` unchanged for
/// a non-cons word). The unit shared by root evacuation and the Cheney scan's
/// head/tail fixup.
fn evacuate_word(word: u64, to_space: &mut Region) -> u64 {
    match classify_word(word) {
        ConsWord::Cons(from) => {
            let to = evacuate(from, to_space);
            to.retag_word()
        }
        ConsWord::Other => word,
    }
}

/// Run a full Cheney scan: evacuate every root into `to_space`, rewriting each
/// root slot in place, then scan to-space to evacuate the transitive cons
/// closure. After it returns, every live cons cell reachable from `roots` lives
/// in `to_space` and every root (and every interior head/tail) points into
/// to-space; the caller [`bulk_reclaim`](Region::bulk_reclaim)s from-space.
///
/// `roots` are `&mut Term` slots (the [`Rootset`](crate::Rootset) shape): the
/// collector rewrites each with the relocated to-space word. A root that is not
/// a cons pointer (immediate, boxed) is left untouched.
pub fn cheney_collect<'a>(roots: impl IntoIterator<Item = &'a mut Term>, to_space: &mut Region) {
    // (1) Evacuate roots, rewriting each slot in place.
    for slot in roots {
        let new_word = evacuate_word(slot_word(slot), to_space);
        rewrite_slot(slot, new_word);
    }

    // (2) Scan to-space. The bump cursor (`to_space.len()`) is the `alloc`
    // cursor; it GROWS as the scan evacuates interior cells, so we re-read it
    // each iteration -- the classic Cheney loop that terminates when `scan`
    // catches `alloc`.
    let mut scan = 0usize;
    while scan < to_space.len() {
        let cell = to_space
            .cell_at(scan)
            .expect("scan < alloc, so the cell is within the bump extent");
        // SAFETY: `cell` is a live to-space cell (within [0, alloc)); reading its
        // head/tail words does not move out.
        let (head_word, tail_word) = unsafe { (cell.head_word(), cell.tail_word()) };

        let new_head = evacuate_word(head_word, to_space);
        let new_tail = evacuate_word(tail_word, to_space);

        // Re-fetch the cell pointer: `evacuate_word` may have bumped `to_space`
        // (growing its slab `Vec`), but slab backing allocations never move (each
        // is a separate `Box`), so the pointer stays valid. Re-fetching keeps the
        // borrow discipline clean rather than holding `cell` across the &mut
        // borrow of `to_space`.
        let cell = to_space
            .cell_at(scan)
            .expect("the cell at `scan` is still within the bump extent");
        // SAFETY: `cell` is the same live to-space cell; rewrite its head/tail
        // words in place with the relocated pointers (raw-word writes, no Drop).
        unsafe {
            cell.set_head_word(new_head);
            cell.set_tail_word(new_tail);
        }
        scan += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::arena_kernel::{from_word, into_word, slot_word};
    use dreamvm_term::{ReprView, Term};

    // The S2 kernel is tested in isolation against hand-built cons graphs the
    // collector owns end-to-end. From-space cells are built directly in a
    // `Region` (NOT via `Term::cons`, which routes through the thread pool), so
    // every word and every cell is under test control. The collector's
    // word<->Term boundary primitives (`into_word`, `from_word`, `slot_word`) are
    // the only `Term`-internals seam these tests need -- the same seam the live
    // collector uses at S3.

    /// Wrap a relocated word as a root `Term`. The word addresses an arena cell;
    /// `from_word` is unsafe because the caller must ensure single ownership --
    /// here we always `forget` the root before reclaim, so the arena (not the
    /// `Term`) frees the cell.
    fn root_of(word: u64) -> Term {
        // SAFETY: `word` is a re-tagged arena cons word (or an immediate), a
        // valid `Term` encoding per `from_word`'s contract.
        unsafe { from_word(word) }
    }

    /// Build a proper list `[vals[0], vals[1], ...]` as cons cells in `region`,
    /// returning the head cell's tagged word. Built tail-first so each tail word
    /// is already a valid cons/nil word.
    fn build_from_list(vals: &[i64], region: &mut Region) -> u64 {
        let mut tail_word = into_word(Term::nil()); // immediate nil
        for &v in vals.iter().rev() {
            let head_word = into_word(Term::int(v)); // immediate small int
            let cell = region.bump(head_word, tail_word);
            tail_word = cell.retag_word();
        }
        tail_word
    }

    /// Walk a relocated list via the public `Term` view and collect its ints.
    fn collect_ints(list_word: u64) -> Vec<i64> {
        let term = root_of(list_word);
        let mut out = Vec::new();
        let mut cur = &term;
        while let ReprView::Cons(h, t) = cur.view() {
            out.push(h.as_int().expect("int head"));
            cur = t;
        }
        std::mem::forget(term); // the arena owns the cells, not this transient Term
        out
    }

    #[test]
    fn proper_list_copies_intact() {
        let mut from = Region::new();
        let mut to = Region::new();
        let mut root = root_of(build_from_list(&[1, 2, 3, 4, 5], &mut from));

        cheney_collect([&mut root], &mut to);

        // The root now points into to-space; the list is intact and in order.
        assert_eq!(collect_ints(slot_word(&root)), vec![1, 2, 3, 4, 5]);
        // Every live cell was copied: 5 cells.
        assert_eq!(to.len(), 5);

        std::mem::forget(root); // to-space owns the cells, not `root`
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn improper_list_copies_intact() {
        // [1, 2 | 99] -- a non-nil tail (improper list). The terminal 99 is an
        // immediate int word in the last cell's `tail`.
        let mut from = Region::new();
        let mut to = Region::new();
        let last_tail = into_word(Term::int(99));
        let c2 = from.bump(into_word(Term::int(2)), last_tail);
        let c1 = from.bump(into_word(Term::int(1)), c2.retag_word());
        let mut root = root_of(c1.retag_word());

        cheney_collect([&mut root], &mut to);

        // Walk: 1, then 2, then an improper tail of 99.
        let term = root_of(slot_word(&root));
        let (h0, t0) = term.as_cons().expect("cons");
        assert_eq!(h0.as_int(), Some(1));
        let (h1, t1) = t0.as_cons().expect("cons");
        assert_eq!(h1.as_int(), Some(2));
        assert_eq!(t1.as_int(), Some(99)); // improper terminal
        std::mem::forget(term);
        assert_eq!(to.len(), 2);

        std::mem::forget(root);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn shared_sub_spine_copies_once() {
        // The load-bearing property: a sub-spine reachable from TWO roots is
        // copied exactly once; both roots end up pointing at the SAME to-space
        // cell (forwarding-mark dedup).
        //
        // Shared tail S = [9, 8]; two lists A = [1 | S] and B = [2 | S] sharing
        // S's head cell.
        let mut from = Region::new();
        let mut to = Region::new();

        let s_tail = from.bump(into_word(Term::int(8)), into_word(Term::nil()));
        let s_head = from.bump(into_word(Term::int(9)), s_tail.retag_word());
        let s_word = s_head.retag_word();

        // A and B both have the SAME s_head cell as their tail.
        let a = from.bump(into_word(Term::int(1)), s_word);
        let b = from.bump(into_word(Term::int(2)), s_word);
        let mut root_a = root_of(a.retag_word());
        let mut root_b = root_of(b.retag_word());

        cheney_collect([&mut root_a, &mut root_b], &mut to);

        // Both lists are intact: A = [1, 9, 8], B = [2, 9, 8].
        assert_eq!(collect_ints(slot_word(&root_a)), vec![1, 9, 8]);
        assert_eq!(collect_ints(slot_word(&root_b)), vec![2, 9, 8]);

        // Copy-once: A's head + B's head + S's two cells = 4, NOT 6.
        assert_eq!(to.len(), 4, "shared sub-spine S must be copied ONCE");

        // The two roots' tails address the IDENTICAL to-space cell.
        let term_a = root_of(slot_word(&root_a));
        let term_b = root_of(slot_word(&root_b));
        let (_, a_tail) = term_a.as_cons().unwrap();
        let (_, b_tail) = term_b.as_cons().unwrap();
        assert_eq!(
            slot_word(a_tail),
            slot_word(b_tail),
            "both roots' shared tail must be the same to-space cell"
        );
        std::mem::forget(term_a);
        std::mem::forget(term_b);

        std::mem::forget(root_a);
        std::mem::forget(root_b);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn cyclic_spine_terminates_and_copies_once() {
        // A cycle: cell X whose tail points back to X. A naive copy would loop
        // forever; the forwarding mark short-circuits the second visit, so the
        // cycle is copied exactly once and the to-space cycle is preserved.
        let mut from = Region::new();
        let mut to = Region::new();

        // Build X = [7 | nil], then patch X's tail to point at X.
        let x = from.bump(into_word(Term::int(7)), into_word(Term::nil()));
        // SAFETY: `x` is a live from-space cell; patch its tail word to itself.
        unsafe {
            x.set_tail_word(x.retag_word());
        }
        let mut root = root_of(x.retag_word());

        cheney_collect([&mut root], &mut to);

        // Exactly one cell copied (the cycle did not duplicate it).
        assert_eq!(to.len(), 1, "a self-cyclic cell is copied exactly once");

        // The to-space cell's head is 7 and its tail points back at ITSELF.
        let to_cell = to.cell_at(0).expect("one to-space cell");
        // SAFETY: live to-space cell.
        unsafe {
            let head = root_of(to_cell.head_word());
            assert_eq!(head.as_int(), Some(7));
            std::mem::forget(head);
            assert_eq!(
                to_cell.tail_word() & 0b111,
                0b001,
                "tail is a cons word (the cycle)"
            );
            // The tail points back at the same to-space cell.
            assert_eq!((to_cell.tail_word() & !0b111) as usize, to_cell.addr());
        }

        std::mem::forget(root);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn deep_spine_does_not_overflow_and_copies_all() {
        // A long spine exercises the iterative (cursor-driven, non-recursive)
        // Cheney scan: no stack overflow, every cell copied.
        const N: i64 = 50_000;
        let mut from = Region::new();
        let mut to = Region::new();
        let vals: Vec<i64> = (0..N).collect();
        let mut root = root_of(build_from_list(&vals, &mut from));

        cheney_collect([&mut root], &mut to);

        assert_eq!(to.len() as i64, N);
        let collected = collect_ints(slot_word(&root));
        assert_eq!(collected.len() as i64, N);
        assert_eq!(collected.first(), Some(&0));
        assert_eq!(collected.last(), Some(&(N - 1)));

        std::mem::forget(root);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn multi_slab_region_rolls_over() {
        // Force slab roll-over: a tiny slab size and more cells than fit in one
        // slab. The cross-slab `cell_at` indexing and the scan must still copy
        // every cell.
        let mut from = Region::with_slab_cells(3);
        let mut to = Region::with_slab_cells(3);
        let vals: Vec<i64> = (0..10).collect();
        let mut root = root_of(build_from_list(&vals, &mut from));

        cheney_collect([&mut root], &mut to);

        assert_eq!(to.len(), 10);
        assert_eq!(collect_ints(slot_word(&root)), vals);

        std::mem::forget(root);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn dead_cells_are_not_copied() {
        // Build two lists in from-space but root only ONE. The unrooted list's
        // cells must never be visited (zero per-cell work).
        let mut from = Region::new();
        let mut to = Region::new();
        let live = build_from_list(&[1, 2, 3], &mut from); // rooted
        let _dead = build_from_list(&[4, 5, 6, 7], &mut from); // NOT rooted
        let mut root = root_of(live);

        cheney_collect([&mut root], &mut to);

        // Only the 3 live cells were copied; the 4 dead cells were never touched.
        assert_eq!(to.len(), 3, "dead cells must not be copied");
        assert_eq!(collect_ints(slot_word(&root)), vec![1, 2, 3]);

        std::mem::forget(root);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn non_cons_roots_pass_through_unchanged() {
        // Immediate roots are left untouched by the cons trace.
        let mut to = Region::new();
        let mut int_root = Term::int(42);
        let mut nil_root = Term::nil();
        cheney_collect([&mut int_root, &mut nil_root], &mut to);
        assert_eq!(int_root.as_int(), Some(42));
        assert!(nil_root.is_nil());
        assert_eq!(to.len(), 0, "no cons cells, nothing copied");
        to.bulk_reclaim();
    }
}
