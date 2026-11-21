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
use crate::term_size::{TermWords, otp_terms_words};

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
/// `0`, by `delta` words.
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
    /// virtual binary heap at once, as a received message's binaries do; without, it
    /// counts from the next collection, as a message heap fragment's do.
    Young { charge: bool },
    /// The old heap, where a literal-area collection puts its copies. Their binaries
    /// count toward neither virtual binary heap until a full sweep.
    Old,
    /// A heap fragment of an unread message, where OTP puts the message's own copies.
    /// Their binaries charge nothing until the message is received, or a collection
    /// reaches them from outside an off-heap queue's unread messages
    /// ([`crate::region::BinSlot::deferred`]).
    MessageFragment,
    /// The old heap, for an unread message's own copies when the object naming the
    /// literal is already there: a young copy would be newer than an old object
    /// naming it, which a minor collection does not follow. Its binaries are
    /// deferred as in `MessageFragment`.
    OldMessage,
}

fn alloc_words(dst: &mut RegionOwner, target: CopyTarget, words: &[RawWord]) -> usize {
    let (space, top) = match target {
        // A young copy takes the heap room, or a heap fragment, as any allocation does.
        CopyTarget::Young { .. } => {
            let at = dst.alloc_young(words.len());
            dst.young[at..at + words.len()].copy_from_slice(words);
            return at;
        }
        // The caller makes these words a fragment of their own once it has placed them
        // all ([`RegionOwner::copy_message_literals`]).
        CopyTarget::MessageFragment => (&mut dst.young, &mut dst.young_top),
        CopyTarget::Old | CopyTarget::OldMessage => (&mut dst.old, &mut dst.old_top),
    };
    ensure_proc_vec_space(space, *top, words.len());
    let at = *top;
    space[at..at + words.len()].copy_from_slice(words);
    *top = at + words.len();
    at
}

fn target_space(target: CopyTarget) -> usize {
    match target {
        CopyTarget::Young { .. } | CopyTarget::MessageFragment => SPACE_YOUNG,
        CopyTarget::Old | CopyTarget::OldMessage => SPACE_OLD,
    }
}

fn target_words(dst: &RegionOwner, target: CopyTarget) -> &[RawWord] {
    match target {
        CopyTarget::Young { .. } | CopyTarget::MessageFragment => &dst.young[..dst.young_top],
        CopyTarget::Old | CopyTarget::OldMessage => &dst.old[..dst.old_top],
    }
}

fn target_words_mut(dst: &mut RegionOwner, target: CopyTarget) -> &mut [RawWord] {
    match target {
        CopyTarget::Young { .. } | CopyTarget::MessageFragment => &mut dst.young[..dst.young_top],
        CopyTarget::Old | CopyTarget::OldMessage => &mut dst.old[..dst.old_top],
    }
}

/// Places a copy of the one literal object `w` names on `dst`, its fields still naming
/// literals, or returns `w` when it is not a literal pointer.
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
            let bytes = heap_bin_bytes(&obj[1..], byte_len);
            let bin_id = dst
                .bins
                .alloc_shared_arc(src.bins.get_or_insert(idx, &bytes));
            match target {
                CopyTarget::Young { charge: true } => dst.note_refc_bin_young(byte_len),
                CopyTarget::Young { charge: false } => {}
                CopyTarget::Old => dst.bins.slots[bin_id as usize].in_old = true,
                CopyTarget::MessageFragment => dst.bins.defer_charge(bin_id),
                CopyTarget::OldMessage => {
                    dst.bins.slots[bin_id as usize].in_old = true;
                    dst.bins.defer_charge(bin_id);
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
                if matches!(target, CopyTarget::Old | CopyTarget::OldMessage) {
                    dst.cold.mark_promoted_old(slot, generation);
                }
            }
            let obj: Vec<RawWord> = obj.to_vec();
            alloc_words(dst, target, &obj)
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
    hdr.0 & HDR_SUBTAG_MASK == HDR_HEAP_BIN
        && RawWord::header_payload(hdr.0) > ONHEAP_BINARY_LIMIT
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
    /// copy of its own, as `handle_cla` (erl_proc_sig_queue.c) copies the literals of
    /// a message into a new heap fragment of the message: no copy is shared, within
    /// the message or with any other. Returns the message, itself copied if it was
    /// such a reference.
    ///
    /// The fragment counts at OTP's size of the copies. With `queued`, the message
    /// waits in an off-heap queue, so the fragment adds to the process's memory but
    /// not to `mbuf_size` until the message is received.
    ///
    /// A reference held by an old-heap object gets its copy on the old heap instead.
    /// A young copy would be newer than the old object naming it, which a minor
    /// collection does not follow; on the old heap, the copy adds to the process's
    /// memory until a full sweep.
    pub fn copy_message_literals(
        &mut self,
        root: RawWord,
        area: &ActiveLiteralArea,
        queued: bool,
    ) -> RawWord {
        let src = LiteralSource::of_area(area);
        let (fragment_at, block_len) = (self.young_top, self.young.len());
        let mut copies: Vec<RawWord> = Vec::new();
        let message = if area.contains(root) {
            let copy = copy_literal_term(self, CopyTarget::MessageFragment, src, root, None);
            copies.push(copy);
            copy
        } else {
            let mut fields: Vec<(usize, usize)> = Vec::new();
            reachable_fields(self, &[root], |space, idx, field| {
                if area.contains(field) {
                    fields.push((space, idx));
                }
                true
            });
            for (space, idx) in fields {
                if space == SPACE_OLD {
                    let copy =
                        copy_literal_term(self, CopyTarget::OldMessage, src, self.old[idx], None);
                    self.old[idx] = copy;
                } else {
                    let copy = copy_literal_term(
                        self,
                        CopyTarget::MessageFragment,
                        src,
                        self.young[idx],
                        None,
                    );
                    copies.push(copy);
                    self.young[idx] = copy;
                }
            }
            root
        };
        let otp_words = self.account_message_fragment(fragment_at, block_len, &copies);
        if queued {
            self.queue_message_words(root, message, otp_words);
        }
        message
    }

    /// Makes the words `copies` took from `young[fragment_at..]` one heap fragment,
    /// leaving the heap block of `block_len` words its free room, and charges what
    /// OTP's copies take beyond them ([`crate::otp_extent`]). Returns the fragment's
    /// OTP words.
    fn account_message_fragment(
        &mut self,
        fragment_at: usize,
        block_len: usize,
        copies: &[RawWord],
    ) -> usize {
        let words = self.young_top - fragment_at;
        if words == 0 {
            return 0;
        }
        self.young.resize(block_len + words, RawWord(0));
        self.fragment_words += words;
        let otp_words = self
            .with_heap_mut(|heap| otp_terms_words(heap, copies, TermWords::Copied, usize::MAX))
            .map_or(words, |(otp_words, _)| otp_words);
        self.charge_fragment_surplus(otp_words.saturating_sub(words));
        otp_words
    }

    /// Charges the young virtual binary heap for the binaries of the received message
    /// `root` that a literal-area release copied into its fragment, as a receive adds
    /// the fragment's binaries to the process (`erts_save_message_in_proc`,
    /// erl_message.c).
    pub fn charge_received_binaries(&mut self, root: RawWord) {
        if self.bins.deferred_count() == 0 {
            return;
        }
        let mut objects = vec![root];
        reachable_fields(self, &[root], |_, _, field| {
            objects.push(field);
            true
        });
        for object in objects {
            if !object.is_direct_ptr() || object.tag() == TAG_CONS {
                continue;
            }
            let words: &[RawWord] = match object.ptr_space() {
                SPACE_YOUNG => &self.young[..self.young_top],
                SPACE_OLD => &self.old[..self.old_top],
                _ => continue,
            };
            let idx = object.ptr_index();
            let Some(&header) = words.get(idx) else {
                continue;
            };
            if decode_header_layout(header.0).is_some_and(|layout| layout.marks_refc_bin)
                && let Some(&id) = words.get(idx + 1)
                && self.bins.take_deferred(id.0 as u32)
            {
                self.note_refc_bin_young(RawWord::header_payload(header.0));
            }
        }
    }

    /// Copies everything `roots` and the young heap name in `area` onto a fresh old
    /// heap, sharing each copy among all its referrers, and rewrites those references,
    /// as `erts_garbage_collect_literals` does after its major collection. The old heap
    /// is at least `old_block_words`, OTP's next heap size for the whole area.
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
        if self.old.len() < old_block_words {
            self.old.resize(old_block_words, RawWord(0));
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
        self.count_old_copies_at_otp_size(memo.values().copied().collect());
    }

    /// Accounts the copies in `copies`, made from `old_top == 0`, at the words OTP's
    /// copies of the same objects take (the old heap's [`crate::otp_extent`] surplus). OTP's old heap then reports
    /// those words, and its free room, which decides whether a later minor
    /// collection promotes into it or falls back to a full sweep
    /// (`minor_collection`, erl_gc.c), follows OTP's.
    fn count_old_copies_at_otp_size(&mut self, copies: Vec<RawWord>) {
        let otp_words = self
            .with_heap_mut(|heap| otp_terms_words(heap, &copies, TermWords::Shared, usize::MAX))
            .map_or(0, |(words, _)| words);
        self.otp.literal_copies(otp_words, self.old_top);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::literal_pool::LiteralPool;
    use dreamvm_core_word::TAG_BOXED;
    use std::sync::Arc;

    fn area_with(pool: &LiteralPool, words: &[RawWord], otp_words: usize) -> ActiveLiteralArea {
        let block = pool.insert(words.len(), otp_words, Arc::from([]), |base, dst| {
            dst.copy_from_slice(words);
            shift_literal_block(dst, base);
        });
        pool.retire(block.base);
        assert!(pool.switch_area());
        pool.active_area().unwrap()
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
        let area = area_with(&pool, &words, 20);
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
            "a tuple and an off-heap binary reference"
        );
        // OTP's copies take three words and an eight-word off-heap binary.
        assert_eq!(heap.old_heap_words(), 3 + 8);
        let bin = heap.old[2];
        assert_eq!(bin.tag(), TAG_BOXED);
        assert!(heap.bins.slots[0].in_old);
        assert_eq!(heap.bin_vheap_young + heap.bin_vheap_old, 0);
        assert!(!heap.references_literal_area(&roots, &area));
    }

    #[test]
    fn message_copies_are_flat() {
        let pool = LiteralPool::new();
        let words = [RawWord::tuple_header(1), RawWord::atom(9)];
        let area = area_with(&pool, &words, 2);
        let lit = RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, area.start);
        let mut heap = RegionOwner::with_literals(64, 0, area.snapshot.clone());
        let msg = heap.try_alloc_tuple(&[lit, lit]).unwrap();
        let block = heap.heap_block_words();
        let msg = heap.copy_message_literals(msg, &area, true);
        let idx = msg.ptr_index();
        let (a, b) = (heap.young[idx + 1], heap.young[idx + 2]);
        assert_eq!(a.ptr_space(), SPACE_YOUNG);
        assert_ne!(a, b, "each reference gets its own copy");
        assert!(!heap.references_literal_area(&[msg], &area));
        // The copies are a fragment of the queued message: the heap block keeps its
        // size, and the fragment counts toward memory but not `mbuf_size`.
        assert_eq!(heap.heap_block_words(), block);
        assert_eq!(heap.fragment_words, 4);
        assert_eq!(heap.queued_otp_words(), 4);
        assert_eq!(heap.fragment_otp_words(), 0);
        heap.receive_queued(msg);
        assert_eq!(heap.queued_otp_words(), 0);
        assert_eq!(heap.fragment_otp_words(), 4);
    }

    #[test]
    fn a_received_message_charges_its_copied_binaries() {
        let pool = LiteralPool::new();
        let mut words = vec![RawWord::heap_bin_header(100)];
        words.resize(1 + 100usize.div_ceil(8), RawWord(0x0707_0707_0707_0707));
        let area = area_with(&pool, &words, 8);
        let bin = RawWord::direct(TAG_BOXED, SPACE_LITERAL, area.start);
        let mut heap = RegionOwner::with_literals(64, 0, area.snapshot.clone());
        let msg = heap.copy_message_literals(bin, &area, true);
        assert_eq!(msg.ptr_space(), SPACE_YOUNG);
        // OTP's copy is an eight-word off-heap binary, uncharged while unread.
        assert_eq!(heap.queued_otp_words(), 8);
        assert_eq!(heap.bin_vheap_young, 0);
        heap.receive_queued(msg);
        heap.charge_received_binaries(msg);
        assert_eq!(heap.fragment_otp_words(), 8);
        // The receive charges what the binary's birth would.
        let mut born = RegionOwner::with_capacity(0, 0);
        born.note_refc_bin_young(100);
        assert_eq!(heap.bin_vheap_young, born.bin_vheap_young);
        assert_eq!(heap.bins.deferred_count(), 0);
    }
}
