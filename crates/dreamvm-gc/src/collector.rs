//! Cheney evacuation and reclamation for the `unsafe-arena` collector.
//!
//! [`Region`], [`Slab`](dreamvm_term::arena_kernel::Slab),
//! [`ConsPtr`], and bump allocation live in `dreamvm_term::arena_kernel` so
//! bump allocation live in `dreamvm_term::arena_kernel` so term construction
//! remains below the GC layer. This module owns collection over those regions.
//!
//! # Algorithm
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
//!    from-space, `evacuate` it (copy to to-space, leave a forwarding mark in
//!    from-space) and rewrite the slot with the re-tagged to-space word.
//! 2. **Scan to-space.** While `scan < alloc`: read the cell at `scan`; for its
//!    `head` and `tail` words, evacuate-and-rewrite the same way; advance
//!    `scan`. This discovers the transitive cons closure, copying each cell
//!    exactly once (the forwarding mark dedups shared / cyclic substructure).
//! 3. **Reclaim from-space.** Visit dead boxed payloads that need cleanup, then
//!    discard the region's slabs in bulk.
//!
//! # Forwarding invariant
//!
//! A cell reached twice -- shared sub-spines, `[X | X]`, cycles -- is copied
//! once. The first [`evacuate`] copies it and writes a `TAG_MOVED` mark into the
//! from-space cell; every later [`evacuate`] of the same from-space cell reads
//! the mark and returns the stored forwarding pointer. Unit tests and Miri
//! cover this copy-once property.
//!
//! # Boxed payloads
//!
//! Boxed payloads remain at stable addresses. The collector scans their
//! interior term slots for cons pointers and reclaims a dead payload only after
//! tracing completes. Immediate words pass through unchanged.

use std::cell::RefCell;

use dreamvm_term::Term;
use dreamvm_term::arena_kernel::{
    ConsPtr, ConsWord, Region, boxed_word_addr, classify_word, from_word, rewrite_slot, slot_word,
    visit_boxed_interior_slots,
};
// Collector keys are VM-produced allocation addresses, not attacker-chosen
// input. Fast deterministic hashing avoids paying SipHash cost on every trace.
use rustc_hash::FxHashSet as HashSet;

use crate::hook::ResourceDropHook;

thread_local! {
    /// Which scan phase is currently reading a word, so the diagnostic
    /// tripwire can name the holder kind (root slot / to-space cell / old-cons
    /// in-place / boxed interior) that carried the dangling pointer.
    static TRIPWIRE_CTX: std::cell::Cell<&'static str> = const { std::cell::Cell::new("?") };
}

/// Detect a cons cell classified as "not from-space" that addresses a region a
/// prior minor GC already freed. With `DREAMVM_GC_LEAK_POISON` set, freed young
/// slabs are retained and their `[base,end)` ranges recorded, so a
/// stale interior pointer the trace failed to rewrite lands in a freed range and
/// trips before dereference. The environment setting is read once and cached;
/// the disabled path is one relaxed load and a branch.
#[inline]
fn tripwire_armed() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static GATE: AtomicU8 = AtomicU8::new(0); // 0=unknown, 1=off, 2=on
    match GATE.load(Ordering::Relaxed) {
        0 => {
            let on = std::env::var_os("DREAMVM_GC_LEAK_POISON").is_some();
            GATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
        2 => true,
        _ => false,
    }
}

/// Tag the current scan phase for the leak-poison diagnostic. Gated so
/// the non-poison GC scan path never touches the thread-local.
#[inline]
fn set_tripwire_ctx(ctx: &'static str) {
    if tripwire_armed() {
        TRIPWIRE_CTX.with(|c| c.set(ctx));
    }
}

#[inline]
fn debug_dangle_tripwire(addr: usize) {
    use std::sync::atomic::{AtomicU8, Ordering};
    if !tripwire_armed() {
        return;
    }
    // `self_id` is irrelevant for the freed check (a freed range is dangling for
    // any owner); pass the untagged sentinel so only the `freed=true` arm fires.
    if let Some((owner, true)) = dreamvm_term::addr_foreign_owner(addr, u64::MAX) {
        let ctx = TRIPWIRE_CTX.with(|c| c.get());
        static FIRED: AtomicU8 = AtomicU8::new(0);
        if FIRED.swap(1, Ordering::Relaxed) == 0 {
            eprintln!(
                "GC missed-forwarding tripwire: a cons cell at {addr:#x} classified \
                 'not from-space' by the generational scan addresses a young region a \
                 PRIOR minor GC already freed (freeing owner {owner:#x}, current scan \
                 context = {ctx})."
            );
        }
    }
}

/// Relocate one from-space cons cell into `to_space`, returning the to-space
/// [`ConsPtr`].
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
fn evacuate(from: ConsPtr, to_space: &mut Region) -> ConsPtr {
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

/// Per-thread reusable GC scan scratch: the `visited` set and the two work-
/// stack `Vec`s the Cheney scan needs. Held thread-local and cleared (not
/// freed) between collections so a GC does not allocate + drop three fresh
/// containers every cycle. The buffers are moved into the `Scan` for the
/// duration of a collection and returned (cleared) afterwards; re-entrancy is
/// benign -- an inner GC takes empty defaults and restores its own on return,
/// and the `RefCell` borrow is released before the collection body runs.
#[derive(Default)]
struct GcScratch {
    visited: HashSet<usize>,
    pending_boxes: Vec<u64>,
    pending_old_cons: Vec<ConsPtr>,
}

thread_local! {
    static GC_SCRATCH: RefCell<GcScratch> = RefCell::new(GcScratch::default());
}

/// Mutable scan state. Explicit work stacks keep deeply nested boxes and old
/// cons cycles off the Rust call stack.
struct Scan<F> {
    /// Boxed-payload addresses already walked this cycle,
    /// so a shared box reached twice does not re-evacuate its (now to-space)
    /// interior cons. Cons cells use the forwarding mark instead; this is only
    /// for the boxes the collector does NOT move.
    ///
    /// It ALSO holds the addresses of non-from-space ("old"-generation) cons
    /// cells already scanned in place during a generational minor GC: those
    /// cells are not relocated during a minor collection, but they must be
    /// scanned once to fix up any interior
    /// pointer into the young from-space, and tracked so an old-cons cycle
    /// terminates (they carry no forwarding mark, having not moved).
    visited: HashSet<usize>,
    /// Boxes discovered but whose interiors have not yet been walked. Drained by
    /// `drain_pending`; this is the explicit stack that replaces the
    /// recursion through nested boxes.
    pending_boxes: Vec<u64>,
    /// Non-from-space cons cells (old-generation, on a minor GC) discovered but
    /// not yet scanned-in-place for interior young pointers. The iterative
    /// work-stack that bounds the intergenerational scan by the heap, not the
    /// Rust call stack.
    pending_old_cons: Vec<ConsPtr>,
    /// Distinct boxed allocation addresses reached by the trace. The heap
    /// policy reconciles these with each generation's allocation ledger after
    /// the scan, preserving source provenance without recursively counting a
    /// box's children.
    live_box_addrs: Vec<usize>,
    /// Moved cons words by source-region index. Forwarding already deduplicates
    /// shared cells, so the first move can record provenance without a second
    /// pass over from-space.
    forwarded_words: [usize; 2],
    /// `from(addr)` returns the source-region index for a from-space cons cell,
    /// or `None` when the cell stays in place. Minor GC maps young to index 0;
    /// major GC maps young to 0 and old to 1. Isolated collector tests map every
    /// cons to 0. A cons not in from-space (an old-gen cell on
    /// a minor GC, or an off-heap `Box`-RAII literal) is left in place and
    /// scanned-through for interior young pointers.
    ///
    /// `F` is built from the from-space regions' safe
    /// `owns_addr` (the unsafe region deref stays out of `dreamvm-gc::heap`,
    /// which is not an allow-unsafe module).
    from: F,
}

/// Evacuate the cons pointer in `word` (if it is one) into `to_space`, returning
/// the rewritten word. There are five cases:
///
/// - **Cons:** relocate the cell, return the re-tagged to-space word.
/// - **Shared cons:** return the word unchanged. Detached cons cells are
///   immutable and their complete closure is independent of process regions;
///   scanning one in place could mutate an allocation shared by another root
///   or scheduler thread.
/// - **Shared boxed:** likewise return the word unchanged without obtaining a
///   mutable interior view of an atomic box that another detached owner may
///   observe.
/// - **Boxed:** the box is not moved,
///   but its interior `Term` slots must be walked. Rather than recurse (which a
///   deep `{{{...}}}` would stack-overflow), enqueue the box on
///   `scan.pending_boxes` for the iterative driver to walk. A box already
///   in `visited` is skipped (its interior is already walked / enqueued). The
///   word is returned UNCHANGED (the box's address never moves).
/// - **Other (immediate):** returned unchanged.
///
/// The unit shared by root evacuation, the Cheney cursor's head/tail fixup, and
/// the boxed-interior walk.
fn evacuate_word<F: Fn(usize) -> Option<usize>>(
    word: u64,
    to_space: &mut Region,
    scan: &mut Scan<F>,
) -> u64 {
    match classify_word(word) {
        ConsWord::Cons(from) => {
            if let Some(source_region) = (scan.from)(from.addr()) {
                // A from-space cell: relocate it into to_space and return the
                // re-tagged to-space word.
                let already_forwarded = unsafe { from.is_forwarded() };
                let to = evacuate(from, to_space);
                if !already_forwarded {
                    debug_assert!(source_region < scan.forwarded_words.len());
                    scan.forwarded_words[source_region] =
                        scan.forwarded_words[source_region].saturating_add(2);
                }
                to.retag_word()
            } else {
                // NOT from-space (an old-gen cell on a minor GC, or an off-heap
                // `Box`-RAII literal): leave it in place. Its WORD is unchanged
                // (the cell did not move), but its interior may point into the
                // young from-space, so enqueue it for a one-time scan-in-place
                // (deduped by the visited-set, which also terminates an old-cons
                // cycle that carries no forwarding mark).
                //
                // Leak-poison tripwire (O(freed-ranges)): a
                // cons word reaching this branch must address a LIVE cell (a real
                // old-gen survivor or an off-heap literal) -- NEVER a slab a prior
                // minor GC already freed. If it addresses a recorded freed range,
                // the prior GC missed rewriting this interior pointer to its
                // promoted to-space location: deref below would be a UAF. Fire
                // here, at the GC that re-encounters the dangle, naming the slot.
                debug_dangle_tripwire(from.addr());
                if scan.visited.insert(from.addr()) {
                    scan.pending_old_cons.push(from);
                }
                word
            }
        }
        ConsWord::Shared => word,
        ConsWord::SharedBoxed => word,
        ConsWord::Boxed(boxed_word) => {
            // The box's address keys the visited set;
            // first sight enqueues it for the iterative interior walk. O(distinct
            // boxed payloads), paid only for compound terms, never on the cons
            // hot path (sieve/ring elements are immediate ints: zero boxes).
            let box_addr = boxed_word_addr(boxed_word);
            if scan.visited.insert(box_addr) {
                scan.live_box_addrs.push(box_addr);
                scan.pending_boxes.push(boxed_word);
            }
            // The box itself is not moved -- its word is unchanged.
            word
        }
        ConsWord::Other => word,
    }
}

/// Drain the pending-box work-stack: for each enqueued box, walk its interior
/// `Term` slots, evacuating each interior cons and rewriting the slot in place
/// inside the still-RAII box. A nested box found during the walk is enqueued
/// (not recursed), so depth is bounded by the work-stack, not the call stack
/// The interior cons
/// cells land in `to_space` and are picked up by the main Cheney cursor's
/// transitive scan.
fn drain_pending<F: Fn(usize) -> Option<usize>>(to_space: &mut Region, scan: &mut Scan<F>) {
    loop {
        if let Some(boxed_word) = scan.pending_boxes.pop() {
            // SAFETY: stop-the-world scan; the collector holds the only handle to
            // this boxed payload this slot (`ProcessHeap` is `Send + !Sync`). The
            // `visit` closure evacuates each interior cons and rewrites the slot;
            // nested boxes are enqueued, not recursed.
            set_tripwire_ctx("boxed-interior-drain");
            unsafe {
                visit_boxed_interior_slots(boxed_word, &mut |slot| {
                    let nw = evacuate_word(slot_word(slot), to_space, scan);
                    rewrite_slot(slot, nw);
                });
            }
            continue;
        }
        if let Some(old) = scan.pending_old_cons.pop() {
            // A non-from-space (old-gen) cons cell, scanned IN PLACE: its
            // head/tail may point into the young from-space; evacuate those and
            // rewrite the cell's words in place. The cell itself is not moved.
            // SAFETY: a live cell uniquely owned by the collector this scan.
            set_tripwire_ctx("old-cons-in-place-drain");
            let (head_word, tail_word) = unsafe { (old.head_word(), old.tail_word()) };
            let new_head = evacuate_word(head_word, to_space, scan);
            let new_tail = evacuate_word(tail_word, to_space, scan);
            // SAFETY: same live cell; raw-word writes (no Drop of the old words,
            // which addressed from-space cells now relocated, or unchanged).
            unsafe {
                old.set_head_word(new_head);
                old.set_tail_word(new_tail);
            }
            continue;
        }
        break;
    }
}

/// Run a full Cheney scan: evacuate every root into `to_space`, rewriting each
/// root slot in place, then scan to-space to evacuate the transitive cons
/// closure (and walk every reached boxed payload's interior). After it returns,
/// every live cons cell reachable from `roots` lives in `to_space` and every
/// root (and every interior head/tail, and every boxed-interior slot) points
/// into to-space; the caller [`bulk_reclaim`](Region::bulk_reclaim)s from-space.
///
/// `roots` are `&mut Term` slots (the [`Rootset`](crate::Rootset) shape): the
/// collector rewrites each with the relocated to-space word. A root that is an
/// immediate is left untouched; a boxed root is not moved but its interior is
/// walked.
#[cfg(test)]
fn cheney_collect<'a>(
    roots: impl IntoIterator<Item = &'a mut Term>,
    to_space: &mut Region,
) -> usize {
    // In this single-space entry every cons is from-space, so every reachable
    // cell relocates into `to_space`. Generational collection uses the
    // region-aware entry below.
    cheney_collect_with(roots, |_| true, to_space)
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct CheneyWordTally {
    pub(crate) forwarded_words: [usize; 2],
    pub(crate) live_box_addrs: Vec<usize>,
}

/// Generational Cheney scan: relocate only cons cells the `from` predicate marks
/// as from-space into `to_space`; leave others (old-generation cells on a minor
/// GC, off-heap `Box`-RAII literals) in place, scanning them once for interior
/// young pointers.
/// Generational Cheney scan with the from-space given as a slice of regions
/// (the live-VM entry; safe -- the from-space predicate is built from each
/// region's safe `owns_addr`, so no unsafe region deref leaks into
/// `dreamvm-gc::heap`). Minor GC: `from_regions = [&young]`, `to_space = old`.
/// Major GC: `from_regions = [&young, &old]`, `to_space = fresh old`.
pub(crate) fn cheney_collect_regions<'a>(
    roots: impl IntoIterator<Item = &'a mut Term>,
    from_regions: &[&Region],
    to_space: &mut Region,
) -> CheneyWordTally {
    // The to-space scan cursor must start PAST any cells `to_space` already holds
    // (a MINOR GC promotes survivors into the existing old region, which already
    // contains live cells from prior collections). Re-scanning those pre-existing
    // cells would re-evacuate their (already-promoted) children and corrupt the
    // graph -- the classic Cheney invariant assumes to-space starts empty, so we
    // seed the cursor at the pre-existing extent. For a MAJOR GC `to_space` is a
    // fresh region (extent 0), so this is 0 there.
    let scan_start = to_space.len();
    // Capture the slab base/len ranges by value so the predicate borrows
    // nothing (the regions are borrowed only here, before `to_space` is mutated;
    // an interior cons might land in `to_space`, but a to-space address is never
    // in `from_regions`, so the captured ranges stay correct for the scan).
    debug_assert!(from_regions.len() <= 2);
    let mut ranges: Vec<(usize, usize, usize)> = from_regions
        .iter()
        .enumerate()
        .flat_map(|(source, region)| {
            region
                .slab_ranges()
                .into_iter()
                .map(move |(lo, hi)| (lo, hi, source))
        })
        .collect();
    // Sorted by base so the predicate can BINARY-search rather than walk every
    // slab. This is the collector's single hottest instruction sequence: `from`
    // runs once per cons word the scan touches, and a region holds one slab per
    // `REGION_SLAB_CELLS` cells, so a linear walk costs O(live cells / slab
    // cells) per word and the whole collection O(live cells^2 / slab cells).
    // A process retaining tens of millions of cons cells therefore spent minutes
    // inside one collection -- and because a collection is a plain Rust loop
    // outside reduction accounting, nothing can preempt it: `receive after`,
    // `erlang:send_after/3`, a supervisor's shutdown timeout and Common Test's
    // timetrap all stall for its whole duration. Slabs come from the allocator
    // in no particular address order, so the sort is required rather than
    // incidental; the ranges are disjoint, which is what makes the search exact.
    ranges.sort_unstable_by_key(|&(lo, _, _)| lo);
    let from = move |addr: usize| {
        // The last range whose base is <= `addr` is the only one that can
        // contain it, because the ranges are disjoint and sorted.
        let candidate = ranges
            .partition_point(|&(lo, _, _)| lo <= addr)
            .checked_sub(1)?;
        let (lo, hi, source) = ranges[candidate];
        debug_assert!(lo <= addr);
        (addr < hi).then_some(source)
    };
    cheney_collect_with_origins(roots, from, to_space, scan_start)
}

/// Generational Cheney scan with a from-space predicate, into an empty
/// `to_space` (scan cursor starts at 0). `cheney_collect_with_start` seeds
/// the cursor for a non-empty to-space (a minor GC promoting into old).
#[cfg(test)]
fn cheney_collect_with<'a, F: Fn(usize) -> bool>(
    roots: impl IntoIterator<Item = &'a mut Term>,
    from: F,
    to_space: &mut Region,
) -> usize {
    cheney_collect_with_start(roots, from, to_space, 0)
}

/// As `cheney_collect_with`, but the to-space scan cursor starts at
/// `scan_start` -- the pre-existing extent of `to_space`, so a MINOR GC that
/// promotes survivors into a NON-EMPTY old region does not re-scan the
/// already-promoted cells (which would re-evacuate their children and corrupt
/// the graph; the region-aware collector uses the same starting-cursor rule).
#[cfg(test)]
fn cheney_collect_with_start<'a, F: Fn(usize) -> bool>(
    roots: impl IntoIterator<Item = &'a mut Term>,
    from: F,
    to_space: &mut Region,
    scan_start: usize,
) -> usize {
    let from = move |addr| from(addr).then_some(0);
    cheney_collect_with_origins(roots, from, to_space, scan_start)
        .live_box_addrs
        .len()
}

fn cheney_collect_with_origins<'a, F: Fn(usize) -> Option<usize>>(
    roots: impl IntoIterator<Item = &'a mut Term>,
    from: F,
    to_space: &mut Region,
    scan_start: usize,
) -> CheneyWordTally {
    // Reuse per-thread scratch (clear-don't-free): a fresh HashSet + two work-
    // stack Vecs would otherwise be allocated and dropped every collection. The
    // borrow is released before the scan body runs, so a re-entrant GC is safe.
    let (visited, pending_boxes, pending_old_cons) = GC_SCRATCH.with(|s| {
        let mut s = s.borrow_mut();
        (
            std::mem::take(&mut s.visited),
            std::mem::take(&mut s.pending_boxes),
            std::mem::take(&mut s.pending_old_cons),
        )
    });
    let mut scan = Scan {
        visited,
        pending_boxes,
        pending_old_cons,
        live_box_addrs: Vec::new(),
        forwarded_words: [0; 2],
        from,
    };

    // (1) Evacuate roots, rewriting each slot in place, then drain any boxes /
    // in-place old cons the roots enqueued.
    set_tripwire_ctx("root-evacuation");
    for slot in roots {
        let new_word = evacuate_word(slot_word(slot), to_space, &mut scan);
        rewrite_slot(slot, new_word);
    }
    drain_pending(to_space, &mut scan);

    // (2) Scan to-space. The bump cursor (`to_space.len()`) is the `alloc`
    // cursor; it GROWS as the scan evacuates interior cells, so we re-read it
    // each iteration -- the classic Cheney loop that terminates when `scan_idx`
    // catches `alloc`. A head/tail that is a box / old cons enqueues it; we
    // drain after each cell so the interior cons join the scan. The cursor
    // starts at `scan_start` so a minor GC does not re-scan the old region's
    // pre-existing (already-correct) cells.
    let mut scan_idx = scan_start;
    // A resumable (slab, offset) cursor tracking `scan_idx`. It derives the
    // scanned cell in O(1); the plain `cell_at(scan_idx)` re-walks the slab list
    // from the front on every cell, so promoting a large LIVE cons structure
    // into to-space was O(survivors * slabs) (#65). The cursor advances in
    // lockstep with `scan_idx` (both bump once at the loop foot), so inside the
    // loop it always addresses the cell at global index `scan_idx`.
    let mut cursor = to_space.scan_cursor(scan_start);
    while scan_idx < to_space.len() {
        set_tripwire_ctx("to-space-cursor-scan");
        // `scan_idx < len()` guarantees a cell here; the cheap `is_some` check
        // pins the cursor/`scan_idx` lockstep (full cursor==cell_at equivalence
        // is proved by the arena_kernel + collector unit tests).
        debug_assert!(
            cursor.cell(to_space).is_some(),
            "scan cursor desynced from scan_idx below the frontier",
        );
        let cell = cursor
            .cell(to_space)
            .expect("scan < alloc, so the cell is within the bump extent");
        // SAFETY: `cell` is a live to-space cell (within [0, alloc)); reading its
        // head/tail words does not move out.
        let (head_word, tail_word) = unsafe { (cell.head_word(), cell.tail_word()) };

        let new_head = evacuate_word(head_word, to_space, &mut scan);
        let new_tail = evacuate_word(tail_word, to_space, &mut scan);

        // Re-derive the cell from the cursor: `evacuate_word` may have bumped
        // `to_space` (growing its slab `Vec`), but the cursor holds indices, not
        // a pointer, and slab backing allocations never move (each is a separate
        // `Box`), so re-querying yields the same cell. Deriving fresh keeps the
        // borrow discipline clean rather than holding `cell` across the &mut
        // borrow of `to_space`.
        let cell = cursor
            .cell(to_space)
            .expect("the cell at `scan` is still within the bump extent");
        // SAFETY: `cell` is the same live to-space cell; rewrite its head/tail
        // words in place with the relocated pointers (raw-word writes, no Drop).
        unsafe {
            cell.set_head_word(new_head);
            cell.set_tail_word(new_tail);
        }
        // Walk any boxes / old cons the head/tail enqueued (their interior cons
        // land in to-space and are picked up as the cursor advances).
        drain_pending(to_space, &mut scan);
        cursor.advance(to_space);
        scan_idx += 1;
    }

    // Return the buffers to the per-thread scratch, cleared but with their
    // capacity retained for the next collection. The work-stacks are already
    // drained empty; `visited` is cleared here so the next GC starts clean.
    let Scan {
        mut visited,
        mut pending_boxes,
        mut pending_old_cons,
        live_box_addrs,
        forwarded_words,
        ..
    } = scan;
    visited.clear();
    pending_boxes.clear();
    pending_old_cons.clear();
    GC_SCRATCH.with(|s| {
        let mut s = s.borrow_mut();
        s.visited = visited;
        s.pending_boxes = pending_boxes;
        s.pending_old_cons = pending_old_cons;
    });
    CheneyWordTally {
        forwarded_words,
        live_box_addrs,
    }
}

/// Drop boxed payloads owned by dead from-space cells, invoking the optional
/// resource hook first. A cell is dead when the completed trace left it without
/// a forwarding mark.
///
/// This must run after the Cheney trace and before
/// `from_space.bulk_reclaim()`: the `is_forwarded` test is only valid
/// once the full transitive closure is forwarded, else a cell reached late in
/// the scan would be wrongly reclaimed.
///
/// Forwarded cells transferred ownership of their head and tail words to
/// to-space and are skipped. An unforwarded cell retains its original words;
/// boxed and shared-cons words are reconstructed and dropped once, while arena
/// cons and immediate words require no destructor work.
pub(crate) fn reclaim_dead(from_space: &Region, hook: Option<&dyn ResourceDropHook>) {
    // Boxed words and flagged shared cons references require individual drops.
    // When neither has ever entered the region, this is a pure arena-list case
    // and the whole walk is overhead.
    if !from_space.saw_destructor_word() {
        return;
    }
    // Walk cells slab-by-slab. Repeated indexed lookup starts at the first slab
    // and would make a large region quadratic in its slab count.
    for cell in from_space.cells() {
        // SAFETY: `cell` is a live (initialized) from-space cell within the bump
        // extent; reading its forwarding state and words does not move out.
        let dead = unsafe { !cell.is_forwarded() };
        if !dead {
            continue;
        }
        // SAFETY: a dead from-space cell's head/tail are its ORIGINAL words; this
        // cell is unreachable (never forwarded), so we are the sole owner.
        // `from_word` takes ownership; dropping fires the hook for boxed heads
        // and is a no-op for immediates and arena-owned cons cells. A flagged
        // detached cons releases its atomic reference. Each owning word occurs
        // in exactly one dead cell here, so no reference is released twice.
        unsafe {
            let (hw, tw) = (cell.head_word(), cell.tail_word());
            for w in [hw, tw] {
                let t = from_word(w);
                // Only a BOXED word can carry a `Repr::Resource`; a cons or
                // immediate word (small int, nil, ...) never does. Gate the hook's
                // virtual dispatch on the tag so pure-list workloads pay no
                // per-word hook cost. Resource terms are always boxed.
                if matches!(classify_word(w), ConsWord::Boxed(_) | ConsWord::SharedBoxed)
                    && let Some(h) = hook
                {
                    h.on_term_dropped(&t);
                }
                drop(t);
            }
        }
    }
}

/// Scan every cell in old space for an interior
/// (cons head/tail, or boxed interior) that is a dangling cross-process /
/// freed-region pointer relative to `self_id`. Returns `Some((owner, freed,
/// addr))` for the first hit. This diagnostic can catch a survivor whose
/// interior young pointer was not rewritten.
pub(crate) fn scan_region_for_foreign(old: &Region, self_id: u64) -> Option<(u64, bool, usize)> {
    // `cells` (slab-sequential, O(cells)), not `cell_at` per index -- see
    // `reclaim_dead` for why the indexed form is quadratic on a large region.
    for cell in old.cells() {
        // SAFETY: a live old-region cell within the bump extent.
        let (h, t) = unsafe { (cell.head_word(), cell.tail_word()) };
        for w in [h, t] {
            // SAFETY: the word was copied from a live initialized region cell.
            // The cell retains ownership, so this temporary view must not run
            // `Term::drop`.
            let term = std::mem::ManuallyDrop::new(unsafe { from_word(w) });
            let hit = term.first_foreign_cons(self_id);
            if hit.is_some() {
                return hit;
            }
        }
    }
    None
}

/// With `DREAMVM_GC_VERIFY` enabled, walk every root after tracing and before
/// reclamation. No reachable word may point into `young_from` or carry a
/// reserved primary tag. A violation identifies missed pointer rewriting at the
/// collection that caused it rather than at a later dereference.
pub(crate) fn verify_no_dangling_young<'a>(
    roots: impl IntoIterator<Item = &'a Term>,
    young_from: &Region,
) {
    if std::env::var_os("DREAMVM_GC_VERIFY").is_none() {
        return;
    }
    let mut seen: HashSet<usize> = HashSet::default();
    let mut work: Vec<u64> = roots.into_iter().map(slot_word).collect();
    while let Some(w) = work.pop() {
        match w & 0b111 {
            0b001 => {
                // Cons: must NOT address the freed young region.
                let p = match classify_word(w) {
                    // A detached graph is immutable and process-independent by
                    // construction; do not descend into a shared allocation.
                    ConsWord::Shared => continue,
                    ConsWord::Cons(p) => p,
                    _ => unreachable!("primary cons tag classified otherwise"),
                };
                let addr = p.addr();
                assert!(
                    !young_from.owns_addr(addr),
                    "DANGLING young cons pointer survived the collection: {w:#x} \
                     addresses freed young from-space"
                );
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: a live (relocated) cons cell; read its words.
                let (h, t) = unsafe { (p.head_word(), p.tail_word()) };
                work.push(h);
                work.push(t);
            }
            0b000 => {
                // Boxed: must not address freed young (boxes are off-arena, but a
                // CORRUPT box word could); recurse into its interior slots.
                let boxed_word = match classify_word(w) {
                    ConsWord::SharedBoxed => continue,
                    ConsWord::Boxed(boxed_word) => boxed_word,
                    _ => unreachable!("primary boxed tag classified otherwise"),
                };
                let addr = boxed_word_addr(boxed_word);
                assert!(
                    !young_from.owns_addr(addr),
                    "DANGLING young boxed pointer survived the collection: {w:#x}"
                );
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: a live boxed word uniquely owned by the collector here.
                unsafe {
                    visit_boxed_interior_slots(boxed_word, &mut |slot| {
                        work.push(slot_word(slot));
                    });
                }
            }
            0b010 | 0b110 => {} // small int / nil-special: inert.
            other => panic!(
                "RESERVED primary tag {other:#b} reachable from a root after collection: \
                 {w:#x} -- corruption already present in the live graph"
            ),
        }
    }
}

/// With `DREAMVM_GC_VERIFY` enabled, scan all old-space cells and their boxed
/// interiors after a minor collection. None may retain a pointer into young
/// from-space. This complements the root walk by finding stale interiors in a
/// cell omitted from the root set. A visited set keeps shared and cyclic boxes
/// bounded by the number of distinct payloads.
pub(crate) fn verify_region_has_no_young_pointers(to_space: &Region, young_from: &Region) {
    if std::env::var_os("DREAMVM_GC_VERIFY").is_none() {
        return;
    }
    verify_region_has_no_young_pointers_inner(to_space, young_from);
}

/// Environment-independent core used by focused tests. Tests call this directly
/// rather than mutating a process-wide environment variable in parallel.
fn verify_region_has_no_young_pointers_inner(to_space: &Region, young_from: &Region) {
    // Boxed payloads reached this scan (keyed on the box's pointer bits), so a
    // shared / cyclic box is descended exactly once.
    let mut seen_boxes: HashSet<usize> = HashSet::default();
    // Slab-sequential (`cells`, O(cells)), not `cell_at` per index: the indexed
    // form is O(cells * slabs) and would make this verifier pathologically slow
    // on a large region (see `reclaim_dead`).
    for (i, cell) in to_space.cells().enumerate() {
        // SAFETY: a live to-space cell within the bump extent.
        let (h, t) = unsafe { (cell.head_word(), cell.tail_word()) };
        for (which, w) in [("head", h), ("tail", t)] {
            check_word_no_young(
                w,
                young_from,
                &mut seen_boxes,
                &format!("to-space cell #{i} {which}"),
            );
        }
    }
}

/// Assert `word` (and, if it is a boxed payload, the transitive
/// closure of its INTERIOR cons / boxed slots) holds no pointer into the freed
/// `young_from` region. A cons word is checked directly; a boxed word is
/// descended into via [`visit_boxed_interior_slots`] (deduped through
/// `seen_boxes` for shared / cyclic payloads). `whence` names the holder for the
/// panic message.
fn check_word_no_young(
    word: u64,
    young_from: &Region,
    seen_boxes: &mut HashSet<usize>,
    whence: &str,
) {
    // Iterative work-stack so a deep boxed nesting cannot overflow the verifier's
    // own call stack (mirrors the collector's `pending_boxes` discipline).
    const POISON: u64 = 0xC8C8_C8C8_C8C8_C8C3;
    let mut work: Vec<(u64, String)> = vec![(word, whence.to_string())];
    let mut seen_cons: HashSet<usize> = HashSet::default();
    while let Some((w, holder)) = work.pop() {
        match w & 0b111 {
            // Cons: the slot the trace was supposed to rewrite. If it still
            // addresses the freed young region, this is the stale alias. Under
            // LEAK_POISON the freed regions are leaked (not deallocated), so the
            // pointed-to cell is safe to read and reads POISON -- which catches a
            // dangling pointer into ANY freed generation, not just the latest
            // `young_from`. We descend into live (relocated) cells to find a stale
            // interior tail.
            0b001 => {
                let p = match classify_word(w) {
                    ConsWord::Shared => continue,
                    ConsWord::Cons(p) => p,
                    _ => unreachable!("primary cons tag classified otherwise"),
                };
                let addr = p.addr();
                assert!(
                    !young_from.owns_addr(addr),
                    "{holder}: cons word {w:#x} still points into the freed young region \
                     -- a stale pre-relocation alias the trace never rewrote"
                );
                if !seen_cons.insert(addr) {
                    continue;
                }
                // SAFETY: under LEAK_POISON every freed cons region is leaked, so
                // reading any cons cell's words is in-bounds (it reads POISON if the
                // cell was freed). We only READ.
                let (ch, ct) = unsafe { (p.head_word(), p.tail_word()) };
                for cw in [ch, ct] {
                    assert!(
                        cw != POISON,
                        "{holder}: cons cell {addr:#x} reads POISON ({cw:#x}) -- it lives in \
                         a freed/leaked region; the slot pointing here is a stale \
                         pre-relocation alias the trace never rewrote"
                    );
                    work.push((cw, format!("{holder} -> cons interior")));
                }
            }
            // Boxed: descend into the payload's interior slots. The box's address
            // never moves, so it is not itself a young pointer; its INTERIOR may
            // be.
            0b000 => {
                let boxed_word = match classify_word(w) {
                    ConsWord::SharedBoxed => continue,
                    ConsWord::Boxed(boxed_word) => boxed_word,
                    _ => unreachable!("primary boxed tag classified otherwise"),
                };
                let box_addr = boxed_word_addr(boxed_word);
                if box_addr == 0 || !seen_boxes.insert(box_addr) {
                    continue;
                }
                // SAFETY: a live boxed word held by an old-region survivor cell;
                // during the stop-the-world post-GC verify the collector holds the
                // only handle to this payload. We only READ each interior slot.
                unsafe {
                    visit_boxed_interior_slots(boxed_word, &mut |slot| {
                        work.push((slot_word(slot), format!("{holder} -> boxed interior")));
                    });
                }
            }
            // Immediate / nil-special: inert.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::arena_kernel::{from_word, into_word, slot_word};
    use dreamvm_term::{OffHeapTerm, ReprView, Term};

    #[test]
    fn shared_offheap_cons_is_not_relocated_or_scanned_in_place() {
        let source = Term::cons(
            Term::tuple2(Term::int(1), Term::int(2)),
            Term::cons(Term::int(3), Term::nil()),
        );
        let detached = OffHeapTerm::detach(&source);
        drop(source);
        let sibling = detached.clone();
        let mut root = detached.into_term();
        let root_word = slot_word(&root);
        let mut to = Region::new();

        // `cheney_collect` treats every ordinary cons address as from-space.
        // A shared cons must be classified before that predicate is consulted,
        // otherwise the collector would relocate and overwrite the immutable
        // cell still observed by `sibling`.
        cheney_collect([&mut root], &mut to);

        assert_eq!(slot_word(&root), root_word);
        assert!(
            to.is_empty(),
            "a detached graph must not enter process to-space"
        );
        assert_eq!(root, *sibling);
        drop(root);
        assert!(matches!(sibling.view(), ReprView::Cons(_, _)));
    }

    #[test]
    fn shared_offheap_box_is_not_mutably_scanned() {
        let source = Term::tuple2(Term::cons(Term::int(1), Term::nil()), Term::int(2));
        let detached = OffHeapTerm::detach(&source);
        drop(source);
        let sibling = detached.clone();
        let mut root = detached.into_term();
        let root_word = slot_word(&root);
        let mut to = Region::new();

        // An atomic box may be observed through `sibling` on another thread.
        // The collector must classify it as detached before the boxed-interior
        // path obtains `&mut Boxed` and rewrites any slot.
        cheney_collect([&mut root], &mut to);

        assert_eq!(slot_word(&root), root_word);
        assert!(
            to.is_empty(),
            "a detached graph must not enter process to-space"
        );
        assert_eq!(root, *sibling);
        drop(root);
        assert!(matches!(sibling.view(), ReprView::Tuple(_)));
    }

    #[test]
    fn dangling_pointer_verifier_skips_shared_detached_graphs() {
        let shared_cons = OffHeapTerm::detach(&Term::cons(Term::int(1), Term::nil()));
        let shared_box = OffHeapTerm::detach(&Term::tuple2(
            Term::cons(Term::int(2), Term::nil()),
            Term::int(3),
        ));
        let cons_sibling = shared_cons.clone();
        let box_sibling = shared_box.clone();
        let young = Region::new();
        let mut seen_boxes = HashSet::default();

        check_word_no_young(
            slot_word(shared_cons.as_term()),
            &young,
            &mut seen_boxes,
            "shared cons root",
        );
        check_word_no_young(
            slot_word(shared_box.as_term()),
            &young,
            &mut seen_boxes,
            "shared boxed root",
        );

        assert_eq!(shared_cons, cons_sibling);
        assert_eq!(shared_box, box_sibling);
    }

    // -- C8: the reuse-sensitive minor-GC kernel reproduction --------------------
    //
    // C7 (design section 9.11.10) localised the sole remaining `inets_probe`
    // failure under the flip to a RELOCATION-KERNEL bug that manifests only on
    // real free+reuse of young slab memory across CONSECUTIVE minor GCs: the deep
    // root verifier is clean (every gathered root is fully relocated) and the
    // consumer scrutinee never points into a reclaimed-but-FORGOTTEN range, yet
    // the crash reproduces once freed young memory is REUSED. That is the
    // signature of a stale pointer the kernel LEAVES BEHIND in a NON-root location
    // it owns (an old cell scanned in place, or a boxed interior), which then
    // dangles into the freed young from-space.
    //
    // The faithful reproduction is a sequence of minor GCs (`cheney_collect_regions`
    // with `from_regions = [&young]`, `to_space = old`), each followed by the live
    // `gc_minor_arena` free+reuse cycle: `young.bulk_reclaim()` then a FRESH young
    // `Region`. The dangerous intergenerational edge is OLD -> YOUNG: an old cell
    // (a survivor of a prior GC, living in `to_space`) whose tail points at a cell
    // allocated into the NEW young region. The next minor GC must scan that old
    // cell IN PLACE, evacuate its young child into old, and rewrite the old cell's
    // tail to the promoted address -- otherwise the old cell's tail dangles into
    // the freed young from-space. Miri flags the dangling deref directly (it
    // tracks the freed allocation's provenance; literal address reuse is not
    // required for Miri to catch the UAF -- on real hardware the SAME bug only
    // crashes once the freed slab is reallocated, which is the `inets_probe`
    // observation).

    /// Build a one-cell list `[v | tail_word]` in `region`, returning its tagged
    /// cons word. The unit a reuse test prepends with.
    fn cons_in(v: i64, tail_word: u64, region: &mut Region) -> u64 {
        region.bump(into_word(Term::int(v)), tail_word).retag_word()
    }

    /// The from-space predicate for a minor GC: only `young`'s cells relocate.
    fn young_only(young: &Region) -> impl Fn(usize) -> bool {
        let ranges = young.slab_ranges();
        move |addr: usize| ranges.iter().any(|&(lo, hi)| addr >= lo && addr < hi)
    }

    #[test]
    fn old_to_young_edge_is_rewritten_across_consecutive_minor_gcs() {
        // The minimal `inets_probe`-shaped reproduction: a long-lived OLD cell
        // that points into a freshly-allocated YOUNG region, collected across two
        // consecutive minor GCs with the real free+reuse cycle in between. The old
        // cell's interior young pointer MUST be promoted and rewritten each pass;
        // if the kernel leaves it pointing into the about-to-be-freed young
        // from-space, the post-GC deref of the old cell is a use-after-free Miri
        // catches.
        let mut young = Region::new();
        let mut old = Region::new();

        // --- GC #1: seed `old` with a survivor that will later gain a young edge.
        // Build a young list [10, 20] and promote it (root it) into `old`.
        let tail = cons_in(20, into_word(Term::nil()), &mut young);
        let head = cons_in(10, tail, &mut young);
        let mut root = unsafe { from_word(head) };
        {
            let from = young_only(&young);
            let scan_start = old.len();
            cheney_collect_with_start([&mut root], from, &mut old, scan_start);
        }
        reclaim_dead(&young, None);
        let freed = std::mem::replace(&mut young, Region::new());
        freed.bulk_reclaim(); // young from-space #1 is gone.

        // `root` now addresses the promoted head cell, living in `old`. Grab a
        // ConsPtr to that promoted old head so we can attach a young edge to it.
        let old_head_word = slot_word(&root);
        assert_eq!(old_head_word & 0b111, 0b001, "promoted root is a cons word");
        let old_head = match classify_word(old_head_word) {
            ConsWord::Cons(p) => p,
            _ => panic!("promoted root must be a cons"),
        };

        // --- Between GCs: build a NEW young cell and make the OLD survivor point
        // at it (the old -> young intergenerational edge). Real workloads create
        // this via setelement / ETS / message receive into long-lived state; here
        // we patch the old cell's tail directly to the young cell, the same shape.
        let young_child = cons_in(99, into_word(Term::nil()), &mut young);
        // SAFETY: `old_head` is the live promoted old cell; overwrite its tail to
        // point at the new young cell (raw word, no Drop -- the old tail was an
        // immediate nil-ish promoted word).
        let old_tail_before = unsafe { old_head.tail_word() };
        unsafe {
            old_head.set_tail_word(young_child);
        }
        // The old tail before the patch addressed the promoted [20] cell; restore
        // semantics is not needed -- we only need the old -> young edge live now.
        let _ = old_tail_before;

        // --- GC #2: the second minor GC. `old` is non-empty (scan_start > 0); the
        // old survivor holds an edge into the fresh young region. The kernel must
        // scan the old cell in place, promote `young_child`, and rewrite the old
        // cell's tail. The root keeps the old survivor reachable.
        {
            let from = young_only(&young);
            let scan_start = old.len();
            cheney_collect_with_start([&mut root], from, &mut old, scan_start);
        }
        reclaim_dead(&young, None);
        let freed2 = std::mem::replace(&mut young, Region::new());
        freed2.bulk_reclaim(); // young from-space #2 is gone.

        // --- The assertion that catches the UAF: walk the old survivor's tail.
        // After GC #2 it MUST point into `old` (the promoted young_child), NOT into
        // the freed young from-space. Dereferencing it proves no dangling pointer.
        let head_after = match classify_word(slot_word(&root)) {
            ConsWord::Cons(p) => p,
            _ => panic!("root still a cons after GC #2"),
        };
        // SAFETY: the old survivor is live in `old`; read its head + tail.
        let (h, t) = unsafe { (head_after.head_word(), head_after.tail_word()) };
        assert_eq!(unsafe { from_word(h) }.as_int(), Some(10), "head intact");
        std::mem::forget(unsafe { from_word(h) });
        // The tail must be a cons word into the LIVE old region (the promoted
        // young_child), and its head must read back as 99. This deref is the UAF
        // tripwire: if the kernel left the edge pointing into freed young, Miri
        // reports a use-after-free here.
        match classify_word(t) {
            ConsWord::Cons(child) => {
                assert!(
                    old.owns_addr(child.addr()),
                    "the old survivor's young edge must be promoted into live old, \
                     not left dangling into the freed young from-space"
                );
                let cw = unsafe { child.head_word() };
                assert_eq!(unsafe { from_word(cw) }.as_int(), Some(99), "child intact");
                std::mem::forget(unsafe { from_word(cw) });
            }
            other => panic!("the old -> young edge must remain a cons, got {other:?}"),
        }

        std::mem::forget(root);
        old.bulk_reclaim();
    }

    #[test]
    fn old_boxed_interior_young_edge_is_rewritten_across_consecutive_minor_gcs() {
        // GAP-9 reproduction: the BOXED-interior analogue of the bare-cons
        // `old_to_young_edge_*` test above. A long-lived OLD survivor cell whose
        // HEAD is a boxed tuple `{0, [young_child]}` -- the interior list lives in
        // a FRESH young region built between two consecutive minor GCs. The next
        // minor GC reaches the old cell, scans it in place (`pending_old_cons`),
        // and must evacuate the boxed-interior young child into old AND rewrite the
        // box's interior slot. If the kernel leaves that interior slot pointing
        // into the about-to-be-freed young from-space, the post-GC deref of the
        // box interior is a use-after-free Miri catches -- the exact dialyzer
        // PLT-build boot-fanout shape (a `Boxed::Fun`/`Boxed::Tuple` held by an
        // old survivor whose interior cons points into a since-freed young slab).
        let mut young = Region::new();
        let mut old = Region::new();

        // --- GC #1: seed `old` with a survivor cell whose head is a boxed tuple.
        // Build the tuple's interior list [10] in young, wrap it in a tuple, and
        // make a young cell hold that tuple as its head; root + promote it to old.
        let inner1 = cons_in(10, into_word(Term::nil()), &mut young);
        // SAFETY: `inner1` is a live young cons word; wrap it as a Term slot inside
        // the tuple. The tuple is a Box-RAII boxed payload; its interior aliases
        // the young cell, which the trace must evacuate + rewrite.
        let tuple1 = Term::tuple(vec![Term::int(0), unsafe { from_word(inner1) }]);
        let survivor_word = young
            .bump(into_word(tuple1), into_word(Term::nil()))
            .retag_word();
        let mut root = root_of(survivor_word);
        {
            let from = young_only(&young);
            let scan_start = old.len();
            cheney_collect_with_start([&mut root], from, &mut old, scan_start);
        }
        reclaim_dead(&young, None);
        let freed = std::mem::replace(&mut young, Region::new());
        freed.bulk_reclaim(); // young from-space #1 is gone.

        // `root` now addresses the promoted survivor cell in `old`; its head is the
        // (unmoved, Box-RAII) tuple whose interior list now lives in `old`.
        let old_survivor = match classify_word(slot_word(&root)) {
            ConsWord::Cons(p) => p,
            _ => panic!("promoted root must be a cons"),
        };

        // --- Between GCs: build a NEW young list and overwrite the tuple's
        // interior slot to point at it (an OLD-box-interior -> YOUNG edge). Real
        // workloads create this via setelement / record update / ETS read into a
        // long-lived boxed term; here we patch the tuple's interior directly.
        let young_child = cons_in(99, into_word(Term::nil()), &mut young);
        // SAFETY: the old survivor's head is a live boxed tuple word uniquely owned
        // here; rewrite its interior cons slot (element 1) to the new young cell.
        let head_box = unsafe { old_survivor.head_word() };
        unsafe {
            visit_boxed_interior_slots(head_box, &mut |slot| {
                // Element 0 is the immediate int(0); element 1 is the interior
                // cons we redirect to the fresh young cell. Match on the current
                // word: only rewrite the cons slot.
                if slot_word(slot) & 0b111 == 0b001 {
                    rewrite_slot(slot, young_child);
                }
            });
        }

        // --- GC #2: the second minor GC. The old survivor holds a boxed-interior
        // edge into the fresh young region. The kernel must scan the old cell in
        // place, descend into its boxed head, promote `young_child`, and rewrite
        // the box's interior slot -- otherwise that interior dangles into the freed
        // young from-space.
        {
            let from = young_only(&young);
            let scan_start = old.len();
            cheney_collect_with_start([&mut root], from, &mut old, scan_start);
        }
        reclaim_dead(&young, None);
        let freed2 = std::mem::replace(&mut young, Region::new());
        freed2.bulk_reclaim(); // young from-space #2 is gone.

        // --- The UAF tripwire: walk the old survivor's boxed interior. After GC #2
        // its interior cons MUST point into `old` (the promoted young_child), NOT
        // into the freed young from-space. Dereferencing it proves no dangle.
        let head_after = match classify_word(slot_word(&root)) {
            ConsWord::Cons(p) => p,
            _ => panic!("root still a cons after GC #2"),
        };
        let head_box_after = unsafe { head_after.head_word() };
        let mut interior_ok = false;
        // SAFETY: the boxed tuple is live in the Box-RAII storage; read its
        // interior cons (relocated into `old`) and assert it is not dangling.
        unsafe {
            visit_boxed_interior_slots(head_box_after, &mut |slot| {
                let w = slot_word(slot);
                if w & 0b111 == 0b001 {
                    let child = match classify_word(w) {
                        ConsWord::Cons(p) => p,
                        _ => unreachable!(),
                    };
                    assert!(
                        old.owns_addr(child.addr()),
                        "the old box-interior young edge must be promoted into live \
                         old, not left dangling into the freed young from-space"
                    );
                    // The deref is the UAF tripwire: if the kernel left the box
                    // interior pointing into freed young, Miri reports a UAF here.
                    let cw = child.head_word();
                    assert_eq!(from_word(cw).as_int(), Some(99), "child intact");
                    std::mem::forget(from_word(cw));
                    interior_ok = true;
                }
            });
        }
        assert!(interior_ok, "the boxed tuple's interior cons was visited");

        // Cleanup: null the box interior so its Drop touches no old-region cell,
        // then reclaim. `reclaim_test_boxes` handles the box reachable from `root`.
        reclaim_test_boxes(&[&root], &old);
        std::mem::forget(root);
        old.bulk_reclaim();
    }

    // -- C11: the boxed-interior region verifier ---------------------------------
    //
    // C10 localised the residual `inets_probe` dangle to a stale pre-relocation
    // alias the cons-only `verify_region_has_no_young_pointers` could not see,
    // because it never descended into BOXED payload interiors. C11 extended the
    // verifier to walk every old-region survivor's boxed-payload interiors
    // (Tuple/Map/Fun) via the C1.5 `visit_boxed_interior_slots` primitive, so a
    // boxed-interior cons pointing into a freed/leaked region fires the same
    // assertion. These two tests pin BOTH halves of that guard: it FIRES on a
    // boxed-interior dangle (the candidate-(a) tool C10 prescribed), and it stays
    // SILENT when every interior is correctly relocated.

    /// The C11 boxed-interior verifier FIRES when an old-region cell holds a
    /// boxed tuple whose INTERIOR cons addresses the young from-space. The
    /// cons-only verifier was blind to this exact shape (the inets_probe
    /// `lists:filtermap`-customised-header dangle, where the dangling tail lived
    /// inside a boxed `{Key, Value}` payload); the boxed-interior walk is the
    /// tripwire that catches it. Uses the env-gate-free core so the test depends
    /// on no global env var (which would race the live `gc_minor_arena` verify).
    #[test]
    fn boxed_interior_verifier_fires_on_a_dangling_tuple_interior() {
        // A LIVE young region holding a list [1,2,3]; this stands in for the young
        // from-space the verifier checks against. The dangling interior points
        // into it (the `owns_addr` firing path -- no leak/poison needed, so the
        // deref of a live cell is safe).
        let mut young = Region::new();
        let dangling = build_from_list(&[1, 2, 3], &mut young);

        // An OLD-region survivor cell whose HEAD is a boxed tuple `{0, <young>}`.
        // The cons-only verifier sees the head is a boxed word and STOPS; the C11
        // walk descends into the tuple and finds the interior cons into young.
        let mut old = Region::new();
        let tuple = Term::tuple(vec![
            Term::int(0),
            // SAFETY: `dangling` is a live young cons word; wrap it as a Term slot
            // so it lands in the tuple's interior. Forgotten below; the box's
            // storage is dropped via reclaim_test_boxes.
            unsafe { from_word(dangling) },
        ]);
        let tuple_word = into_word(tuple);
        let _survivor = old.bump(tuple_word, into_word(Term::nil()));

        // The cons-only check would be SILENT (the old cell's head is boxed, not a
        // young cons); the boxed-interior walk must PANIC on the interior young
        // pointer.
        let fired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            verify_region_has_no_young_pointers_inner(&old, &young);
        }))
        .is_err();
        assert!(
            fired,
            "the C11 boxed-interior verifier must FIRE on a tuple interior pointing \
             into the young from-space (the candidate-(a) inets_probe tool)"
        );

        // Cleanup (leak-free under Miri, matching the kernel tests' posture). The
        // tuple box's interior still aliases `young`; null its interior slots (so
        // the box's Drop touches no region cell) and drop the box, then reclaim
        // BOTH regions wholesale. After nulling, the old survivor cell holds only
        // an immediate head, so `old.bulk_reclaim` frees its slab cleanly.
        let survivor = old.cell_at(0).expect("survivor cell");
        // SAFETY: live old cell; read its head boxed word to reclaim the box.
        let head = unsafe { survivor.head_word() };
        unsafe {
            visit_boxed_interior_slots(head, &mut |slot| {
                rewrite_slot(slot, slot_word(&Term::nil()));
            });
            // Null the survivor cell's head too, so reclaim does not see the
            // already-dropped box word.
            survivor.set_head_word(into_word(Term::nil()));
            drop(from_word(head));
        }
        old.bulk_reclaim();
        young.bulk_reclaim();
    }

    /// The C11 boxed-interior verifier stays SILENT when an old-region cell's
    /// boxed tuple interior is correctly relocated into the live old region (no
    /// false positive on a healthy graph).
    #[test]
    fn boxed_interior_verifier_silent_when_interior_is_relocated() {
        // Build {0, [1,2,3]} with the list in young, then collect it into old.
        // After the collection the tuple interior points into the live old region.
        let mut from = Region::new();
        let mut old = Region::new();
        let list = from_list_term(&[1, 2, 3], &mut from);
        let mut tuple = Term::tuple(vec![Term::int(0), list]);
        cheney_collect([&mut tuple], &mut old);

        // Put the (relocated) tuple into an old survivor cell and verify: the
        // interior list now lives in `old`, so the boxed-interior walk finds NO
        // pointer into `from` (the freed young).
        let survivor_idx = old.len();
        let survivor_tuple = into_word(tuple);
        let _survivor = old.bump(survivor_tuple, into_word(Term::nil()));

        // Must NOT panic: every interior cons addresses the live old region.
        verify_region_has_no_young_pointers_inner(&old, &from);

        // Cleanup (leak-free under Miri). The survivor cell's head is the boxed
        // tuple; null its interior + the survivor head, drop the box, then reclaim
        // both regions wholesale.
        let survivor = old.cell_at(survivor_idx).expect("survivor cell");
        // SAFETY: live old cell; read its head boxed word to reclaim the box.
        let head = unsafe { survivor.head_word() };
        unsafe {
            visit_boxed_interior_slots(head, &mut |slot| {
                rewrite_slot(slot, slot_word(&Term::nil()));
            });
            survivor.set_head_word(into_word(Term::nil()));
            drop(from_word(head));
        }
        old.bulk_reclaim();
        from.bulk_reclaim();
    }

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

        let boxed_allocations = cheney_collect([&mut root_a, &mut root_b], &mut to);

        // Both lists are intact: A = [1, 9, 8], B = [2, 9, 8].
        assert_eq!(collect_ints(slot_word(&root_a)), vec![1, 9, 8]);
        assert_eq!(collect_ints(slot_word(&root_b)), vec![2, 9, 8]);

        // Copy-once: A's head + B's head + S's two cells = 4, NOT 6.
        assert_eq!(to.len(), 4, "shared sub-spine S must be copied ONCE");
        assert_eq!(boxed_allocations, 0, "the integer list has no boxes");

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
    fn cursor_scan_promotes_a_multi_slab_live_list_across_a_minor_gc() {
        // #65: the to-space scan derives each cell through the O(1)
        // `RegionScanCursor` (not the O(slabs) `cell_at(scan_idx)`). Exercise the
        // hard case end-to-end -- a LARGE live list promoted by a MINOR GC into a
        // NON-EMPTY old region -- which drives both cursor paths at once:
        //   * `scan_start > 0`, so the cursor seeds PAST the old prefix (slab-wise
        //     skip), mid-slab; and
        //   * to-space grows across many slab boundaries DURING the scan, so the
        //     cursor crosses into slabs that did not exist when it was seeded.
        // Tiny slabs (3 cells) force both paths with a handful of cells. A wrong
        // cursor would visit the wrong cell and corrupt or truncate the list; the
        // round-trip and length checks catch it.
        let mut old = Region::with_slab_cells(3);

        // A short live prefix in `old` so the minor GC's scan_start is non-zero
        // and lands mid-slab (5 cells => slabs 3 + 2, scan_start = 5).
        let prefix: Vec<i64> = (100..105).collect();
        let old_root = root_of(build_from_list(&prefix, &mut old));
        let scan_start = old.len();
        assert_eq!(scan_start, 5, "prefix seeds a mid-slab non-zero scan_start");

        // A longer list in a fresh young region, fully rooted, so the minor GC
        // promotes every cell into `old`, growing it across several fresh slabs.
        let mut young = Region::with_slab_cells(3);
        let vals: Vec<i64> = (0..14).collect();
        let mut young_root = root_of(build_from_list(&vals, &mut young));

        let from = young_only(&young);
        cheney_collect_with_start([&mut young_root], from, &mut old, scan_start);

        // The old prefix (cells before scan_start) is untouched, and the young
        // list is promoted whole and intact.
        assert_eq!(
            collect_ints(slot_word(&old_root)),
            prefix,
            "old prefix intact"
        );
        assert_eq!(
            collect_ints(slot_word(&young_root)),
            vals,
            "young list promoted intact"
        );
        assert_eq!(
            old.len(),
            scan_start + vals.len(),
            "every young cell promoted, none doubled"
        );

        std::mem::forget(old_root);
        std::mem::forget(young_root);
        let freed = std::mem::replace(&mut young, Region::new());
        freed.bulk_reclaim();
        old.bulk_reclaim();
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

    // -- C1.5: the boxed-interior trace (list reachable only through a box) --
    //
    // A boxed payload (tuple / small map / fun) holds `Term`s whose cons cells
    // are arena-resident and reachable ONLY through the box. The trace must
    // recurse into the box, evacuate each interior cons, and rewrite the slot in
    // place inside the still-RAII-owned box (design section 9.9.1). The box
    // itself is NOT moved.
    //
    // Fixture pattern: build the list in a from-space `Region` (so its cells are
    // arena-resident and under test control), wrap the list word as a `Term` via
    // `from_word`, and place it inside a `Box`-RAII boxed payload built with the
    // public `Term` constructors. Root the BOX; after the scan the box's interior
    // slot points into to-space. At cleanup, [`detach_box_interior`] nulls every
    // interior slot so the box (a real `Box<Boxed>`) can be dropped without
    // freeing the to-space cells the `Region` now owns -- the box's RAII storage
    // is reclaimed (no leak, matching the S2 baseline's Miri-clean posture) and
    // the regions free the cells via `bulk_reclaim`.

    /// Build a proper list in `from` and return it as a `Term` aliasing the
    /// from-space cells (the owning box must be detached via
    /// [`detach_box_interior`] before the regions are reclaimed).
    fn from_list_term(vals: &[i64], from: &mut Region) -> Term {
        root_of(build_from_list(vals, from))
    }

    /// Reclaim every `Box`-RAII boxed payload the test built, leak-free, then the
    /// caller `bulk_reclaim`s the regions. After the scan, boxes are reachable
    /// two ways: directly from `roots`, and through to-space cons-cell heads
    /// (boxes the trace walked into but does not own -- the C2 boxed-reclamation
    /// concern, out of C1.5 scope, so the isolated test reclaims them itself).
    /// This collects every distinct box address from the roots and from every
    /// `to`-region cell's head/tail, nulls each box's interior slots (so its Drop
    /// touches no region-owned cons), and drops the box. Iterative work-stack,
    /// mirroring the collector's own boxed walk so a deeply-nested fixture does
    /// not overflow. Test-only: it makes the boxed fixtures leak-free under plain
    /// Miri, matching the S2 baseline's posture.
    fn reclaim_test_boxes(roots: &[&Term], to: &Region) {
        let mut pending: Vec<u64> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::default();
        let push_if_box = |w: u64, pending: &mut Vec<u64>| {
            if let ConsWord::Boxed(boxed_word) = classify_word(w) {
                pending.push(boxed_word);
            }
        };
        for r in roots {
            push_if_box(slot_word(r), &mut pending);
        }
        for i in 0..to.len() {
            let cell = to.cell_at(i).expect("cell within extent");
            // SAFETY: live to-space cell; read-only word copies.
            let (h, t) = unsafe { (cell.head_word(), cell.tail_word()) };
            push_if_box(h, &mut pending);
            push_if_box(t, &mut pending);
        }
        while let Some(w) = pending.pop() {
            let addr = boxed_word_addr(w);
            if !seen.insert(addr) {
                continue;
            }
            // SAFETY: `w` is a live boxed word the test owns; null its interior
            // slots (no Drop runs on the old word, which addresses a region cell
            // the region owns), enqueueing any nested box first.
            unsafe {
                visit_boxed_interior_slots(w, &mut |slot| {
                    let sw = slot_word(slot);
                    push_if_box(sw, &mut pending);
                    rewrite_slot(slot, slot_word(&Term::nil()));
                });
                // Now the box holds only immediates -- reconstitute + drop it,
                // freeing the `Box<Boxed>` RAII storage with no dangling interior.
                drop(from_word(w));
            }
        }
    }

    #[test]
    fn list_in_tuple_survives_and_is_rewritten() {
        // {ok, [1,2,3]} -- the list cells in from-space, the tuple Box-owned.
        let mut from = Region::new();
        let mut to = Region::new();
        let list = from_list_term(&[1, 2, 3], &mut from);
        let mut tuple = Term::tuple(vec![Term::int(0), list]);
        let word_before = slot_word(&tuple);

        cheney_collect([&mut tuple], &mut to);

        // The box's address (word) is unchanged -- the tuple was not moved.
        assert_eq!(slot_word(&tuple), word_before, "the tuple box is not moved");
        // The list relocated: 3 cells now in to-space.
        assert_eq!(to.len(), 3, "the interior list's 3 cells evacuated");
        // The interior list is intact and value-identical.
        let elems = tuple.as_tuple().expect("tuple");
        assert_eq!(elems[0].as_int(), Some(0));
        assert_eq!(collect_ints(slot_word(&elems[1])), vec![1, 2, 3]);

        reclaim_test_boxes(&[&tuple], &to);
        std::mem::forget(tuple); // its interior is detached; the box is dropped
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn list_in_sorted_map_value() {
        // #{1 => [7,8]} -- a small (SortedMap) map whose value is an arena list.
        let mut from = Region::new();
        let mut to = Region::new();
        let val = from_list_term(&[7, 8], &mut from);
        let mut map = Term::map_from_pairs(vec![(Term::int(1), val)]);

        cheney_collect([&mut map], &mut to);

        assert_eq!(to.len(), 2, "the map value's 2 list cells evacuated");
        // The value is intact and the sort order (one key) is trivially preserved.
        let view = map.view();
        let ReprView::Map(sm) = view else {
            panic!("small map projects as Map");
        };
        let entries = sm.as_slice();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0.as_int(), Some(1));
        assert_eq!(collect_ints(slot_word(&entries[0].1)), vec![7, 8]);

        reclaim_test_boxes(&[&map], &to);
        std::mem::forget(map);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn nested_boxed_recursion() {
        // {ok, [{a, [1,2]}, {b, [3,4]}]} -- tuple -> list -> cell-head tuple ->
        // list. Every interior list must relocate and the whole term stay
        // value-identical. We build the inner structure entirely in from-space
        // cells where it is a list, and use Box-RAII tuples for the boxed nodes.
        let mut from = Region::new();
        let mut to = Region::new();

        // Inner lists [1,2] and [3,4] in from-space.
        let l12 = from_list_term(&[1, 2], &mut from);
        let l34 = from_list_term(&[3, 4], &mut from);
        // {a, [1,2]} and {b, [3,4]} (atoms stood in by ints for simplicity).
        let pair0 = Term::tuple(vec![Term::int(100), l12]);
        let pair1 = Term::tuple(vec![Term::int(200), l34]);
        // The outer list [pair0, pair1] in from-space: its cells' heads are the
        // boxed tuples.
        let nil = into_word(Term::nil());
        let c1 = from.bump(slot_word(&pair1), nil);
        let c0 = from.bump(slot_word(&pair0), c1.retag_word());
        // The tuples' words now alias from-space-referenced boxes owned by pair0
        // / pair1; forget those `Term`s so the cons cells own the box words and
        // we do not double-account. (The Box<Boxed> stays alive via the words in
        // the cons cells.)
        std::mem::forget(pair0);
        std::mem::forget(pair1);
        let outer_list = root_of(c0.retag_word());
        let mut tuple = Term::tuple(vec![Term::int(0), outer_list]);

        cheney_collect([&mut tuple], &mut to);

        // Cells evacuated: outer list (2) + [1,2] (2) + [3,4] (2) = 6.
        assert_eq!(to.len(), 6, "outer list + both inner lists evacuated");
        // Walk and verify value-identity.
        let elems = tuple.as_tuple().expect("tuple");
        assert_eq!(elems[0].as_int(), Some(0));
        let outer = &elems[1];
        let (h0, t0) = outer.as_cons().expect("outer cons");
        let p0 = h0.as_tuple().expect("pair0 tuple");
        assert_eq!(p0[0].as_int(), Some(100));
        assert_eq!(collect_ints(slot_word(&p0[1])), vec![1, 2]);
        let (h1, _t1) = t0.as_cons().expect("second outer cons");
        let p1 = h1.as_tuple().expect("pair1 tuple");
        assert_eq!(p1[0].as_int(), Some(200));
        assert_eq!(collect_ints(slot_word(&p1[1])), vec![3, 4]);

        reclaim_test_boxes(&[&tuple], &to);
        std::mem::forget(tuple);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn shared_boxed_head_evacuated_once() {
        // SE-9 (design section 9.9.4): two lists share ONE tuple head. The
        // tuple's interior cons cells must be copied exactly once (not once per
        // sharer) and the second walk of the shared box must not re-evacuate its
        // already-rewritten to-space interior cons.
        let mut from = Region::new();
        let mut to = Region::new();

        // The shared inner list [5,6] and the shared tuple {shared, [5,6]}.
        let inner = from_list_term(&[5, 6], &mut from);
        let shared_tuple = Term::tuple(vec![Term::int(42), inner]);
        let shared_word = slot_word(&shared_tuple);

        // Two from-space lists A=[shared_tuple | nil], B=[shared_tuple | nil],
        // both with the SAME tuple word as head.
        let nil = into_word(Term::nil());
        let a = from.bump(shared_word, nil);
        let b = from.bump(shared_word, nil);
        // The box is now referenced by two cons heads; forget the owning `Term`
        // so it is not double-freed (the box stays alive via the words).
        std::mem::forget(shared_tuple);
        let mut root_a = root_of(a.retag_word());
        let mut root_b = root_of(b.retag_word());

        let boxed_allocations = cheney_collect([&mut root_a, &mut root_b], &mut to);

        // Cells in to-space: A's cell + B's cell + the shared [5,6] = 4 (NOT 5).
        // The shared tuple's interior list is copied ONCE despite two arrivals.
        assert_eq!(
            to.len(),
            4,
            "shared box's interior list copied once (SE-9), not per sharer"
        );
        assert_eq!(boxed_allocations, 1, "the shared tuple is visited once");

        // Both lists' heads are the SAME tuple box word (the box was not moved).
        let term_a = root_of(slot_word(&root_a));
        let term_b = root_of(slot_word(&root_b));
        let (ha, _) = term_a.as_cons().unwrap();
        let (hb, _) = term_b.as_cons().unwrap();
        assert_eq!(
            slot_word(ha),
            slot_word(hb),
            "both lists share the identical (unmoved) tuple box"
        );
        // The shared tuple's interior list is intact and value-identical.
        assert_eq!(
            collect_ints(slot_word(&ha.as_tuple().unwrap()[1])),
            vec![5, 6]
        );
        std::mem::forget(term_a);
        std::mem::forget(term_b);

        // The shared tuple box is owned via both to-space cons heads; reclaim it
        // once (the sweep dedups by address).
        reclaim_test_boxes(&[&root_a, &root_b], &to);
        std::mem::forget(root_a);
        std::mem::forget(root_b);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn fun_env_list_survives() {
        // A FunClosure whose captured env holds an arena list.
        use dreamvm_term::{AtomIndex, FunClosure, FunKind};
        let mut from = Region::new();
        let mut to = Region::new();
        let env_list = from_list_term(&[9, 9, 9], &mut from);
        let closure = FunClosure {
            module: AtomIndex::pack("m".parse().expect("atom"), 0, 0),
            function: AtomIndex::pack("f".parse().expect("atom"), 0, 0),
            arity: 0,
            fun_label: 0,
            env: vec![Term::int(1), env_list],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        };
        let mut f = Term::fun(closure);

        cheney_collect([&mut f], &mut to);

        assert_eq!(to.len(), 3, "the env list's 3 cells evacuated");
        // The env list is intact (read via the ReprView::Fun projection).
        let view = f.view();
        let ReprView::Fun(c) = view else {
            panic!("fun projects as Fun");
        };
        assert_eq!(c.env[0].as_int(), Some(1));
        assert_eq!(collect_ints(slot_word(&c.env[1])), vec![9, 9, 9]);

        reclaim_test_boxes(&[&f], &to);
        std::mem::forget(f);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    fn hamt_map_interior_is_off_heap_and_untouched() {
        // The HamtMap off-heap decision (design section 9.9.2): a > 32-entry map
        // has off-heap (pool/Box) interiors, never arena-resident, so the trace
        // never evacuates anything for it and never rewrites a shared node. Here
        // the map's values are immediate ints (the off-heap promotion is C2 work;
        // at C1.5 nothing is arena-resident anyway), so we assert the GC leaves
        // the map value-identical and a clone still shares unchanged.
        let mut to = Region::new();
        let pairs: Vec<(Term, Term)> = (0..40i64)
            .map(|n| (Term::int(n), Term::int(n * 10)))
            .collect();
        let mut map = Term::map_from_pairs(pairs);
        assert!(
            matches!(map.view(), ReprView::HamtMap(_)),
            "a 40-entry map is a HamtMap"
        );
        let before = map.clone();

        cheney_collect([&mut map], &mut to);

        assert_eq!(to.len(), 0, "a HamtMap has no arena interior to evacuate");
        assert_eq!(map, before, "the HamtMap is value-identical post-GC");
        // A clone still shares (no aliasing rewrite occurred).
        let cloned = map.clone();
        assert_eq!(map, cloned);
        to.bulk_reclaim();
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        // The boxed-recursion axis (counterpart to the deep-SPINE test): a term
        // nested ~10k boxed-deep must not overflow the Rust stack. Build
        // {{{...{leaf_list}...}}} as nested single-element tuples whose innermost
        // element is an arena list. (10k is the section-9.9.3 figure; the
        // recursion descends structural nesting depth, not spine length.)
        const DEPTH: usize = 10_000;
        let mut from = Region::new();
        let mut to = Region::new();
        let leaf = from_list_term(&[1, 2], &mut from);
        let mut nested = Term::tuple(vec![leaf]);
        for _ in 0..DEPTH {
            nested = Term::tuple(vec![nested]);
        }

        cheney_collect([&mut nested], &mut to);

        // The single leaf list (2 cells) evacuated; no overflow.
        assert_eq!(to.len(), 2, "the deeply-nested leaf list evacuated");
        // Reclaim the 10k-deep box chain iteratively (the sweep's work-stack does
        // not overflow either).
        reclaim_test_boxes(&[&nested], &to);
        std::mem::forget(nested);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    // -- C3: the `Arc<Boxed>` refcount obligations (design section 9.11.5) -------
    //
    // These exercise the boxed-from-cons lifetime hole the `Arc` swap closes
    // (9.11.1): a boxed payload referenced by a cons head that is word-copy-shared
    // (cons `Clone` is a word copy under the flip) or duplicated by the Cheney
    // 16-byte cell copy must NOT be freed while any reference survives. They are
    // the Miri gating bar for C3 -- run under `cargo +nightly miri test -p
    // dreamvm-gc --features unsafe-arena`. They assert the SHARED-OWNERSHIP
    // lifetime, which only exists under the flip, so they are `unsafe-arena`-gated.
    //
    // Under the flip, `Term::resource(...)` / `Term::tuple(...)` allocate an
    // `Arc<Boxed>` (strong_count 1); a `Term::clone()` bumps the SAME `Arc`. We
    // place the cloned word into a from-space cons head via `into_raw_forget` (the
    // cell now OWNS that strong reference, exactly as the live `cons_alloc` does)
    // so `reclaim_dead` drops it through `from_word` -> `Term::Drop` -> the `Arc`
    // decrement. The negative-control (flip OFF) is the existing `Box`-RAII model;
    // these obligations are about the refcounted lifetime, so they are flip-gated.

    /// A minimal `ErasedResource` whose destructor observation lives in a SHARED
    /// `Arc<AtomicUsize>` close-counter, NOT in the resource itself -- so a test
    /// can observe close/free events WITHOUT holding an inner-`ResourceRef` `Arc`
    /// (which would inflate `strong_count()` and block the hook's inner gate).
    /// Mirrors `hook.rs::CountingResource`.
    #[cfg(feature = "unsafe-arena")]
    struct CloseFlagResource {
        closed: std::sync::atomic::AtomicBool,
        closes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[cfg(feature = "unsafe-arena")]
    impl dreamvm_term::ErasedResource for CloseFlagResource {
        fn is_closed(&self) -> bool {
            self.closed.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn force_close(&self) {
            // Idempotent: count the first close only (matches `ResourceInner`).
            if !self.closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                self.closes
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// Move a boxed/cons `Term`'s word into a from-space cell as `head`, with
    /// `tail`, transferring its strong reference to the cell (the cell's word now
    /// holds the reference; the `Term`'s `Drop` is suppressed via `forget`, the
    /// same ownership transfer `cons_alloc`'s `into_raw_forget` performs but using
    /// only the `pub` cross-crate seam `slot_word` + `forget`).
    #[cfg(feature = "unsafe-arena")]
    fn bump_owning(region: &mut Region, head: Term, tail_word: u64) -> ConsPtr {
        let hw = slot_word(&head);
        std::mem::forget(head);
        region.bump(hw, tail_word)
    }

    /// A `ResourceDropHook` mirroring the production `ForceCloseResourceDropHook`
    /// last-reference gate (the TWO-layer `Arc` gate, SE-12): close only when this
    /// dropped term is the last OUTER `Arc<Boxed>` holder AND the inner
    /// `ResourceRef` is unique. This is the contract `reclaim_dead` honours.
    #[cfg(feature = "unsafe-arena")]
    struct CloseOnDrop;

    #[cfg(feature = "unsafe-arena")]
    impl ResourceDropHook for CloseOnDrop {
        fn on_term_dropped(&self, t: &Term) {
            if let ReprView::Resource(r) = t.view()
                && t.boxed_strong_count() == 1
                && r.strong_count() == 1
            {
                r.close();
            }
        }
    }

    /// Build a `Term::resource` over a fresh `CloseFlagResource`, returning the
    /// term and a SHARED close-counter the test can observe WITHOUT holding an
    /// inner-`ResourceRef` `Arc` (so the inner `strong_count()` reflects only the
    /// genuine holders, exactly as production sockets do).
    #[cfg(feature = "unsafe-arena")]
    fn resource_term() -> (Term, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let closes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let inner: std::sync::Arc<dyn dreamvm_term::ErasedResource> =
            std::sync::Arc::new(CloseFlagResource {
                closed: std::sync::atomic::AtomicBool::new(false),
                closes: std::sync::Arc::clone(&closes),
            });
        let rref = dreamvm_term::ResourceRef::from_erased(inner, "test::CloseFlagResource");
        (Term::resource(rref), closes)
    }

    #[cfg(feature = "unsafe-arena")]
    fn closes_count(c: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> usize {
        c.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn shared_box_survives_a_siblings_drop() {
        // Two cons cells share ONE `Arc<Boxed::Resource>` (word-copy share via the
        // outer-`Arc` clone). One cell is dead (un-forwarded -> reclaimed by
        // `reclaim_dead`), one is rooted (forwarded -> survives). After the GC, the
        // resource must NOT be closed (the outer strong_count went 2 -> 1, never
        // zero) and the surviving cell's deref must be sound.
        let mut from = Region::new();
        let mut to = Region::new();

        let (res, closes) = resource_term();
        // Two references to the SAME box: the original + a clone (outer Arc -> 2).
        // The clone SHARES the box (an outer-`Arc` bump), it does NOT clone the
        // inner `ResourceRef` -- so the inner count stays 1.
        let res2 = res.clone();
        assert_eq!(
            res2.boxed_strong_count(),
            2,
            "the clone shares the box (Arc 2)"
        );

        // Dead cell D = [res | nil] (NOT rooted -> never forwarded -> reclaimed).
        let nil = into_word(Term::nil());
        let dead = bump_owning(&mut from, res, nil);
        // Live cell L = [res2 | nil], rooted.
        let live = bump_owning(&mut from, res2, into_word(Term::nil()));
        let mut root_live = root_of(live.retag_word());
        // The dead cell's word is not rooted; drop the transient handle to it.
        let dead_word = dead.retag_word();
        let _ = dead_word;

        cheney_collect([&mut root_live], &mut to);
        // The live cell relocated (1 cell); the dead cell stayed in from-space.
        assert_eq!(to.len(), 1, "only the live cell forwarded");

        // Reclaim the dead from-space cell: its `res` head is dropped through the
        // hook. The box's outer Arc was 2, so at hook time `boxed_strong_count`
        // is 2 -> the last-reference gate FAILS -> the resource is NOT closed; the
        // drop decrements the outer Arc 2 -> 1, the surviving cell keeps it alive.
        reclaim_dead(&from, Some(&CloseOnDrop));
        assert_eq!(
            closes_count(&closes),
            0,
            "shared resource must survive a sibling cell's reclamation (Arc 2 -> 1)"
        );

        // The surviving cell's resource head is still sound and value-present.
        let term_live = root_of(slot_word(&root_live));
        let (h, _t) = term_live.as_cons().expect("live cons");
        assert!(
            matches!(h.view(), ReprView::Resource(r) if !r.is_closed()),
            "the rooted cell's shared resource deref is sound and not closed"
        );
        // The surviving cell is now the SOLE outer holder (Arc 1).
        assert_eq!(
            h.boxed_strong_count(),
            1,
            "the survivor is the last box holder"
        );
        std::mem::forget(term_live);

        // Now the live cell dies too: drop its surviving reference (the to-space
        // cell head). It is the last outer holder AND the inner ResourceRef is
        // unique, so the hook fires force_close exactly once (strong 1 -> 0).
        // SAFETY: `to`'s sole live cell head is the last `Arc` reference; take and
        // drop it through the hook exactly once.
        let to_cell = to.cell_at(0).expect("the forwarded cell");
        let head_word = unsafe { to_cell.head_word() };
        let last = root_of(head_word);
        CloseOnDrop.on_term_dropped(&last);
        drop(last); // last outer Arc reference -> the Boxed::Resource frees
        assert_eq!(
            closes_count(&closes),
            1,
            "the LAST reference's drop fires force_close exactly once (strong 1 -> 0)"
        );

        std::mem::forget(root_live);
        from.bulk_reclaim();
        // `to`'s head was consumed above; null it so bulk_reclaim does not re-read.
        // SAFETY: overwrite the consumed head with an immediate nil word.
        unsafe {
            to.cell_at(0)
                .expect("cell")
                .set_head_word(into_word(Term::nil()));
        }
        to.bulk_reclaim();
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn boxed_skip_never_swallows_a_resource_reclaim() {
        // The `reclaim_dead` boxed-head skip (lead 1) must fire ONLY when the
        // region provably holds no boxed word. Here a region mixes many pure-list
        // dead cells (int head, cons/nil tail -- which alone would leave
        // `saw_destructor_word` false and take the skip) with ONE dead cell whose
        // head is a resource (boxed). The flag must be TRUE, the skip must NOT fire, and
        // the resource MUST be closed -- proving the flag catches the boxed cell
        // and the skip never leaks a real reclaim.
        let mut from = Region::new();

        // A run of pure-list dead cells: [i | nil], all un-rooted -> dead.
        let nil = into_word(Term::nil());
        for i in 0..64i64 {
            from.bump(into_word(Term::int(i)), nil);
        }
        // The one boxed cell: [resource | nil], also dead. This flips the flag.
        let (res, closes) = resource_term();
        assert_eq!(res.boxed_strong_count(), 1, "sole holder is the dead cell");
        bump_owning(&mut from, res, nil);
        for i in 64..128i64 {
            from.bump(into_word(Term::int(i)), nil);
        }

        assert!(
            from.saw_destructor_word(),
            "a region with a boxed head must report destructor work"
        );

        // Nothing was forwarded (no collection ran / nothing rooted), so every
        // cell is dead. The skip must NOT fire; the resource head is reclaimed.
        reclaim_dead(&from, Some(&CloseOnDrop));
        assert_eq!(
            closes_count(&closes),
            1,
            "the dead resource cell is reclaimed despite 128 pure-list siblings \
             -- the boxed-head skip did not wrongly fire"
        );

        from.bulk_reclaim();
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn destructor_skip_never_swallows_a_shared_cons_reference() {
        let mut from = Region::new();
        let closes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let inner: std::sync::Arc<dyn dreamvm_term::ErasedResource> =
            std::sync::Arc::new(CloseFlagResource {
                closed: std::sync::atomic::AtomicBool::new(false),
                closes,
            });
        let weak = std::sync::Arc::downgrade(&inner);
        let source = Term::cons(
            Term::resource(dreamvm_term::ResourceRef::from_erased(
                inner,
                "test::CloseFlagResource",
            )),
            Term::nil(),
        );
        let shared = OffHeapTerm::detach(&source).into_term();
        drop(source);

        // The arena cell owns the only detached-cons reference. Its head is a
        // cons word rather than a boxed word, but releasing that cons must drop
        // the resource in its transitive closure.
        bump_owning(&mut from, shared, into_word(Term::nil()));
        assert!(
            from.saw_destructor_word(),
            "a shared cons word must arm dead-cell destructor processing"
        );
        assert!(weak.upgrade().is_some());

        reclaim_dead(&from, None);

        assert!(
            weak.upgrade().is_none(),
            "reclaiming the dead arena cell must release its shared-cons graph"
        );
        from.bulk_reclaim();
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn boxed_skip_fires_on_a_pure_list_region() {
        // The positive case: a region built entirely of integer-element cons
        // cells reports no destructor words, so reclaim_dead takes the skip. There
        // is nothing boxed to free, so the skip is trivially correct; we assert
        // the flag stays false (the skip is actually reached) and reclaim_dead is
        // a no-op that leaves the region readable.
        let mut from = Region::new();
        let nil = into_word(Term::nil());
        let mut tail = nil;
        for i in 0..100i64 {
            tail = from.bump(into_word(Term::int(i)), tail).retag_word();
        }
        assert!(
            !from.saw_destructor_word(),
            "a pure integer-list region must report no destructor work"
        );
        // Skip path: no hook can fire (nothing boxed), no panic, region intact.
        reclaim_dead(&from, Some(&CloseOnDrop));
        assert_eq!(
            from.len(),
            100,
            "reclaim_dead skip left the region untouched"
        );
        from.bulk_reclaim();
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn interior_rewrite_on_a_refcount_gt_1_box() {
        // Two cons cells share an `Arc<Boxed::Tuple([cons]))>`; a GC relocates the
        // interior cons. BOTH cells must see the rewritten to-space interior (they
        // point at the SAME `Arc` payload) and the interior must not double-
        // evacuate (the SE-9 visited-set + shared-`Arc` idempotence).
        let mut from = Region::new();
        let mut to = Region::new();

        // The shared tuple {42, [5,6]} with an arena-interior list. Outer Arc -> 1.
        let inner = from_list_term(&[5, 6], &mut from);
        let shared_tuple = Term::tuple(vec![Term::int(42), inner]);
        // A clone bumps the SAME outer Arc to 2 (word-identical share).
        let shared_clone = shared_tuple.clone();
        assert_eq!(
            slot_word(&shared_tuple),
            slot_word(&shared_clone),
            "the clone shares the identical Arc<Boxed> word (intra-process share)"
        );

        // Two from-space lists A=[tuple|nil], B=[tuple-clone|nil].
        let nil = into_word(Term::nil());
        let a = bump_owning(&mut from, shared_tuple, nil);
        let b = bump_owning(&mut from, shared_clone, into_word(Term::nil()));
        let mut root_a = root_of(a.retag_word());
        let mut root_b = root_of(b.retag_word());

        cheney_collect([&mut root_a, &mut root_b], &mut to);

        // to-space: A's cell + B's cell + the shared [5,6] copied ONCE = 4.
        assert_eq!(
            to.len(),
            4,
            "shared box interior list copied once despite two referrers"
        );

        // BOTH cells' heads are the identical (unmoved) shared tuple box word, and
        // BOTH observe the rewritten interior pointing into to-space, value-intact.
        let term_a = root_of(slot_word(&root_a));
        let term_b = root_of(slot_word(&root_b));
        let (ha, _) = term_a.as_cons().unwrap();
        let (hb, _) = term_b.as_cons().unwrap();
        assert_eq!(
            slot_word(ha),
            slot_word(hb),
            "both cells share the identical Arc<Boxed::Tuple> (unmoved)"
        );
        assert_eq!(
            collect_ints(slot_word(&ha.as_tuple().unwrap()[1])),
            vec![5, 6]
        );
        assert_eq!(
            collect_ints(slot_word(&hb.as_tuple().unwrap()[1])),
            vec![5, 6]
        );
        std::mem::forget(term_a);
        std::mem::forget(term_b);

        // Reclaim: the shared tuple is owned via TWO to-space cell heads (the outer
        // Arc is 2). Drop each surviving reference exactly once; the box frees on
        // the second (strong 2 -> 1 -> 0), once.
        for i in 0..to.len() {
            let cell = to.cell_at(i).expect("cell");
            // SAFETY: a live to-space cell; reconstitute and drop its head/tail
            // references exactly once each.
            unsafe {
                let (hw, tw) = (cell.head_word(), cell.tail_word());
                drop(root_of(hw));
                drop(root_of(tw));
            }
        }
        std::mem::forget(root_a);
        std::mem::forget(root_b);
        from.bulk_reclaim();
        to.bulk_reclaim();
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn last_reference_fires_the_hook_exactly_once() {
        // A single `Arc<Boxed::Resource>` referenced by one dead cell (outer Arc
        // 1, inner ResourceRef unique). After `reclaim_dead`, the resource closes
        // exactly once (the two-layer gate both at floor, SE-12); the outer
        // `Arc<Boxed>` reaching zero drops the `Boxed::Resource`, dropping the
        // inner `ResourceRef`.
        let mut from = Region::new();

        let (res, closes) = resource_term();
        let nil = into_word(Term::nil());
        let dead = bump_owning(&mut from, res, nil);
        let _ = dead.retag_word(); // not rooted

        // No live roots; the cell is dead. Reclaim fires the hook exactly once.
        reclaim_dead(&from, Some(&CloseOnDrop));
        assert_eq!(
            closes_count(&closes),
            1,
            "the sole reference's drop fires force_close exactly once (SE-12 compose)"
        );
        from.bulk_reclaim();
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn no_cross_boundary_arc_share() {
        // `deep_copy_word` (the cross-process / ETS / cross-sched copy path) must
        // produce an INDEPENDENT box, NOT an `Arc` share (SE-10). A boxed tuple
        // deep-copied yields a DISTINCT pointer, and dropping the copy does not
        // affect the original's resource. This is the soundness linchpin: an `Arc`
        // must never cross a heap boundary, else two processes observe one box.
        let (res, closes) = resource_term();
        let original = Term::tuple(vec![Term::int(7), res]);

        // The cross-boundary copy (the real `Term::copy_into` -> `deep_copy_word`
        // body, the message-send / ETS / cross-sched path). It must NOT bump the
        // original's outer Arc -- it deep-copies into an INDEPENDENT box.
        let copy = original.copy_into(&mut dreamvm_term::Arena::off_heap());

        // The OUTER tuple boxes are DISTINCT allocations (no Arc share, SE-10), so
        // each names a separate `Arc<Boxed>` -- the original's outer count is 1.
        assert_ne!(
            slot_word(&original),
            slot_word(&copy),
            "deep_copy produces an INDEPENDENT outer box, not an Arc share (SE-10)"
        );
        assert_eq!(
            original.boxed_strong_count(),
            1,
            "the original's outer Arc was NOT bumped by the cross-boundary copy"
        );
        assert_eq!(
            copy.boxed_strong_count(),
            1,
            "the copy is its own outer box"
        );
        // The interior resource boxes are likewise distinct outer allocations.
        let orig_res_word = slot_word(&original.as_tuple().expect("tuple")[1]);
        let copy_res_word = slot_word(&copy.as_tuple().expect("tuple")[1]);
        assert_ne!(
            orig_res_word, copy_res_word,
            "the interior resource is an independent box in the copy (SE-10)"
        );

        // Dropping the COPY frees only the copy's outer boxes; the original's boxes
        // and its resource stay intact (no cross-box Arc aliasing). The inner
        // `ResourceRef` is shared (a `ResourceRef::clone`), so neither drop closes
        // it while the other holder lives -- closes stays 0.
        drop(copy);
        assert_eq!(
            closes_count(&closes),
            0,
            "dropping the copy must not close a resource the original still holds"
        );
        let orig_elems = original.as_tuple().expect("tuple");
        assert!(
            matches!(orig_elems[1].view(), ReprView::Resource(r) if !r.is_closed()),
            "the original's box is independent and intact after the copy drops"
        );
        drop(original);
    }

    /// One collection must not cost O(live cells x slabs).
    ///
    /// `cheney_collect_regions` consults its from-space predicate once per cons
    /// word the scan touches, and a region holds one slab per
    /// `REGION_SLAB_CELLS` cells. Testing membership by walking the slab ranges
    /// therefore makes a single collection quadratic in the live set, which is
    /// invisible on the small heaps most tests build and fatal on a real one:
    /// `binary_SUITE`'s iolist cases retain tens of millions of cons cells, and
    /// there DREAM sat at 100% CPU inside `evacuate_word` for minutes at a time.
    ///
    /// The consequence is worse than slowness. A collection is a plain Rust loop
    /// with no reduction accounting and no yield point, so for its whole duration
    /// nothing else on that scheduler thread runs: `receive after`, timers,
    /// a supervisor's shutdown timeout and Common Test's four-minute timetrap all
    /// stall behind it. A VM that cannot be preempted out of its own collector
    /// cannot honour any of those, which `docs/stewardship/resilience.md` requires
    /// it to.
    ///
    /// The assertion is a wall-clock ceiling because the defect is a complexity
    /// class rather than a value: at this size the sorted search finishes in tens
    /// of milliseconds and the linear walk takes tens of seconds, so any threshold
    /// between them separates them unambiguously on any host. The ceiling is set
    /// far above the honest cost and far below the defective one, and it is a
    /// ceiling rather than a hang so that a recurrence FAILS instead of wedging
    /// the test binary.
    #[test]
    fn one_collection_does_not_walk_every_slab_per_cons_word() {
        // The cost the test is bounding is cells x slabs, so the cheap axis to
        // push is SLABS. `with_slab_cells` exists for exactly this: eight cells
        // per slab turns half a million cells -- 8 MB, not the hundreds of
        // megabytes a default 4096-cell slab would need for the same slab count
        // -- into sixty thousand slabs, the granularity a process retaining tens
        // of millions of cells reaches in production.
        const SLAB_CELLS: usize = 8;
        const CELLS: usize = 500_000;
        // Two orders of magnitude above the honest cost and well under the
        // linear walk's, so neither a slow host nor a fast one can flip it.
        const CEILING: std::time::Duration = std::time::Duration::from_secs(5);

        let mut young = Region::with_slab_cells(SLAB_CELLS);
        let mut word = into_word(Term::nil());
        for value in 0..CELLS {
            word = cons_in(value as i64, word, &mut young);
        }
        let mut root = unsafe { from_word(word) };
        let mut old = Region::new();

        let started = std::time::Instant::now();
        cheney_collect_regions([&mut root], &[&young], &mut old);
        let took = started.elapsed();

        assert_eq!(old.len(), CELLS, "every live cell is promoted");
        assert!(
            took < CEILING,
            "one minor collection over {CELLS} cells took {took:?}, over the \
             {CEILING:?} ceiling: the from-space predicate is walking every slab \
             per cons word again, which makes collection quadratic in the live \
             set and unpreemptible for its whole duration"
        );
    }
}
