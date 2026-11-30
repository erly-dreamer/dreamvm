//! Copying literals out of a literal area that is being released, as OTP's
//! `erts_garbage_collect_literals` (erl_gc.c) and `handle_cla`
//! (erl_proc_sig_queue.c) do.
//!
//! Literal blocks are self-contained ([`crate::literal_pool`]), so a copy of a literal
//! object follows every literal pointer it reaches. A binary too large for a heap
//! binary (`ERL_ONHEAP_BINARY_LIMIT`) is stored inline in the pool, as module literals
//! are; a copy makes it an off-heap binary again, sharing one payload per block, as
//! OTP's copies share the area's refc binary.

use std::collections::{HashMap, HashSet};

use dreamvm_core_word::{
    HDR_COLD_HANDLE, HDR_HEAP_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG,
    TAG_CONS, TAG_HEADER, TAG_MASK,
};

use crate::cold_resources::{ColdRef, cold_handle_key};
use crate::literal_pool::{ActiveLiteralArea, LiteralBinCache};
use crate::region::{RegionOwner, decode_header_layout, ensure_proc_vec_space};

/// The largest binary OTP keeps on a process heap (`ERL_ONHEAP_BINARY_LIMIT`).
const ONHEAP_BINARY_LIMIT: usize = 64;

/// Words of process state a `copy_literals` check scans per reduction
/// (`ERTS_CLA_SCAN_WORDS_PER_RED`, global.h).
pub const CLA_SCAN_WORDS_PER_RED: usize = 512;

#[inline(always)]
fn is_literal_ptr(w: RawWord) -> bool {
    w.is_direct_ptr() && w.ptr_space() == SPACE_LITERAL
}

/// `w` with a literal pointer moved by `delta` words.
#[inline(always)]
#[must_use]
pub fn shift_literal_ptr(w: RawWord, delta: usize) -> RawWord {
    if is_literal_ptr(w) {
        RawWord::direct(w.tag(), SPACE_LITERAL, w.ptr_index() + delta)
    } else {
        w
    }
}

/// Moves every literal pointer in `block`, a run of literal objects addressed from
/// `0`, by `delta` words. `block` must be laid out object by object, as the pool's
/// blocks are: a word that is not a header starts a cons cell.
pub fn shift_literal_block(block: &mut [RawWord], delta: usize) {
    let mut at = 0;
    while at < block.len() {
        let w0 = block[at];
        if (w0.0 & TAG_MASK) != TAG_HEADER {
            let end = (at + 2).min(block.len());
            for slot in &mut block[at..end] {
                *slot = shift_literal_ptr(*slot, delta);
            }
            at += 2;
            continue;
        }
        let Some(layout) = decode_header_layout(w0.0) else {
            at += 1;
            continue;
        };
        for off in layout.traced_start..layout.traced_end {
            if let Some(slot) = block.get_mut(at + off) {
                *slot = shift_literal_ptr(*slot, delta);
            }
        }
        at += layout.total_words.max(1);
    }
}

/// Where the words of a literal block come from: a snapshot holding it, with the
/// block's cold-handle carriers and shared binary payloads.
#[derive(Clone, Copy)]
pub struct LiteralSource<'a> {
    pub words: &'a [RawWord],
    pub cold: &'a [ColdRef],
    pub bins: &'a LiteralBinCache,
}

impl<'a> LiteralSource<'a> {
    /// The source for `area`.
    #[must_use]
    pub fn of_area(area: &'a ActiveLiteralArea) -> Self {
        Self {
            words: &area.snapshot,
            cold: &area.cold,
            bins: &area.bins,
        }
    }
}

/// The heap generation a copy lands in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyTarget {
    /// The young heap. With `charge`, an off-heap binary counts toward the young
    /// virtual binary heap at once.
    Young { charge: bool },
    /// The old heap, where a literal-area collection puts its copies.
    Old,
}

fn alloc_words(dst: &mut RegionOwner, target: CopyTarget, words: &[RawWord]) -> usize {
    match target {
        CopyTarget::Young { .. } => {
            let at = dst.alloc_young(words.len());
            dst.young[at..at + words.len()].copy_from_slice(words);
            at
        }
        CopyTarget::Old => {
            let old_top = dst.old_top;
            let old_vec = dst.old.make_owned_mut(old_top);
            ensure_proc_vec_space(old_vec, old_top, words.len());
            let at = old_top;
            old_vec[at..at + words.len()].copy_from_slice(words);
            dst.old_top = at + words.len();
            at
        }
    }
}

fn target_space(target: CopyTarget) -> usize {
    match target {
        CopyTarget::Young { .. } => SPACE_YOUNG,
        CopyTarget::Old => SPACE_OLD,
    }
}

fn target_words(dst: &RegionOwner, target: CopyTarget) -> &[RawWord] {
    match target {
        CopyTarget::Young { .. } => &dst.young[..dst.young_top],
        CopyTarget::Old => &dst.old[..dst.old_top],
    }
}

fn target_words_mut(dst: &mut RegionOwner, target: CopyTarget) -> &mut [RawWord] {
    match target {
        CopyTarget::Young { .. } => &mut dst.young[..dst.young_top],
        CopyTarget::Old => {
            let old_top = dst.old_top;
            &mut dst.old.make_owned_mut(old_top)[..old_top]
        }
    }
}

/// Places a copy of the one literal object `w` names on `dst`, its fields still naming
/// literals, or returns `w` when it is not a literal pointer.
///
/// `memo` maps a source index to its copy, so it serves one source and one target
/// generation of one heap.
fn place_literal(
    dst: &mut RegionOwner,
    target: CopyTarget,
    src: LiteralSource<'_>,
    w: RawWord,
    memo: &mut Option<&mut HashMap<usize, RawWord>>,
) -> RawWord {
    if !is_literal_ptr(w) {
        return w;
    }
    let idx = w.ptr_index();
    if let Some(memo) = memo.as_deref()
        && let Some(&done) = memo.get(&idx)
    {
        return done;
    }
    let tag = w.tag();
    let at = if tag == TAG_CONS {
        let pair = [src.words[idx], src.words[idx + 1]];
        alloc_words(dst, target, &pair)
    } else {
        let hdr = src.words[idx];
        let layout = decode_header_layout(hdr.0).expect("valid literal object header");
        let obj = &src.words[idx..idx + layout.total_words];
        let byte_len = RawWord::header_payload(hdr.0);
        if copies_off_heap(hdr) {
            let payload = src
                .bins
                .get_or_insert(idx, || heap_bin_bytes(&obj[1..], byte_len));
            let bin_id = dst.bins.alloc_shared_arc(payload);
            match target {
                CopyTarget::Young { charge: true } => dst.note_refc_bin_young(byte_len),
                CopyTarget::Young { charge: false } => {}
                CopyTarget::Old => {
                    dst.bins.mark_promoted_old(bin_id);
                    dst.bin_vheap_old = dst.bin_vheap_old.saturating_add(byte_len);
                }
            }
            alloc_words(
                dst,
                target,
                &[RawWord::refc_bin_header(byte_len), RawWord(bin_id as u64)],
            )
        } else {
            if hdr.0 & HDR_SUBTAG_MASK == HDR_COLD_HANDLE
                && let Some((slot, generation)) = cold_handle_key(obj)
            {
                for carrier in src.cold.iter().filter(|c| {
                    let id = c.id();
                    id.slot_idx == slot && id.generation == generation
                }) {
                    dst.cold.insert_clone(carrier);
                }
                if matches!(target, CopyTarget::Old) {
                    dst.cold.mark_promoted_old(slot, generation);
                }
            }
            alloc_words(dst, target, obj)
        }
    };
    let copy = RawWord::direct(tag, target_space(target), at);
    if let Some(memo) = memo.as_deref_mut() {
        memo.insert(idx, copy);
    }
    copy
}

/// Whether a copy of the literal object with header `hdr` is an off-heap binary: a
/// binary too large for a process heap, which the pool keeps inline.
fn copies_off_heap(hdr: RawWord) -> bool {
    hdr.0 & HDR_SUBTAG_MASK == HDR_HEAP_BIN && RawWord::header_payload(hdr.0) > ONHEAP_BINARY_LIMIT
}

/// The words [`copy_literal_term`] places for `root` out of `words`, under a memo that
/// already holds a copy of each literal in `seen`. Adds the literals it places to
/// `seen`, so the sizes of several roots copied under one memo add up to their copy.
#[must_use]
pub fn literal_copy_words(words: &[RawWord], root: RawWord, seen: &mut HashSet<usize>) -> usize {
    let mut total = 0;
    let mut stack = vec![root];
    while let Some(w) = stack.pop() {
        if !is_literal_ptr(w) || !seen.insert(w.ptr_index()) {
            continue;
        }
        let idx = w.ptr_index();
        if w.tag() == TAG_CONS {
            total += 2;
            stack.extend_from_slice(&words[idx..idx + 2]);
            continue;
        }
        let hdr = words[idx];
        if copies_off_heap(hdr) {
            total += 2;
            continue;
        }
        let layout = decode_header_layout(hdr.0).expect("valid literal object header");
        total += layout.total_words;
        stack.extend_from_slice(&words[idx + layout.traced_start..idx + layout.traced_end]);
    }
    total
}

fn heap_bin_bytes(data: &[RawWord], byte_len: usize) -> Vec<u8> {
    data.iter()
        .flat_map(|w| w.0.to_le_bytes())
        .take(byte_len)
        .collect()
}

/// Copies the literal object `root` names, and every literal object it reaches, out
/// of `src` onto `dst`, returning the copy. With `memo`, objects reached twice are
/// copied once and copies made under the same memo are shared; without, the copy is
/// flat, as `copy_struct` makes it. A `root` that is not a literal pointer is
/// returned as it is.
pub fn copy_literal_term(
    dst: &mut RegionOwner,
    target: CopyTarget,
    src: LiteralSource<'_>,
    root: RawWord,
    mut memo: Option<&mut HashMap<usize, RawWord>>,
) -> RawWord {
    if !is_literal_ptr(root) {
        return root;
    }
    let mut scan = target_words(dst, target).len();
    let copy = place_literal(dst, target, src, root, &mut memo);
    // A breadth-first scan of what this call placed, so deep terms use no recursion.
    while scan < target_words(dst, target).len() {
        let w0 = target_words(dst, target)[scan];
        let (start, end, total) = if (w0.0 & TAG_MASK) == TAG_HEADER {
            let layout = decode_header_layout(w0.0).expect("valid copied literal header");
            (layout.traced_start, layout.traced_end, layout.total_words)
        } else {
            (0, 2, 2)
        };
        for off in start..end {
            let field = target_words(dst, target)[scan + off];
            if is_literal_ptr(field) {
                let placed = place_literal(dst, target, src, field, &mut memo);
                target_words_mut(dst, target)[scan + off] = placed;
            }
        }
        scan += total;
    }
    copy
}

/// Every field of the heap objects reachable from `roots` (young and old, not
/// literals), visited once each, as `(space, index)` of the field.
///
/// Only direct pointers are followed, so the heap must hold no overflow references,
/// as between turns.
fn reachable_fields(
    heap: &RegionOwner,
    roots: &[RawWord],
    mut visit: impl FnMut(usize, usize, RawWord) -> bool,
) {
    let mut seen: HashSet<u64> = HashSet::new();
    let mut stack: Vec<RawWord> = roots
        .iter()
        .copied()
        .filter(|w| w.is_direct_ptr() && w.ptr_space() != SPACE_LITERAL)
        .collect();
    while let Some(w) = stack.pop() {
        if !seen.insert(w.0) {
            continue;
        }
        let space = w.ptr_space();
        let words: &[RawWord] = match space {
            SPACE_YOUNG => &heap.young[..heap.young_top],
            SPACE_OLD => &heap.old[..heap.old_top],
            _ => continue,
        };
        let idx = w.ptr_index();
        let range = if w.tag() == TAG_CONS {
            idx..idx + 2
        } else {
            let Some(layout) = words.get(idx).and_then(|h| decode_header_layout(h.0)) else {
                continue;
            };
            idx + layout.traced_start..idx + layout.traced_end
        };
        for field_idx in range {
            let Some(&field) = words.get(field_idx) else {
                break;
            };
            if !visit(space, field_idx, field) {
                return;
            }
            if field.is_direct_ptr() && field.ptr_space() != SPACE_LITERAL {
                stack.push(field);
            }
        }
    }
}

impl RegionOwner {
    /// Whether anything reachable from `roots` names a literal in `area`
    /// (`erts_check_copy_literals_gc_need`). Unlike OTP, which scans whole heaps, this
    /// follows only live data: a dead reference never makes the process collect.
    #[must_use]
    pub fn references_literal_area(&self, roots: &[RawWord], area: &ActiveLiteralArea) -> bool {
        if roots.iter().any(|&r| area.contains(r)) {
            return true;
        }
        let mut found = false;
        reachable_fields(self, roots, |_, _, field| {
            found = area.contains(field);
            !found
        });
        found
    }

    /// Replaces each reference to `area` inside the unread message `root` with a flat
    /// copy of its own. Returns the message, itself copied if it was such a reference.
    ///
    /// A reference held by an old-heap object gets its copy on the old heap so a minor
    /// collection does not miss it.
    pub fn copy_message_literals(&mut self, root: RawWord, area: &ActiveLiteralArea) -> RawWord {
        let src = LiteralSource::of_area(area);
        if area.contains(root) {
            return copy_literal_term(self, CopyTarget::Young { charge: true }, src, root, None);
        }
        let mut fields: Vec<(usize, usize)> = Vec::new();
        reachable_fields(self, &[root], |space, idx, field| {
            if area.contains(field) {
                fields.push((space, idx));
            }
            true
        });
        for (space, idx) in fields {
            if space == SPACE_OLD {
                let copy = copy_literal_term(self, CopyTarget::Old, src, self.old[idx], None);
                // `idx` is below `old_top`, and the copy only appended past it.
                let written = self.old.write_word(self.old_top, idx, copy);
                debug_assert!(written);
            } else if idx < self.young_mature_limit {
                // Mature young objects (`idx < young_mature_limit`) promote directly to `SPACE_OLD`
                // on the next Minor GC; copying into `SPACE_OLD` preserves the no-remembered-set
                // invariant (`idx < young_mature_limit => child_idx < young_mature_limit`).
                let copy = copy_literal_term(self, CopyTarget::Old, src, self.young[idx], None);
                self.young[idx] = copy;
            } else {
                let copy = copy_literal_term(
                    self,
                    CopyTarget::Young { charge: true },
                    src,
                    self.young[idx],
                    None,
                );
                self.young[idx] = copy;
            }
        }
        root
    }

    /// Copies everything `roots` and the young heap name in `area` onto a fresh old
    /// heap, sharing each copy among all its referrers, and rewrites those references.
    /// The old heap is at least `old_block_words`.
    ///
    /// The caller has just run a full sweep, so the old heap is empty and the young
    /// heap holds only live objects, laid out end to end.
    pub fn copy_literal_area(
        &mut self,
        roots: &mut [RawWord],
        area: &ActiveLiteralArea,
        old_block_words: usize,
    ) {
        debug_assert_eq!(self.old_top, 0);
        if self.old.len() < old_block_words || self.old.is_borrowed() {
            self.old.promote_and_resize(self.old_top, old_block_words);
        }
        let src = LiteralSource::of_area(area);
        let mut memo: HashMap<usize, RawWord> = HashMap::new();
        for root in roots.iter_mut() {
            if area.contains(*root) {
                *root = copy_literal_term(self, CopyTarget::Old, src, *root, Some(&mut memo));
            }
        }
        let mut at = 0;
        while at < self.young_top {
            let w0 = self.young[at];
            let (start, end, total) = if (w0.0 & TAG_MASK) == TAG_HEADER {
                let layout = decode_header_layout(w0.0).expect("valid header after a full sweep");
                (layout.traced_start, layout.traced_end, layout.total_words)
            } else {
                (0, 2, 2)
            };
            for off in start..end {
                let field = self.young[at + off];
                if area.contains(field) {
                    let copy =
                        copy_literal_term(self, CopyTarget::Old, src, field, Some(&mut memo));
                    self.young[at + off] = copy;
                }
            }
            at += total;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold_resources::{SharedColdResourceTable, cold_handle_header};
    use crate::literal_pool::LiteralPool;
    use dreamvm_core_word::TAG_BOXED;
    use std::sync::Arc;

    fn area_with(pool: &LiteralPool, words: &[RawWord]) -> ActiveLiteralArea {
        let block = pool.insert(words.len(), Arc::from([]), |base, dst| {
            dst.copy_from_slice(words);
            shift_literal_block(dst, base);
        });
        pool.retire(block.base);
        assert!(pool.switch_area());
        pool.active_area().unwrap()
    }

    #[test]
    fn delayed_literal_rescue_keeps_custody_after_range_reuse() {
        let pool = LiteralPool::new();
        let resources = SharedColdResourceTable::new();
        let insert = |value| {
            let cold = resources.alloc_resource(value);
            let id = cold.id();
            let block = pool.insert(2, Arc::from([cold]), |_, words| {
                words.copy_from_slice(&[
                    cold_handle_header(id.kind, id.generation),
                    RawWord(id.slot_idx as u64),
                ]);
            });
            (block, id)
        };
        let (old, id) = insert(17u64);
        let in_flight = pool.covering(old.version);
        let root = RawWord::direct(TAG_BOXED, SPACE_LITERAL, old.base);
        pool.retire(old.base);
        assert!(pool.switch_area());
        assert!(!pool.switch_area());

        let (replacement, _) = insert(29u64);
        assert_eq!(replacement.base, old.base);
        let mut receiver = RegionOwner::with_literals(64, 0, pool.covering(replacement.version));
        let (cold, bins) = {
            let hazards = in_flight.release_hazards().unwrap();
            assert!(hazards.must_copy(root.ptr_index()));
            hazards.block_sources(root.ptr_index())
        };
        copy_literal_term(
            &mut receiver,
            CopyTarget::Young { charge: true },
            LiteralSource {
                words: &in_flight,
                cold: &cold,
                bins: &bins,
            },
            root,
            None,
        );
        drop((in_flight, cold));
        assert!(
            resources
                .get_resource_arc::<u64>(id.slot_idx, id.generation)
                .is_some()
        );
        drop(receiver);
        assert!(
            resources
                .get_resource_arc::<u64>(id.slot_idx, id.generation)
                .is_none()
        );
    }

    #[test]
    fn area_copy_shares_one_copy_and_turns_large_binaries_off_heap() {
        let pool = LiteralPool::new();
        let mut words = vec![
            RawWord::tuple_header(2),
            RawWord::atom(3),
            RawWord::direct(TAG_BOXED, SPACE_LITERAL, 3),
            RawWord::heap_bin_header(100),
        ];
        words.resize(4 + 100usize.div_ceil(8), RawWord(0x0707_0707_0707_0707));
        let area = area_with(&pool, &words);
        let tuple = RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, area.start);
        let mut heap = RegionOwner::with_literals(64, 0, area.snapshot.clone());
        let mut roots = [tuple, tuple, RawWord::small(1)];
        assert!(heap.references_literal_area(&roots, &area));
        heap.copy_literal_area(&mut roots, &area, 38);
        assert_eq!(roots[0], roots[1]);
        assert_eq!(roots[0].ptr_space(), SPACE_OLD);
        assert_eq!(heap.old.len(), 38);
        assert_eq!(
            heap.old_top,
            3 + 2,
            "a tuple and an off-heap binary reference in DREAM physical words"
        );
        let bin = heap.old[2];
        assert_eq!(bin.tag(), TAG_BOXED);
        assert!(heap.bins.slots[0].in_old);
        assert_eq!(heap.bin_vheap_young, 0);
        assert_eq!(
            heap.bin_vheap_old, 100,
            "the shared copy has one old wrapper"
        );
        assert!(!heap.references_literal_area(&roots, &area));
    }

    #[test]
    fn message_copies_are_flat() {
        let pool = LiteralPool::new();
        let words = [RawWord::tuple_header(1), RawWord::atom(9)];
        let area = area_with(&pool, &words);
        let lit = RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, area.start);
        let mut heap = RegionOwner::with_literals(64, 0, area.snapshot.clone());
        let msg = heap.try_alloc_tuple(&[lit, lit]).unwrap();
        let top_before = heap.young_top;
        let msg = heap.copy_message_literals(msg, &area);
        let idx = msg.ptr_index();
        let (a, b) = (heap.young[idx + 1], heap.young[idx + 2]);
        assert_eq!(a.ptr_space(), SPACE_YOUNG);
        assert_ne!(a, b, "each reference gets its own copy");
        assert!(!heap.references_literal_area(&[msg], &area));
        assert_eq!(heap.young_top - top_before, 4);
    }

    #[test]
    fn a_received_message_charges_its_copied_binaries() {
        let pool = LiteralPool::new();
        let mut words = vec![RawWord::heap_bin_header(100)];
        words.resize(1 + 100usize.div_ceil(8), RawWord(0x0707_0707_0707_0707));
        let area = area_with(&pool, &words);
        let bin = RawWord::direct(TAG_BOXED, SPACE_LITERAL, area.start);
        let mut heap = RegionOwner::with_literals(64, 0, area.snapshot.clone());
        let msg = heap.copy_message_literals(bin, &area);
        assert_eq!(msg.ptr_space(), SPACE_YOUNG);
        assert_eq!(heap.bin_vheap_young, 100);
    }

    #[test]
    fn mature_young_unread_message_copies_literals_to_old_across_minor_gcs() {
        let pool = LiteralPool::new();
        let words = [
            RawWord::tuple_header(2),
            RawWord::atom(42),
            RawWord::small(777),
        ];
        let area = area_with(&pool, &words);
        let lit = RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, area.start);

        let mut heap = RegionOwner::with_literals(64, 0, area.snapshot.clone());
        let mut msg = heap.try_alloc_cons(lit, RawWord::nil()).unwrap();

        // Minor GC #1: `msg` survives inside `Young` below `young_mature_limit`.
        heap.collect_minor(core::slice::from_mut(&mut msg), None);
        assert_eq!(msg.ptr_space(), SPACE_YOUNG);
        assert!(msg.ptr_index() < heap.young_mature_limit);

        // Copy retiring literals from `msg` while `msg` sits below `young_mature_limit`.
        msg = heap.copy_message_literals(msg, &area);
        let copied_head = heap.young[msg.ptr_index()];
        assert_eq!(
            copied_head.ptr_space(),
            SPACE_OLD,
            "mature young message must copy retiring literals directly into SPACE_OLD"
        );
        assert!(!heap.references_literal_area(&[msg], &area));

        // Minor GC #2 promotes `msg` to `SPACE_OLD`; allocate fresh young garbage and run
        // Minor GC #3 to prove no unremembered `Old -> Young` pointer gets swept or clobbered.
        heap.collect_minor(core::slice::from_mut(&mut msg), None);
        assert_eq!(msg.ptr_space(), SPACE_OLD);
        for k in 0..8 {
            let _ = heap
                .try_alloc_tuple2(RawWord::small(k), RawWord::small(k + 100))
                .unwrap();
        }
        heap.collect_minor(core::slice::from_mut(&mut msg), None);
        assert_eq!(msg.ptr_space(), SPACE_OLD);

        heap.with_turn_read(msg, |read, bw| {
            let (head, tail) = read.as_cons(bw).unwrap();
            assert!(tail.raw().is_nil());
            assert_eq!(
                read.tuple_element_1based(head, 1).unwrap().as_atom(),
                Some(42)
            );
            assert_eq!(
                read.tuple_element_1based(head, 2).unwrap().as_small(),
                Some(777)
            );
        })
        .unwrap();
    }
}
