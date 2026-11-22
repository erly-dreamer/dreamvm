//! Complete 4-mode `SPACE_DETACHED` (`0b11`) ETS engine (`Set`, `OrderedSet`, `Bag`,
//! `DuplicateBag`) backed by `OriginAlloc<Ets>`, supporting `TAG_OVERFLOW` mid-BIF inputs,
//! iterative `O(1)`-stack structural value hashing (`=:=` vs `==`), atomic `update_element` &
//! `update_counter` with `i61 <-> BigInt` promotion/demotion, key-bound `OrderedSet`
//! continuations, and select scans with [`crate::match_spec`]'s compiled specs.

use crate::match_spec::{CompiledMatchSpec, Host, RowMatch, ScanState};
use core::cmp::Ordering;
use core::hint::cold_path;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_core_word::{
    AtomTable, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, RawWord, SMALL_MAX, SMALL_MIN, SPACE_DETACHED, SPACE_LITERAL, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::bigint::OwnedBigInt;
use crate::cold_resources::{ColdRef, cold_handle_key};
use crate::compare::{beam_cmp_cross, beam_eq_exact_cross, collect_map_pairs, extract_bitstring};
use crate::origin_alloc::{Ets, OriginAlloc};
use crate::region::{
    HeaderLayout, HeapErr, HeapMut, RegionOwner, TrackedBinBox, TurnRead, alloc_tracked_bin_box,
    decode_header_layout,
};

pub const ETS_SHARDS: usize = 16;
pub const ETS_SHARD_MASK: usize = ETS_SHARDS - 1;

pub type EtsWordVec = Vec<RawWord, OriginAlloc<Ets>>;
pub type EtsBinVec = Vec<Arc<TrackedBinBox>, OriginAlloc<Ets>>;
/// Cold-handle custody a detached row keeps for the handles it contains.
pub type EtsColdVec = Vec<ColdRef, OriginAlloc<Ets>>;

/// OTP ETS table mode (`set`, `ordered_set`, `bag`, `duplicate_bag`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EtsTableType {
    Set,
    OrderedSet,
    Bag,
    DuplicateBag,
}

/// Appends `{Id, Size, Refc}` for each off-heap reference-counted binary reference
/// held by `row` (both direct `HDR_REFC_BIN` words and `HDR_SUB_BIN` slices backed
/// by an off-heap `HDR_REFC_BIN`).
fn row_binary_refs(row: &DetachedRow, out: &mut Vec<(u64, usize, usize)>) {
    if row.shared_bins.is_empty() {
        return;
    }
    // Bounds the walk of a term whose sharing makes its unshared form large.
    const MAX_VISITS: usize = 1 << 20;
    let words = &row.words[..];
    let detached = |w: RawWord| {
        matches!(w.0 & TAG_MASK, TAG_CONS | TAG_TUPLE | TAG_BOXED)
            && w.ptr_space() == SPACE_DETACHED
    };
    let refc_entry = |at: usize| {
        let hdr = words.get(at)?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
            return None;
        }
        let bin = row.shared_bins.get(words.get(at + 1)?.0 as usize)?;
        let id = (Arc::as_ptr(bin) as *const u8 as usize) as u64;
        Some((id, bin.len(), Arc::strong_count(bin)))
    };
    let mut stack = vec![row.root];
    let mut visits = 0usize;
    while let Some(w) = stack.pop() {
        visits += 1;
        if visits > MAX_VISITS {
            break;
        }
        if !detached(w) {
            continue;
        }
        let at = w.ptr_index();
        if (w.0 & TAG_MASK) == TAG_CONS {
            if let Some(cell) = words.get(at..at + 2) {
                stack.push(cell[1]);
                stack.push(cell[0]);
            }
            continue;
        }
        let Some(&hdr) = words.get(at) else {
            continue;
        };
        match hdr.0 & HDR_SUBTAG_MASK {
            HDR_REFC_BIN => out.extend(refc_entry(at)),
            // `[Header, Original, ByteOffset, ByteSize]`.
            HDR_SUB_BIN => {
                if let Some(&orig) = words.get(at + 1)
                    && detached(orig)
                {
                    out.extend(refc_entry(orig.ptr_index()));
                }
            }
            _ => {
                if let Some(layout) = decode_layout_ext(hdr.0) {
                    for off in (layout.traced_start..layout.traced_end).rev() {
                        if let Some(&child) = words.get(at + off) {
                            stack.push(child);
                        }
                    }
                }
            }
        }
    }
}

/// Self-contained compact `SPACE_DETACHED` (`0b11`) row slab accounted under `OriginAlloc<Ets>`.
pub struct DetachedRow {
    pub words: EtsWordVec,
    pub shared_bins: EtsBinVec,
    /// One carrier per distinct cold handle in `words`, so a stored resource stays alive.
    pub cold_refs: EtsColdVec,
    pub root: RawWord,
}

impl Clone for DetachedRow {
    fn clone(&self) -> Self {
        let mut words: EtsWordVec = Vec::with_capacity_in(self.words.len(), OriginAlloc::new());
        words.extend_from_slice(&self.words);
        let mut shared_bins: EtsBinVec =
            Vec::with_capacity_in(self.shared_bins.len(), OriginAlloc::new());
        for b in &self.shared_bins {
            shared_bins.push(Arc::clone(b));
        }
        let mut cold_refs: EtsColdVec =
            Vec::with_capacity_in(self.cold_refs.len(), OriginAlloc::new());
        cold_refs.extend(self.cold_refs.iter().cloned());
        Self {
            words,
            shared_bins,
            cold_refs,
            root: self.root,
        }
    }
}

#[inline(always)]
fn decode_layout_ext(hdr: u64) -> Option<HeaderLayout> {
    if (hdr & HDR_SUBTAG_MASK) == HDR_COLD_HANDLE {
        return Some(HeaderLayout {
            total_words: 2,
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: false,
        });
    }
    decode_header_layout(hdr)
}

/// Adds a clone of `cold` to `carriers` unless they already hold that custody.
fn push_cold_carrier(carriers: &mut EtsColdVec, cold: &ColdRef) {
    if !carriers.iter().any(|c| c.same_custody(cold)) {
        carriers.push(cold.clone());
    }
}

pub(crate) fn row_cold_carriers(
    row: &DetachedRow,
    slot_idx: u32,
    generation: u32,
) -> impl Iterator<Item = &ColdRef> {
    row.cold_refs.iter().filter(move |c| {
        let id = c.id();
        id.slot_idx == slot_idx && id.generation == generation
    })
}

#[inline(always)]
const fn is_immediate_word(w: RawWord) -> bool {
    !w.is_direct_ptr() && (w.0 & TAG_MASK) != TAG_OVERFLOW
}

impl DetachedRow {
    /// Builds a compact `DetachedRow` for a tuple whose elements are all immediates
    /// (`0` `HashMap`, `0` worklist `Vec`, `1` exact-size `EtsWordVec`).
    #[inline]
    fn from_flat_immediate_tuple(obj: &[RawWord], target_space: usize) -> Self {
        let mut words: EtsWordVec = Vec::with_capacity_in(obj.len(), OriginAlloc::new());
        words.extend_from_slice(obj);
        Self {
            words,
            shared_bins: Vec::new_in(OriginAlloc::new()),
            cold_refs: Vec::new_in(OriginAlloc::new()),
            root: RawWord::direct(TAG_TUPLE, target_space, 0),
        }
    }

    /// Overwrites this row in place with a flat immediate tuple, reusing the existing
    /// `EtsWordVec` capacity (`0` heap allocations when capacity suffices).
    #[inline]
    fn overwrite_with_flat_immediate_tuple(&mut self, obj: &[RawWord]) {
        self.shared_bins.clear();
        self.cold_refs.clear();
        self.words.clear();
        self.words.extend_from_slice(obj);
        self.root = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0);
    }

    /// Extracts a 1-based element `RawWord` directly from the detached root tuple in `O(1)`.
    #[inline(always)]
    pub fn root_tuple_element_1based(&self, pos_1based: usize) -> Option<RawWord> {
        if pos_1based == 0 || (self.root.0 & TAG_MASK) != TAG_TUPLE {
            return None;
        }
        let idx = self.root.ptr_index();
        let tail = self.words.get(idx..)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if pos_1based > arity {
            return None;
        }
        tail.get(pos_1based).copied()
    }

    /// Returns the arity of the detached root tuple.
    #[inline(always)]
    pub fn root_tuple_arity(&self) -> Option<usize> {
        if (self.root.0 & TAG_MASK) != TAG_TUPLE {
            return None;
        }
        let idx = self.root.ptr_index();
        let hdr = self.words.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        Some(RawWord::header_payload(hdr))
    }

    /// Copies an arbitrary term DAG (supporting `TAG_OVERFLOW`) from `HeapMut` into a
    /// self-contained `SPACE_DETACHED` `DetachedRow`.
    pub fn from_heap_mut(heap: &mut HeapMut<'_>, root: RawWord) -> Result<Self, HeapErr> {
        build_detached_from_source(HeapMutCopySrc(heap), root, SPACE_DETACHED)
    }

    /// Copies an arbitrary term DAG from `RegionOwner` into a `SPACE_DETACHED` `DetachedRow`.
    pub fn from_owner(owner: &mut RegionOwner, root: RawWord) -> Result<Self, HeapErr> {
        let mut res = Err(HeapErr::BadArg);
        let _ = owner.with_heap_mut(|heap| {
            res = Self::from_heap_mut(heap, root);
        });
        res
    }

    /// Copies `word` (which may be `self.root` or any sub-DAG inside `self`) into `heap`
    /// (`SPACE_YOUNG` / `OverflowScratch`), sharing `Arc<TrackedBinBox>` binaries zero-copy.
    pub fn copy_to_heap(&self, heap: &mut HeapMut<'_>, word: RawWord) -> RawWord {
        copy_term_source_to_heap(self, word, heap)
    }
}

// ============================================================================
// Iterative DAG Copy (`HeapMut`/`TermSource` -> `DetachedRow` -> `HeapMut`)
// ============================================================================

struct HeapMutCopySrc<'a, 'b>(&'a mut HeapMut<'b>);

fn copy_read_tail(heap: &HeapMut<'_>, word: RawWord, ptr_tag: u64) -> Option<Vec<RawWord>> {
    if ptr_tag == TAG_CONS {
        let pair = heap.object_tail(word, TAG_CONS)?.get(..2)?;
        return Some(vec![pair[0], pair[1]]);
    }
    let tail = heap.object_tail(word, ptr_tag)?;
    let hdr = tail.first()?.0;
    let layout = decode_layout_ext(hdr)?;
    Some(tail.get(..layout.total_words)?.to_vec())
}

fn build_detached_from_source(
    src: HeapMutCopySrc<'_, '_>,
    root: RawWord,
    target_space: usize,
) -> Result<DetachedRow, HeapErr> {
    build_detached_with(src, root, target_space, LiteralCopy::Shared)
}

/// `erts_debug:copy_shared/2` (`copy_shared_perform`): a copy of `root` on `heap`
/// that keeps its sharing, each object reached twice copied once. With
/// `copy_literals` every occurrence of a module literal is copied, flat, as OTP
/// cannot mark read-only literals as visited; without it they stay references to
/// the literal area.
pub fn copy_shared_to_heap(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    copy_literals: bool,
) -> Result<RawWord, HeapErr> {
    let literals = if copy_literals {
        LiteralCopy::Flat
    } else {
        LiteralCopy::Keep
    };
    let row = build_detached_with(HeapMutCopySrc(heap), root, SPACE_DETACHED, literals)?;
    Ok(copy_term_source_to_heap(KeptLiterals(&row), row.root, heap))
}

/// A `SPACE_DETACHED` row whose references into the literal area are leaves to
/// keep, not row objects to copy.
#[derive(Clone, Copy)]
struct KeptLiterals<'a>(&'a DetachedRow);

impl<'a> TermSource<'a> for KeptLiterals<'a> {
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        if w.ptr_space() == SPACE_LITERAL {
            None
        } else {
            self.0.ptr_tag(w)
        }
    }

    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        self.0.object_tail(raw, expected_ptr_tag)
    }

    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.0.refc_slice(word, bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        self.0.refc_arc_or_copy(word, bin_id, byte_len)
    }

    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        self.0.each_cold_carrier(word, slot_idx, generation, f);
    }
}

/// How a slab copy treats module literals.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiteralCopy {
    /// Copied like any other object, once however often reached.
    Shared,
    /// Copied at every occurrence.
    Flat,
    /// Left as references to the literal area.
    Keep,
}

fn build_detached_with(
    src: HeapMutCopySrc<'_, '_>,
    root: RawWord,
    target_space: usize,
    literals: LiteralCopy,
) -> Result<DetachedRow, HeapErr> {
    if is_immediate_word(root) {
        return Ok(DetachedRow {
            words: Vec::new_in(OriginAlloc::new()),
            shared_bins: Vec::new_in(OriginAlloc::new()),
            cold_refs: Vec::new_in(OriginAlloc::new()),
            root,
        });
    }
    let keep_literal =
        literals == LiteralCopy::Keep && root.is_direct_ptr() && root.ptr_space() == SPACE_LITERAL;
    if !keep_literal
        && let Some(tail) = src.0.object_tail(root, TAG_TUPLE)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
    {
        let arity = RawWord::header_payload(hdr.0);
        if let Some(obj) = tail.get(..1 + arity)
            && obj[1..].iter().all(|&w| is_immediate_word(w))
        {
            return Ok(DetachedRow::from_flat_immediate_tuple(obj, target_space));
        }
    }

    let mut words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
    let mut memo: HashMap<u64, RawWord> = HashMap::new();

    let detached_root = copy_heap_to_slab_with(
        src.0,
        root,
        target_space,
        &mut words,
        &mut shared_bins,
        &mut cold_refs,
        &mut memo,
        literals,
    )?;
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    Ok(DetachedRow {
        words,
        shared_bins,
        cold_refs,
        root: detached_root,
    })
}

pub(crate) fn copy_heap_to_slab_iter(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    target_space: usize,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    cold_refs: &mut EtsColdVec,
    memo: &mut HashMap<u64, RawWord>,
) -> Result<RawWord, HeapErr> {
    copy_heap_to_slab_with(
        heap,
        root,
        target_space,
        words,
        shared_bins,
        cold_refs,
        memo,
        LiteralCopy::Shared,
    )
}

#[allow(clippy::too_many_arguments)]
fn copy_heap_to_slab_with(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    target_space: usize,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    cold_refs: &mut EtsColdVec,
    memo: &mut HashMap<u64, RawWord>,
    literals: LiteralCopy,
) -> Result<RawWord, HeapErr> {
    #[inline]
    fn is_src_ptr(w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else if let Some((orig_tag, _)) = w.as_overflow_ref() {
            if matches!(orig_tag, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
                Some(orig_tag)
            } else {
                None
            }
        } else {
            None
        }
    }

    let Some(_) = is_src_ptr(root) else {
        return Ok(root);
    };

    let mut root_slot = RawWord::nil();
    let mut stack: Vec<(usize, bool, RawWord)> = Vec::new();
    stack.push((0, true, root));

    while let Some((dst_slot_idx, is_root, src_word)) = stack.pop() {
        let literal = src_word.is_direct_ptr() && src_word.ptr_space() == SPACE_LITERAL;
        let remember = !(literal && literals == LiteralCopy::Flat);
        let resolved = if literal && literals == LiteralCopy::Keep {
            src_word
        } else if let Some(ptr_tag) = is_src_ptr(src_word) {
            if let Some(&cached) = memo.get(&src_word.0).filter(|_| remember) {
                cached
            } else if ptr_tag == TAG_CONS {
                let pair = copy_read_tail(heap, src_word, TAG_CONS).ok_or(HeapErr::BadArg)?;
                let dst_idx = words.len();
                words.push(pair[0]);
                words.push(pair[1]);
                let out = RawWord::direct(TAG_CONS, target_space, dst_idx);
                if remember {
                    memo.insert(src_word.0, out);
                }
                stack.push((dst_idx + 1, false, pair[1]));
                stack.push((dst_idx, false, pair[0]));
                out
            } else {
                let obj = copy_read_tail(heap, src_word, ptr_tag).ok_or(HeapErr::BadArg)?;
                let hdr = obj[0];
                let layout = decode_layout_ext(hdr.0).ok_or(HeapErr::BadArg)?;
                if layout.marks_refc_bin {
                    let byte_len = RawWord::header_payload(hdr.0);
                    let src_bin_id = obj[1].0 as u32;
                    let arc = heap
                        .bins
                        .freeze_to_shared(src_bin_id, byte_len)
                        .ok_or(HeapErr::BadArg)?;
                    let slab_bin_id = shared_bins.len() as u32;
                    shared_bins.push(arc);
                    let dst_idx = words.len();
                    words.push(hdr);
                    words.push(RawWord(slab_bin_id as u64));
                    let out = RawWord::direct(ptr_tag, target_space, dst_idx);
                    if remember {
                        memo.insert(src_word.0, out);
                    }
                    out
                } else {
                    if let Some((slot, generation)) = cold_handle_key(&obj) {
                        for cold in heap.cold.carriers(slot, generation) {
                            push_cold_carrier(cold_refs, cold);
                        }
                    }
                    let dst_idx = words.len();
                    words.extend_from_slice(&obj);
                    let out = RawWord::direct(ptr_tag, target_space, dst_idx);
                    if remember {
                        memo.insert(src_word.0, out);
                    }
                    for off in (layout.traced_start..layout.traced_end).rev() {
                        stack.push((dst_idx + off, false, obj[off]));
                    }
                    out
                }
            }
        } else {
            src_word
        };

        if is_root {
            root_slot = resolved;
        } else {
            words[dst_slot_idx] = resolved;
        }
    }

    Ok(root_slot)
}

#[inline(never)]
#[cold]
fn spill_staged_raw_obj(heap: &mut HeapMut<'_>, ptr_tag: u64, staged: &[RawWord]) -> RawWord {
    cold_path();
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(staged);
    RawWord::overflow_ref(ptr_tag, idx)
}

pub(crate) fn copy_term_source_to_heap<'a, S: TermSource<'a>>(
    src: S,
    root: RawWord,
    heap: &mut HeapMut<'_>,
) -> RawWord {
    if !root.is_direct_ptr() {
        return root;
    }

    // Zero-alloc fast paths for flat immediate tuples and non-traced boxed leaves
    // (floats, bignums, heap binaries, local refs, external ids, cold handles).
    if let Some(ptr_tag) = src.ptr_tag(root) {
        if ptr_tag == TAG_TUPLE {
            if let Some(tail) = src.object_tail(root, TAG_TUPLE)
                && let Some(&hdr) = tail.first()
                && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
            {
                let arity = RawWord::header_payload(hdr.0);
                if let Some(obj) = tail.get(..1 + arity)
                    && obj[1..].iter().all(|&w| is_immediate_word(w))
                {
                    let top = heap.young_top;
                    if let Some(dst) = heap
                        .young
                        .get_mut(top..)
                        .and_then(|s| s.get_mut(..obj.len()))
                    {
                        dst.copy_from_slice(obj);
                        heap.young_top = top + obj.len();
                        return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
                    }
                    return spill_staged_raw_obj(heap, TAG_TUPLE, obj);
                }
            }
        } else if ptr_tag == TAG_BOXED
            && let Some(tail) = src.object_tail(root, TAG_BOXED)
            && let Some(&hdr) = tail.first()
            && let Some(layout) = decode_layout_ext(hdr.0)
            && !layout.marks_refc_bin
            && layout.traced_start >= layout.traced_end
            && let Some(obj) = tail.get(..layout.total_words)
        {
            if let Some((slot, generation)) = cold_handle_key(obj) {
                src.each_cold_carrier(root, slot, generation, &mut |cold| {
                    heap.cold.insert_clone(cold);
                });
            }
            let top = heap.young_top;
            if let Some(dst) = heap
                .young
                .get_mut(top..)
                .and_then(|s| s.get_mut(..obj.len()))
            {
                dst.copy_from_slice(obj);
                heap.young_top = top + obj.len();
                return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
            }
            return spill_staged_raw_obj(heap, TAG_BOXED, obj);
        }
    }

    copy_term_source_to_heap_dag(src, root, heap)
}

#[cold]
#[inline(never)]
fn copy_term_source_to_heap_dag<'a, S: TermSource<'a>>(
    src: S,
    root: RawWord,
    heap: &mut HeapMut<'_>,
) -> RawWord {
    enum Frame {
        Enter(RawWord),
        Assemble {
            src_key: u64,
            ptr_tag: u64,
            traced_start: usize,
            traced_end: usize,
            template: Vec<RawWord>,
        },
    }

    let mut memo: HashMap<u64, RawWord> = HashMap::new();
    let mut stack: Vec<Frame> = vec![Frame::Enter(root)];
    let mut results: Vec<RawWord> = Vec::new();

    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Enter(word) => {
                if !word.is_direct_ptr() {
                    results.push(word);
                    continue;
                }
                if let Some(&cached) = memo.get(&word.0) {
                    results.push(cached);
                    continue;
                }
                let Some(ptr_tag) = src.ptr_tag(word) else {
                    results.push(word);
                    continue;
                };
                if ptr_tag == TAG_CONS {
                    let Some(pair) = src.object_tail(word, TAG_CONS).and_then(|s| s.get(..2))
                    else {
                        results.push(word);
                        continue;
                    };
                    let (h, t) = (pair[0], pair[1]);
                    stack.push(Frame::Assemble {
                        src_key: word.0,
                        ptr_tag: TAG_CONS,
                        traced_start: 0,
                        traced_end: 2,
                        template: vec![h, t],
                    });
                    stack.push(Frame::Enter(t));
                    stack.push(Frame::Enter(h));
                    continue;
                }
                let Some(tail) = src.object_tail(word, ptr_tag) else {
                    results.push(word);
                    continue;
                };
                let Some(&hdr) = tail.first() else {
                    results.push(word);
                    continue;
                };
                let Some(layout) = decode_layout_ext(hdr.0) else {
                    results.push(word);
                    continue;
                };
                if layout.marks_refc_bin {
                    let byte_len = RawWord::header_payload(hdr.0);
                    let src_bin_id = tail.get(1).map_or(0, |w| w.0 as u32);
                    let Some(arc) = src.refc_arc_or_copy(word, src_bin_id, byte_len) else {
                        results.push(word);
                        continue;
                    };
                    let dst_bin_id = heap.bins.alloc_shared_arc(arc);
                    heap.note_refc_bin_young(byte_len);
                    let top = heap.young_top;
                    let out =
                        if let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..2)) {
                            dst[0] = RawWord::refc_bin_header(byte_len);
                            dst[1] = RawWord(dst_bin_id as u64);
                            heap.young_top = top + 2;
                            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
                        } else {
                            heap.overflow_mut().alloc_refc_bin(byte_len, dst_bin_id)
                        };
                    memo.insert(word.0, out);
                    results.push(out);
                    continue;
                }
                let Some(obj_slice) = tail.get(..layout.total_words) else {
                    results.push(word);
                    continue;
                };
                if layout.traced_start >= layout.traced_end {
                    if let Some((slot, generation)) = cold_handle_key(obj_slice) {
                        src.each_cold_carrier(word, slot, generation, &mut |cold| {
                            heap.cold.insert_clone(cold);
                        });
                    }
                    let top = heap.young_top;
                    let out = if let Some(dst) = heap
                        .young
                        .get_mut(top..)
                        .and_then(|s| s.get_mut(..layout.total_words))
                    {
                        dst.copy_from_slice(obj_slice);
                        heap.young_top = top + layout.total_words;
                        RawWord::direct(ptr_tag, SPACE_YOUNG, top)
                    } else {
                        spill_staged_raw_obj(heap, ptr_tag, obj_slice)
                    };
                    memo.insert(word.0, out);
                    results.push(out);
                    continue;
                }
                let template = obj_slice.to_vec();
                stack.push(Frame::Assemble {
                    src_key: word.0,
                    ptr_tag,
                    traced_start: layout.traced_start,
                    traced_end: layout.traced_end,
                    template,
                });
                for off in (layout.traced_start..layout.traced_end).rev() {
                    stack.push(Frame::Enter(obj_slice[off]));
                }
            }
            Frame::Assemble {
                src_key,
                ptr_tag,
                traced_start,
                traced_end,
                mut template,
            } => {
                let child_count = traced_end - traced_start;
                let base = results.len() - child_count;
                for (i, slot) in template[traced_start..traced_end].iter_mut().enumerate() {
                    *slot = results[base + i];
                }
                results.truncate(base);

                let out = if ptr_tag == TAG_CONS {
                    heap.alloc_cons(template[0], template[1])
                } else {
                    let any_overflow = template.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
                    let top = heap.young_top;
                    if !any_overflow
                        && let Some(dst) = heap
                            .young
                            .get_mut(top..)
                            .and_then(|s| s.get_mut(..template.len()))
                    {
                        dst.copy_from_slice(&template);
                        heap.young_top = top + template.len();
                        RawWord::direct(ptr_tag, SPACE_YOUNG, top)
                    } else {
                        spill_staged_raw_obj(heap, ptr_tag, &template)
                    }
                };
                memo.insert(src_key, out);
                results.push(out);
            }
        }
    }

    results.pop().unwrap_or(root)
}

// ============================================================================
// Cross-Source `TermSource`: Exact Equality, Comparison, & Structural Hash
// ============================================================================

/// Read abstraction across `HeapMut` (including `TAG_OVERFLOW`), `TurnRead`, `DetachedRow`,
/// and `DirectMatchSpec` `EvalSource`.
pub trait TermSource<'a>: Copy {
    fn ptr_tag(self, w: RawWord) -> Option<u64>;
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]>;
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]>;
    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>>;
    /// Calls `f` with each custody the source holds for the cold handle `(slot_idx, generation)`
    /// stored at `word`, so a copy into a heap can take its own.
    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    );
}

impl<'a> TermSource<'a> for &'a HeapMut<'_> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else if t == TAG_OVERFLOW {
            let orig = (w.0 >> 3) & TAG_MASK;
            if matches!(orig, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
                Some(orig)
            } else {
                None
            }
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        HeapMut::object_tail(self, raw, expected_ptr_tag)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins.get_slice(bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let slice = self.bins.get_slice(bin_id, byte_len)?;
        Some(Arc::new(alloc_tracked_bin_box(slice)))
    }

    fn each_cold_carrier(
        self,
        _word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        self.cold.carriers(slot_idx, generation).for_each(f);
    }
}

impl<'a, 'turn> TermSource<'a> for &'a TurnRead<'a, 'turn> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        self.space_slice(raw.0).get((raw.0 >> 5) as usize..)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins().get_slice(bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let slice = self.bins().get_slice(bin_id, byte_len)?;
        Some(Arc::new(alloc_tracked_bin_box(slice)))
    }

    /// A `TurnRead` is a read-only view without the heap's custody table: it serves
    /// comparisons and hashing, never a copy that must keep a handle alive.
    fn each_cold_carrier(
        self,
        _word: RawWord,
        _slot_idx: u32,
        _generation: u32,
        _f: &mut dyn FnMut(&ColdRef),
    ) {
    }
}

impl<'a> TermSource<'a> for &'a DetachedRow {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        self.words.get((raw.0 >> 5) as usize..)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.shared_bins.get(bin_id as usize)?.get(..byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let arc = self.shared_bins.get(bin_id as usize)?;
        if byte_len == arc.len() {
            Some(Arc::clone(arc))
        } else {
            Some(Arc::new(alloc_tracked_bin_box(arc.get(..byte_len)?)))
        }
    }

    fn each_cold_carrier(
        self,
        _word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        row_cold_carriers(self, slot_idx, generation).for_each(f);
    }
}

#[derive(Clone, Copy)]
#[repr(transparent)]
pub(crate) struct CmpSrc<S>(pub(crate) S);

impl<'a, S: TermSource<'a>> crate::compare::CompareSource<'a> for CmpSrc<S> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        self.0.ptr_tag(w)
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        self.0.object_tail(raw, expected_ptr_tag)
    }

    #[inline(always)]
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.0.refc_slice(word, bin_id, byte_len)
    }
}

#[inline(always)]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline(always)]
const fn mix_hash(acc: u64, val: u64) -> u64 {
    splitmix64(acc ^ val.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

const HASH_SEED: u64 = 0x517C_C1B7_2722_0A95;

/// Canonical structural value hash (`beam_eq_exact(a, b) => hash_term_exact(a) == hash_term_exact(b)`).
/// Never hashes heap pointer addresses, and uses an explicit `HashFrame` work-stack (`0` Rust recursion).
#[inline]
pub fn hash_term_exact<'a, S: TermSource<'a>>(src: S, root: RawWord) -> u64 {
    if !root.is_direct_ptr() && (root.0 & TAG_MASK) != TAG_OVERFLOW {
        return root.phash2_mix32() as u64;
    }
    hash_term_exact_slow(src, root)
}

#[cold]
#[inline(never)]
fn hash_term_exact_slow<'a, S: TermSource<'a>>(src: S, root: RawWord) -> u64 {
    enum HashFrame {
        Visit(RawWord),
        MapAfterKey {
            outer_acc: u64,
            map_len: usize,
            xor_acc: u64,
            sum_acc: u64,
            cur_val: RawWord,
            rem_pairs: std::vec::IntoIter<(RawWord, RawWord)>,
        },
        MapAfterVal {
            outer_acc: u64,
            map_len: usize,
            xor_acc: u64,
            sum_acc: u64,
            key_hash: u64,
            rem_pairs: std::vec::IntoIter<(RawWord, RawWord)>,
        },
    }

    cold_path();
    let csrc = CmpSrc(src);
    let mut acc: u64 = HASH_SEED;
    let mut stack: Vec<HashFrame> = vec![HashFrame::Visit(root)];

    while let Some(frame) = stack.pop() {
        match frame {
            HashFrame::MapAfterKey {
                outer_acc,
                map_len,
                xor_acc,
                sum_acc,
                cur_val,
                rem_pairs,
            } => {
                let key_hash = acc;
                acc = HASH_SEED;
                stack.push(HashFrame::MapAfterVal {
                    outer_acc,
                    map_len,
                    xor_acc,
                    sum_acc,
                    key_hash,
                    rem_pairs,
                });
                stack.push(HashFrame::Visit(cur_val));
            }
            HashFrame::MapAfterVal {
                outer_acc,
                map_len,
                mut xor_acc,
                mut sum_acc,
                key_hash,
                mut rem_pairs,
            } => {
                let val_hash = acc;
                let pair_h = splitmix64(key_hash ^ splitmix64(val_hash));
                xor_acc ^= pair_h;
                sum_acc = sum_acc.wrapping_add(pair_h);
                if let Some((next_k, next_v)) = rem_pairs.next() {
                    acc = HASH_SEED;
                    stack.push(HashFrame::MapAfterKey {
                        outer_acc,
                        map_len,
                        xor_acc,
                        sum_acc,
                        cur_val: next_v,
                        rem_pairs,
                    });
                    stack.push(HashFrame::Visit(next_k));
                } else {
                    let h1 = mix_hash(outer_acc, 0x4A90_0000 ^ (map_len as u64));
                    let h2 = mix_hash(h1, xor_acc);
                    acc = mix_hash(h2, sum_acc);
                }
            }
            HashFrame::Visit(cur) => {
                let Some(pt) = src.ptr_tag(cur) else {
                    acc = mix_hash(acc, splitmix64(cur.0));
                    continue;
                };
                match pt {
                    TAG_CONS => {
                        acc = mix_hash(acc, 0xC051_0001);
                        if let Some(pair) = src.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2))
                        {
                            stack.push(HashFrame::Visit(pair[1]));
                            stack.push(HashFrame::Visit(pair[0]));
                        }
                    }
                    TAG_TUPLE => {
                        let Some(tail) = src.object_tail(cur, TAG_TUPLE) else {
                            continue;
                        };
                        let arity = tail.first().map_or(0, |h| RawWord::header_payload(h.0));
                        acc = mix_hash(acc, 0x7091_0000 ^ (arity as u64));
                        if let Some(elems) = tail.get(1..1 + arity) {
                            for &e in elems.iter().rev() {
                                stack.push(HashFrame::Visit(e));
                            }
                        }
                    }
                    _ => {
                        let Some(tail) = src.object_tail(cur, TAG_BOXED) else {
                            continue;
                        };
                        let Some(&hdr_w) = tail.first() else {
                            continue;
                        };
                        let hdr = hdr_w.0;
                        match hdr & HDR_SUBTAG_MASK {
                            HDR_FLOAT => {
                                let bits = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, 0xF10A_7000);
                                acc = mix_hash(acc, bits);
                            }
                            HDR_BIG_INT => {
                                let len = RawWord::header_payload(hdr);
                                let neg = RawWord::big_int_is_negative(hdr);
                                acc = mix_hash(
                                    acc,
                                    0xB161_0000 ^ u64::from(neg) ^ ((len as u64) << 1),
                                );
                                if let Some(limbs) = tail.get(1..1 + len) {
                                    for &l in limbs {
                                        acc = mix_hash(acc, l.0);
                                    }
                                }
                            }
                            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                                if let Some(bs) = extract_bitstring(csrc, cur) {
                                    acc = mix_hash(acc, 0xB175_0000 ^ (bs.bit_len as u64));
                                    let full_bytes = bs.bit_len >> 3;
                                    for i in 0..full_bytes {
                                        let b = bs.read_bits_msb(i * 8, 8) >> 56;
                                        acc = mix_hash(acc, b);
                                    }
                                    let rem = bs.bit_len & 7;
                                    if rem > 0 {
                                        let tail_bits = bs.read_bits_msb(full_bytes * 8, rem);
                                        acc = mix_hash(acc, tail_bits ^ (rem as u64));
                                    }
                                }
                            }
                            HDR_FLATMAP | HDR_HAMT_NODE => {
                                let pairs = collect_map_pairs(csrc, cur);
                                let map_len = pairs.len();
                                let mut iter = pairs.into_iter();
                                if let Some((first_k, first_v)) = iter.next() {
                                    let outer_acc = acc;
                                    acc = HASH_SEED;
                                    stack.push(HashFrame::MapAfterKey {
                                        outer_acc,
                                        map_len,
                                        xor_acc: 0,
                                        sum_acc: 0,
                                        cur_val: first_v,
                                        rem_pairs: iter,
                                    });
                                    stack.push(HashFrame::Visit(first_k));
                                } else {
                                    let h1 = mix_hash(acc, 0x4A90_0000);
                                    let h2 = mix_hash(h1, 0);
                                    acc = mix_hash(h2, 0);
                                }
                            }
                            HDR_LOCAL_REF => {
                                let id = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, 0x2EF0_0001);
                                acc = mix_hash(acc, id);
                            }
                            HDR_EXTERNAL_ID
                                if let Some((slot, ids, _)) =
                                    dreamvm_core_word::erly_bridge::external_ref_parts(tail) =>
                            {
                                // Equal references hash alike whichever layout holds them.
                                acc = mix_hash(acc, 0x2EF0_0002);
                                acc = mix_hash(acc, u64::from(slot.0));
                                for id in ids {
                                    acc = mix_hash(acc, u64::from(id));
                                }
                            }
                            HDR_EXTERNAL_ID | HDR_COLD_HANDLE => {
                                let w1 = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, hdr);
                                acc = mix_hash(acc, w1);
                            }
                            HDR_CLOSURE => {
                                let env_len = RawWord::header_payload(hdr);
                                let target = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, hdr);
                                acc = mix_hash(acc, target);
                                if let Some(env) = tail.get(2..2 + env_len) {
                                    for &e in env.iter().rev() {
                                        stack.push(HashFrame::Visit(e));
                                    }
                                }
                            }
                            _ => {
                                acc = mix_hash(acc, hdr);
                            }
                        }
                    }
                }
            }
        }
    }
    acc
}

/// Cross-source exact structural equality (`=:=`, OTP 29), delegating to `compare::beam_eq_exact_cross`.
#[inline(always)]
pub fn term_eq_exact_cross<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
) -> bool {
    beam_eq_exact_cross(CmpSrc(sa), a, CmpSrc(sb), b)
}

/// Cross-source OTP 29 total term comparison (`exact == true` for `=:=`/map-key order;
/// `exact == false` for `==`, `<`, `=<`, `>`, `>=`, and `ordered_set`), delegating to
/// `compare::beam_cmp_cross`. `atoms` carries this VM's node and fun tables, so pids,
/// ports, references and local funs order as the general term order puts them.
#[inline]
pub fn term_cmp_cross<'a, 'b, 's, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
    atoms: Option<&AtomTable>,
) -> Ordering {
    beam_cmp_cross(CmpSrc(sa), a, CmpSrc(sb), b, exact, resolve_atom, atoms)
}

pub(crate) fn map_lookup_exact<'a, 'b, SM: TermSource<'a>, SK: TermSource<'b>>(
    sm: SM,
    map: RawWord,
    sk: SK,
    key: RawWord,
) -> Option<RawWord> {
    let tail = sm.object_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP | HDR_HAMT_NODE => {
            for (k, v) in collect_map_pairs(CmpSrc(sm), map) {
                if term_eq_exact_cross(sm, k, sk, key) {
                    return Some(v);
                }
            }
            None
        }
        _ => None,
    }
}

// ============================================================================
// Sharded Set & Bag/DuplicateBag Storage (`OriginAlloc<Ets>`)
// ============================================================================

struct SetEntry {
    key_hash: u64,
    key_word: RawWord,
    row: DetachedRow,
}

enum SetSlot {
    Empty,
    Tombstone,
    Occupied(SetEntry),
}

pub struct SetShard {
    slots: Box<[SetSlot], OriginAlloc<Ets>>,
    len: usize,
    tombstones: usize,
}

fn alloc_empty_set_slots(cap: usize) -> Box<[SetSlot], OriginAlloc<Ets>> {
    let mut vec: Vec<SetSlot, OriginAlloc<Ets>> = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize_with(cap, || SetSlot::Empty);
    vec.into_boxed_slice()
}

impl Default for SetShard {
    fn default() -> Self {
        Self::with_capacity_pow2(16)
    }
}

impl SetShard {
    pub fn with_capacity_pow2(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(8);
        Self {
            slots: alloc_empty_set_slots(cap),
            len: 0,
            tombstones: 0,
        }
    }

    #[inline(always)]
    fn lookup_imm_by_hash(
        &self,
        key: RawWord,
        key_hash: u64,
        pos_1based: usize,
    ) -> Option<RawWord> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                SetSlot::Occupied(e) if e.key_hash == key_hash && e.key_word == key => {
                    let elem = e.row.root_tuple_element_1based(pos_1based)?;
                    return if elem.is_direct_ptr() {
                        None
                    } else {
                        Some(elem)
                    };
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone => idx = (idx + 1) & mask,
                SetSlot::Empty => return None,
            }
        }
        None
    }

    #[inline(always)]
    fn update_counter_small_in_place(
        &mut self,
        key: RawWord,
        key_hash: u64,
        pos_1based: usize,
        incr: i64,
    ) -> Option<RawWord> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                SetSlot::Occupied(e) if e.key_hash == key_hash && e.key_word == key => {
                    let slot = self.slots.get_mut(idx)?;
                    let SetSlot::Occupied(entry) = slot else {
                        return None;
                    };
                    let root_idx = entry.row.root.ptr_index();
                    let hdr = entry.row.words.get(root_idx)?.0;
                    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                        return None;
                    }
                    let arity = RawWord::header_payload(hdr);
                    if pos_1based > arity {
                        return None;
                    }
                    let word_slot = entry.row.words.get_mut(root_idx.checked_add(pos_1based)?)?;
                    let old = word_slot.as_small()?;
                    let new_val = old.checked_add(incr)?;
                    if !(SMALL_MIN..=SMALL_MAX).contains(&new_val) {
                        return None;
                    }
                    let res = RawWord::small(new_val);
                    *word_slot = res;
                    return Some(res);
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone => idx = (idx + 1) & mask,
                SetSlot::Empty => return None,
            }
        }
        None
    }

    fn find_slot_index<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
    ) -> Option<usize> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                SetSlot::Occupied(e)
                    if e.key_hash == key_hash
                        && term_eq_exact_cross(&e.row, e.key_word, src, key) =>
                {
                    return Some(idx);
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone => idx = (idx + 1) & mask,
                SetSlot::Empty => return None,
            }
        }
        None
    }

    fn rehash(&mut self, next_cap: usize) {
        cold_path();
        let prev = core::mem::replace(&mut self.slots, alloc_empty_set_slots(next_cap));
        self.len = 0;
        self.tombstones = 0;
        for slot in prev.into_vec() {
            if let SetSlot::Occupied(entry) = slot {
                self.insert_entry_no_grow(entry);
            }
        }
    }

    fn maybe_grow(&mut self) {
        if (self.len + self.tombstones + 1) * 2 > self.slots.len() {
            let next_cap = if (self.len + 1) * 4 <= self.slots.len() {
                self.slots.len()
            } else {
                (self.slots.len() * 2).max(16)
            };
            self.rehash(next_cap);
        }
    }

    fn insert_entry_no_grow(&mut self, entry: SetEntry) {
        let mask = self.slots.len() - 1;
        let mut idx = ((entry.key_hash >> 4) as usize) & mask;
        let mut first_tombstone: Option<usize> = None;
        loop {
            match &mut self.slots[idx] {
                SetSlot::Occupied(cur)
                    if cur.key_hash == entry.key_hash
                        && term_eq_exact_cross(
                            &cur.row,
                            cur.key_word,
                            &entry.row,
                            entry.key_word,
                        ) =>
                {
                    *cur = entry;
                    return;
                }
                SetSlot::Occupied(_) => idx = (idx + 1) & mask,
                SetSlot::Tombstone => {
                    if first_tombstone.is_none() {
                        first_tombstone = Some(idx);
                    }
                    idx = (idx + 1) & mask;
                }
                SetSlot::Empty => {
                    let target = first_tombstone.unwrap_or(idx);
                    if first_tombstone.is_some() {
                        self.tombstones -= 1;
                    }
                    self.slots[target] = SetSlot::Occupied(entry);
                    self.len += 1;
                    return;
                }
            }
        }
    }

    fn insert_row(&mut self, key_hash: u64, key_word: RawWord, row: DetachedRow) {
        self.maybe_grow();
        self.insert_entry_no_grow(SetEntry {
            key_hash,
            key_word,
            row,
        });
    }

    /// Upserts a flat immediate tuple into the shard: overwrites an existing entry's
    /// `DetachedRow` buffer in place (`0` heap allocations) or allocates one exact row.
    #[inline]
    fn upsert_flat_immediate_tuple(&mut self, key_hash: u64, key_word: RawWord, obj: &[RawWord]) {
        let mask = self.slots.len() - 1;
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match &mut self.slots[idx] {
                SetSlot::Occupied(cur) if cur.key_hash == key_hash && cur.key_word == key_word => {
                    cur.row.overwrite_with_flat_immediate_tuple(obj);
                    cur.key_word = key_word;
                    return;
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone => idx = (idx + 1) & mask,
                SetSlot::Empty => break,
            }
        }
        let row = DetachedRow::from_flat_immediate_tuple(obj, SPACE_DETACHED);
        self.insert_row(key_hash, key_word, row);
    }

    fn remove_at(&mut self, idx: usize) -> Option<DetachedRow> {
        let slot = self.slots.get_mut(idx)?;
        let prev = core::mem::replace(slot, SetSlot::Tombstone);
        if let SetSlot::Occupied(entry) = prev {
            self.len -= 1;
            self.tombstones += 1;
            Some(entry.row)
        } else {
            *slot = prev;
            None
        }
    }
}

struct BagEntry {
    key_hash: u64,
    key_word: RawWord,
    rows: Vec<DetachedRow, OriginAlloc<Ets>>,
}

enum BagSlot {
    Empty,
    Tombstone,
    Occupied(BagEntry),
}

struct BagShard {
    slots: Box<[BagSlot], OriginAlloc<Ets>>,
    key_count: usize,
    tombstones: usize,
    row_count: usize,
}

fn alloc_empty_bag_slots(cap: usize) -> Box<[BagSlot], OriginAlloc<Ets>> {
    let mut vec: Vec<BagSlot, OriginAlloc<Ets>> = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize_with(cap, || BagSlot::Empty);
    vec.into_boxed_slice()
}

impl Default for BagShard {
    fn default() -> Self {
        Self::with_capacity_pow2(16)
    }
}

impl BagShard {
    fn with_capacity_pow2(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(8);
        Self {
            slots: alloc_empty_bag_slots(cap),
            key_count: 0,
            tombstones: 0,
            row_count: 0,
        }
    }

    fn find_slot_index<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
    ) -> Option<usize> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                BagSlot::Occupied(e)
                    if e.key_hash == key_hash
                        && e.rows
                            .first()
                            .is_some_and(|r| term_eq_exact_cross(r, e.key_word, src, key)) =>
                {
                    return Some(idx);
                }
                BagSlot::Occupied(_) | BagSlot::Tombstone => idx = (idx + 1) & mask,
                BagSlot::Empty => return None,
            }
        }
        None
    }

    fn rehash(&mut self, next_cap: usize) {
        cold_path();
        let prev = core::mem::replace(&mut self.slots, alloc_empty_bag_slots(next_cap));
        self.key_count = 0;
        self.tombstones = 0;
        self.row_count = 0;
        for slot in prev.into_vec() {
            if let BagSlot::Occupied(entry) = slot {
                self.insert_bucket_no_grow(entry);
            }
        }
    }

    fn maybe_grow(&mut self) {
        if (self.key_count + self.tombstones + 1) * 2 > self.slots.len() {
            let next_cap = if (self.key_count + 1) * 4 <= self.slots.len() {
                self.slots.len()
            } else {
                (self.slots.len() * 2).max(16)
            };
            self.rehash(next_cap);
        }
    }

    fn insert_bucket_no_grow(&mut self, entry: BagEntry) {
        let mask = self.slots.len() - 1;
        let mut idx = ((entry.key_hash >> 4) as usize) & mask;
        loop {
            match &mut self.slots[idx] {
                BagSlot::Empty => {
                    self.row_count += entry.rows.len();
                    self.slots[idx] = BagSlot::Occupied(entry);
                    self.key_count += 1;
                    return;
                }
                BagSlot::Occupied(_) | BagSlot::Tombstone => idx = (idx + 1) & mask,
            }
        }
    }

    fn insert_row(&mut self, key_hash: u64, key_word: RawWord, row: DetachedRow, dedup_rows: bool) {
        self.maybe_grow();
        let mask = self.slots.len() - 1;
        let mut idx = ((key_hash >> 4) as usize) & mask;
        let mut first_tombstone: Option<usize> = None;
        loop {
            match &mut self.slots[idx] {
                BagSlot::Occupied(cur)
                    if cur.key_hash == key_hash
                        && cur.rows.first().is_some_and(|r| {
                            term_eq_exact_cross(r, cur.key_word, &row, key_word)
                        }) =>
                {
                    if dedup_rows
                        && cur.rows.iter().any(|existing| {
                            term_eq_exact_cross(existing, existing.root, &row, row.root)
                        })
                    {
                        return;
                    }
                    cur.rows.push(row);
                    self.row_count += 1;
                    return;
                }
                BagSlot::Occupied(_) => idx = (idx + 1) & mask,
                BagSlot::Tombstone => {
                    if first_tombstone.is_none() {
                        first_tombstone = Some(idx);
                    }
                    idx = (idx + 1) & mask;
                }
                BagSlot::Empty => {
                    let target = first_tombstone.unwrap_or(idx);
                    if first_tombstone.is_some() {
                        self.tombstones -= 1;
                    }
                    let mut rows: Vec<DetachedRow, OriginAlloc<Ets>> =
                        Vec::with_capacity_in(1, OriginAlloc::new());
                    rows.push(row);
                    self.slots[target] = BagSlot::Occupied(BagEntry {
                        key_hash,
                        key_word,
                        rows,
                    });
                    self.key_count += 1;
                    self.row_count += 1;
                    return;
                }
            }
        }
    }

    fn remove_bucket_at(&mut self, idx: usize) -> Option<Vec<DetachedRow, OriginAlloc<Ets>>> {
        let slot = self.slots.get_mut(idx)?;
        let prev = core::mem::replace(slot, BagSlot::Tombstone);
        if let BagSlot::Occupied(entry) = prev {
            self.key_count -= 1;
            self.tombstones += 1;
            self.row_count -= entry.rows.len();
            Some(entry.rows)
        } else {
            *slot = prev;
            None
        }
    }
}

struct OrderedEntry {
    key_word: RawWord,
    row: DetachedRow,
}

const BTREE_B: usize = 16;
const BTREE_MIN_KEYS: usize = BTREE_B - 1;
const BTREE_MAX_KEYS: usize = 2 * BTREE_B - 1;
const BTREE_MAX_DEPTH: usize = 16;

struct BTreeNode {
    entries: Vec<OrderedEntry, OriginAlloc<Ets>>,
    children: Vec<BTreeNode, OriginAlloc<Ets>>,
    subtree_len: usize,
}

enum InsertOutcome {
    Existed,
    Inserted,
    Split(OrderedEntry, BTreeNode),
}

impl BTreeNode {
    fn new_leaf() -> Self {
        Self {
            entries: Vec::new_in(OriginAlloc::new()),
            children: Vec::new_in(OriginAlloc::new()),
            subtree_len: 0,
        }
    }

    #[inline(always)]
    fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    #[inline]
    fn search_entries(
        &self,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Result<usize, usize> {
        let mut lo = 0usize;
        let mut hi = self.entries.len();
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            match cmp(&self.entries[mid]) {
                Ordering::Less => hi = mid,
                Ordering::Greater => lo = mid + 1,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    #[inline]
    fn first_entry(&self) -> &OrderedEntry {
        let mut cur = self;
        while !cur.is_leaf() {
            cur = &cur.children[0];
        }
        &cur.entries[0]
    }

    #[inline]
    fn last_entry(&self) -> &OrderedEntry {
        let mut cur = self;
        while !cur.is_leaf() {
            cur = &cur.children[cur.children.len() - 1];
        }
        &cur.entries[cur.entries.len() - 1]
    }

    fn recompute_len(&mut self) {
        let child_sum: usize = self.children.iter().map(|c| c.subtree_len).sum();
        self.subtree_len = self.entries.len() + child_sum;
    }

    fn split(&mut self) -> (OrderedEntry, Self) {
        let mid = self.entries.len() / 2;
        let right_entries = self.entries.split_off(mid);
        let median = self.entries.pop().expect("split node has median");
        let right_children = if self.is_leaf() {
            Vec::new_in(OriginAlloc::new())
        } else {
            self.children.split_off(mid)
        };
        let mut right = Self {
            entries: right_entries,
            children: right_children,
            subtree_len: 0,
        };
        self.recompute_len();
        right.recompute_len();
        (median, right)
    }

    fn insert_rec(
        &mut self,
        entry: OrderedEntry,
        replace: bool,
        cmp: &dyn Fn(&OrderedEntry, &OrderedEntry) -> Ordering,
    ) -> InsertOutcome {
        match self.search_entries(&mut |existing| cmp(&entry, existing)) {
            Ok(i) => {
                if replace {
                    self.entries[i] = entry;
                }
                InsertOutcome::Existed
            }
            Err(i) => {
                if self.is_leaf() {
                    self.entries.insert(i, entry);
                    self.subtree_len += 1;
                    if self.entries.len() <= BTREE_MAX_KEYS {
                        InsertOutcome::Inserted
                    } else {
                        let (median, right) = self.split();
                        InsertOutcome::Split(median, right)
                    }
                } else {
                    match self.children[i].insert_rec(entry, replace, cmp) {
                        InsertOutcome::Existed => InsertOutcome::Existed,
                        InsertOutcome::Inserted => {
                            self.subtree_len += 1;
                            InsertOutcome::Inserted
                        }
                        InsertOutcome::Split(median, right) => {
                            self.entries.insert(i, median);
                            self.children.insert(i + 1, right);
                            self.subtree_len += 1;
                            if self.entries.len() <= BTREE_MAX_KEYS {
                                InsertOutcome::Inserted
                            } else {
                                let (up_med, up_right) = self.split();
                                InsertOutcome::Split(up_med, up_right)
                            }
                        }
                    }
                }
            }
        }
    }

    fn remove_max(&mut self) -> OrderedEntry {
        if self.is_leaf() {
            self.subtree_len -= 1;
            self.entries.pop().expect("non-empty leaf")
        } else {
            let last = self.children.len() - 1;
            let res = self.children[last].remove_max();
            self.subtree_len -= 1;
            self.rebalance_child(last);
            res
        }
    }

    fn rebalance_child(&mut self, idx: usize) {
        if self.children[idx].entries.len() >= BTREE_MIN_KEYS {
            return;
        }
        // Borrow from left sibling if it has spare keys.
        if idx > 0 && self.children[idx - 1].entries.len() > BTREE_MIN_KEYS {
            let borrowed_entry = self.children[idx - 1]
                .entries
                .pop()
                .expect("left sibling has spare entry");
            let borrowed_child = if self.children[idx - 1].is_leaf() {
                None
            } else {
                Some(
                    self.children[idx - 1]
                        .children
                        .pop()
                        .expect("internal left sibling has child"),
                )
            };
            let moved_child_len = borrowed_child.as_ref().map_or(0, |c| c.subtree_len);
            self.children[idx - 1].subtree_len -= 1 + moved_child_len;
            let sep = core::mem::replace(&mut self.entries[idx - 1], borrowed_entry);
            self.children[idx].entries.insert(0, sep);
            if let Some(c) = borrowed_child {
                self.children[idx].children.insert(0, c);
            }
            self.children[idx].subtree_len += 1 + moved_child_len;
            return;
        }
        // Borrow from right sibling if it has spare keys.
        if idx + 1 < self.children.len() && self.children[idx + 1].entries.len() > BTREE_MIN_KEYS {
            let borrowed_entry = self.children[idx + 1].entries.remove(0);
            let borrowed_child = if self.children[idx + 1].is_leaf() {
                None
            } else {
                Some(self.children[idx + 1].children.remove(0))
            };
            let moved_child_len = borrowed_child.as_ref().map_or(0, |c| c.subtree_len);
            self.children[idx + 1].subtree_len -= 1 + moved_child_len;
            let sep = core::mem::replace(&mut self.entries[idx], borrowed_entry);
            self.children[idx].entries.push(sep);
            if let Some(c) = borrowed_child {
                self.children[idx].children.push(c);
            }
            self.children[idx].subtree_len += 1 + moved_child_len;
            return;
        }
        // Merge with an adjacent sibling.
        let left_idx = if idx > 0 { idx - 1 } else { 0 };
        let sep = self.entries.remove(left_idx);
        let right = self.children.remove(left_idx + 1);
        let left = &mut self.children[left_idx];
        left.entries.push(sep);
        left.entries.extend(right.entries);
        left.children.extend(right.children);
        left.subtree_len += 1 + right.subtree_len;
    }

    fn remove_rec(
        &mut self,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
        pred: &mut impl FnMut(&OrderedEntry) -> bool,
    ) -> Option<OrderedEntry> {
        match self.search_entries(cmp) {
            Ok(i) => {
                if !pred(&self.entries[i]) {
                    return None;
                }
                if self.is_leaf() {
                    self.subtree_len -= 1;
                    Some(self.entries.remove(i))
                } else {
                    let pred_entry = self.children[i].remove_max();
                    let removed = core::mem::replace(&mut self.entries[i], pred_entry);
                    self.subtree_len -= 1;
                    self.rebalance_child(i);
                    Some(removed)
                }
            }
            Err(i) => {
                if self.is_leaf() {
                    return None;
                }
                let removed = self.children[i].remove_rec(cmp, pred)?;
                self.subtree_len -= 1;
                self.rebalance_child(i);
                Some(removed)
            }
        }
    }

    fn remove_by_rank_rec(&mut self, mut rank: usize) -> OrderedEntry {
        if self.is_leaf() {
            self.subtree_len -= 1;
            return self.entries.remove(rank);
        }
        for i in 0..self.entries.len() {
            let left_len = self.children[i].subtree_len;
            if rank < left_len {
                let removed = self.children[i].remove_by_rank_rec(rank);
                self.subtree_len -= 1;
                self.rebalance_child(i);
                return removed;
            }
            if rank == left_len {
                let pred_entry = self.children[i].remove_max();
                let removed = core::mem::replace(&mut self.entries[i], pred_entry);
                self.subtree_len -= 1;
                self.rebalance_child(i);
                return removed;
            }
            rank -= left_len + 1;
        }
        let last = self.children.len() - 1;
        let removed = self.children[last].remove_by_rank_rec(rank);
        self.subtree_len -= 1;
        self.rebalance_child(last);
        removed
    }
}

struct BTreeCursor<'a> {
    frames: [Option<(&'a BTreeNode, usize)>; BTREE_MAX_DEPTH],
    depth: usize,
}

impl<'a> BTreeCursor<'a> {
    #[inline]
    const fn empty() -> Self {
        Self {
            frames: [None; BTREE_MAX_DEPTH],
            depth: 0,
        }
    }

    #[inline]
    fn push(&mut self, node: &'a BTreeNode, idx: usize) {
        self.frames[self.depth] = Some((node, idx));
        self.depth += 1;
    }

    #[inline]
    fn pop(&mut self) -> Option<(&'a BTreeNode, usize)> {
        if self.depth == 0 {
            return None;
        }
        self.depth -= 1;
        self.frames[self.depth].take()
    }

    fn push_left_spine(&mut self, mut cur: &'a BTreeNode) {
        loop {
            self.push(cur, 0);
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[0];
        }
    }

    fn push_right_spine(&mut self, mut cur: &'a BTreeNode) {
        loop {
            self.push(cur, cur.entries.len() - 1);
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[cur.children.len() - 1];
        }
    }

    fn seek_first(root: Option<&'a BTreeNode>) -> Self {
        let mut cursor = Self::empty();
        if let Some(node) = root {
            cursor.push_left_spine(node);
        }
        cursor
    }

    fn seek_last(root: Option<&'a BTreeNode>) -> Self {
        let mut cursor = Self::empty();
        if let Some(node) = root {
            cursor.push_right_spine(node);
        }
        cursor
    }

    fn seek_after(
        root: Option<&'a BTreeNode>,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            match cur.search_entries(cmp) {
                Ok(i) => {
                    if i + 1 < cur.entries.len() {
                        cursor.push(cur, i + 1);
                    }
                    if !cur.is_leaf() {
                        cursor.push_left_spine(&cur.children[i + 1]);
                    }
                    break;
                }
                Err(i) => {
                    if i < cur.entries.len() {
                        cursor.push(cur, i);
                    }
                    if cur.is_leaf() {
                        break;
                    }
                    cur = &cur.children[i];
                }
            }
        }
        cursor
    }

    fn seek_before(
        root: Option<&'a BTreeNode>,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            match cur.search_entries(cmp) {
                Ok(i) => {
                    if i > 0 {
                        cursor.push(cur, i - 1);
                    }
                    if !cur.is_leaf() {
                        cursor.push_right_spine(&cur.children[i]);
                    }
                    break;
                }
                Err(i) => {
                    if i > 0 {
                        cursor.push(cur, i - 1);
                    }
                    if cur.is_leaf() {
                        break;
                    }
                    cur = &cur.children[i];
                }
            }
        }
        cursor
    }

    fn seek_partly_bound_forward(
        root: Option<&'a BTreeNode>,
        cmp: &mut impl FnMut(&OrderedEntry) -> Ordering,
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            let mut lo = 0usize;
            let mut hi = cur.entries.len();
            while lo < hi {
                let mid = lo + ((hi - lo) >> 1);
                if cmp(&cur.entries[mid]) == Ordering::Greater {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < cur.entries.len() {
                cursor.push(cur, lo);
            }
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[lo];
        }
        cursor
    }

    fn seek_partly_bound_backward(
        root: Option<&'a BTreeNode>,
        cmp: &mut impl FnMut(&OrderedEntry) -> Ordering,
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            let mut lo = 0usize;
            let mut hi = cur.entries.len();
            while lo < hi {
                let mid = lo + ((hi - lo) >> 1);
                if cmp(&cur.entries[mid]) != Ordering::Less {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo > 0 {
                cursor.push(cur, lo - 1);
            }
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[lo];
        }
        cursor
    }

    #[inline]
    fn next_forward(&mut self) -> Option<&'a OrderedEntry> {
        let (node, idx) = self.pop()?;
        let entry = &node.entries[idx];
        if idx + 1 < node.entries.len() {
            self.push(node, idx + 1);
        }
        if !node.is_leaf() {
            self.push_left_spine(&node.children[idx + 1]);
        }
        Some(entry)
    }

    #[inline]
    fn next_backward(&mut self) -> Option<&'a OrderedEntry> {
        let (node, idx) = self.pop()?;
        let entry = &node.entries[idx];
        if idx > 0 {
            self.push(node, idx - 1);
        }
        if !node.is_leaf() {
            self.push_right_spine(&node.children[idx]);
        }
        Some(entry)
    }

    #[inline]
    fn next(&mut self, forward: bool) -> Option<&'a OrderedEntry> {
        if forward {
            self.next_forward()
        } else {
            self.next_backward()
        }
    }
}

/// Safe-Rust order-statistic B-tree backing `ordered_set` tables under `OriginAlloc<Ets>`.
///
/// Keys follow canonical BEAM arithmetic term order (`beam_cmp_cross(..., exact = false)`).
/// All read paths (`get`, `first`, `last`, `next`, `prev`, `get_by_rank`, range cursors)
/// run in `O(log N)` with zero internal mutexes and zero heap allocations.
struct OrderedSetStore {
    root: Option<BTreeNode>,
}

impl OrderedSetStore {
    fn new() -> Self {
        Self { root: None }
    }

    #[inline]
    fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |r| r.subtree_len)
    }

    fn with_key_cmp<'a, S: TermSource<'a>, R>(
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&mut dyn FnMut(&OrderedEntry) -> Ordering) -> R,
    ) -> R {
        match atoms {
            Some(tbl) => tbl.with_read_slice(|slice| {
                let resolver = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
                let mut cmp = |entry: &OrderedEntry| {
                    term_cmp_cross(
                        src,
                        key,
                        &entry.row,
                        entry.key_word,
                        false,
                        Some(&resolver),
                        Some(tbl),
                    )
                };
                f(&mut cmp)
            }),
            None => {
                let mut cmp = |entry: &OrderedEntry| {
                    term_cmp_cross(src, key, &entry.row, entry.key_word, false, None, None)
                };
                f(&mut cmp)
            }
        }
    }

    fn with_entry_cmp<R>(
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&dyn Fn(&OrderedEntry, &OrderedEntry) -> Ordering) -> R,
    ) -> R {
        match atoms {
            Some(tbl) => tbl.with_read_slice(|slice| {
                let resolver = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
                let cmp = |a: &OrderedEntry, b: &OrderedEntry| {
                    term_cmp_cross(
                        &a.row,
                        a.key_word,
                        &b.row,
                        b.key_word,
                        false,
                        Some(&resolver),
                        Some(tbl),
                    )
                };
                f(&cmp)
            }),
            None => {
                let cmp = |a: &OrderedEntry, b: &OrderedEntry| {
                    term_cmp_cross(&a.row, a.key_word, &b.row, b.key_word, false, None, None)
                };
                f(&cmp)
            }
        }
    }

    fn get<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        Self::with_key_cmp(src, key, atoms, |cmp| {
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => return Some(&cur.entries[i]),
                    Err(i) => {
                        if cur.is_leaf() {
                            return None;
                        }
                        cur = &cur.children[i];
                    }
                }
            }
        })
    }

    fn get_mut<'a, S: TermSource<'a>>(
        &mut self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&mut OrderedEntry> {
        let mut cur = self.root.as_mut()?;
        Self::with_key_cmp(src, key, atoms, move |cmp| {
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => return Some(&mut cur.entries[i]),
                    Err(i) => {
                        if cur.is_leaf() {
                            return None;
                        }
                        cur = &mut cur.children[i];
                    }
                }
            }
        })
    }

    /// Inserts `entry`; when `replace` is `true`, an existing equivalent key is replaced.
    /// Returns `true` if a new key was inserted, `false` if an equivalent key already existed.
    fn insert(&mut self, entry: OrderedEntry, replace: bool, atoms: Option<&AtomTable>) -> bool {
        let Some(root) = self.root.as_mut() else {
            let mut leaf = BTreeNode::new_leaf();
            leaf.entries.push(entry);
            leaf.subtree_len = 1;
            self.root = Some(leaf);
            return true;
        };
        let outcome = Self::with_entry_cmp(atoms, |cmp| root.insert_rec(entry, replace, cmp));
        match outcome {
            InsertOutcome::Existed => false,
            InsertOutcome::Inserted => true,
            InsertOutcome::Split(median, right) => {
                let old_root = self.root.take().expect("root existed");
                let mut new_root = BTreeNode::new_leaf();
                new_root.subtree_len = old_root.subtree_len + right.subtree_len + 1;
                new_root.entries.push(median);
                new_root.children.push(old_root);
                new_root.children.push(right);
                self.root = Some(new_root);
                true
            }
        }
    }

    fn remove_if<'a, S: TermSource<'a>>(
        &mut self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        mut pred: impl FnMut(&OrderedEntry) -> bool,
    ) -> Option<OrderedEntry> {
        let root = self.root.as_mut()?;
        let removed = Self::with_key_cmp(src, key, atoms, |cmp| root.remove_rec(cmp, &mut pred))?;
        self.collapse_empty_root();
        Some(removed)
    }

    fn remove<'a, S: TermSource<'a>>(
        &mut self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<OrderedEntry> {
        self.remove_if(src, key, atoms, |_| true)
    }

    fn remove_by_rank(&mut self, rank: usize) -> Option<OrderedEntry> {
        let root = self.root.as_mut()?;
        if rank >= root.subtree_len {
            return None;
        }
        let removed = root.remove_by_rank_rec(rank);
        self.collapse_empty_root();
        Some(removed)
    }

    fn collapse_empty_root(&mut self) {
        if let Some(root) = self.root.as_mut()
            && root.entries.is_empty()
        {
            self.root = if root.children.is_empty() {
                None
            } else {
                Some(root.children.pop().expect("sole child"))
            };
        }
    }

    fn clear(&mut self) {
        self.root = None;
    }

    fn first(&self) -> Option<&OrderedEntry> {
        Some(self.root.as_ref()?.first_entry())
    }

    fn last(&self) -> Option<&OrderedEntry> {
        Some(self.root.as_ref()?.last_entry())
    }

    fn next_entry<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        Self::with_key_cmp(src, key, atoms, |cmp| {
            let mut best: Option<&OrderedEntry> = None;
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => {
                        if !cur.is_leaf() {
                            return Some(cur.children[i + 1].first_entry());
                        }
                        return cur.entries.get(i + 1).or(best);
                    }
                    Err(i) => {
                        if let Some(e) = cur.entries.get(i) {
                            best = Some(e);
                        }
                        if cur.is_leaf() {
                            return best;
                        }
                        cur = &cur.children[i];
                    }
                }
            }
        })
    }

    fn prev_entry<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        Self::with_key_cmp(src, key, atoms, |cmp| {
            let mut best: Option<&OrderedEntry> = None;
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => {
                        if !cur.is_leaf() {
                            return Some(cur.children[i].last_entry());
                        }
                        return i.checked_sub(1).map(|p| &cur.entries[p]).or(best);
                    }
                    Err(i) => {
                        if i > 0 {
                            best = Some(&cur.entries[i - 1]);
                        }
                        if cur.is_leaf() {
                            return best;
                        }
                        cur = &cur.children[i];
                    }
                }
            }
        })
    }

    fn get_by_rank(&self, mut rank: usize) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        if rank >= cur.subtree_len {
            return None;
        }
        loop {
            if cur.is_leaf() {
                return cur.entries.get(rank);
            }
            for i in 0..cur.entries.len() {
                let left_len = cur.children[i].subtree_len;
                if rank < left_len {
                    cur = &cur.children[i];
                    break;
                }
                if rank == left_len {
                    return Some(&cur.entries[i]);
                }
                rank -= left_len + 1;
                if i + 1 == cur.entries.len() {
                    cur = &cur.children[i + 1];
                }
            }
        }
    }

    fn cursor_first(&self) -> BTreeCursor<'_> {
        BTreeCursor::seek_first(self.root.as_ref())
    }

    fn cursor_last(&self) -> BTreeCursor<'_> {
        BTreeCursor::seek_last(self.root.as_ref())
    }

    fn cursor_after<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        forward: bool,
    ) -> BTreeCursor<'_> {
        Self::with_key_cmp(src, key, atoms, |cmp| {
            if forward {
                BTreeCursor::seek_after(self.root.as_ref(), cmp)
            } else {
                BTreeCursor::seek_before(self.root.as_ref(), cmp)
            }
        })
    }

    fn cursor_partly_bound<'a, S: TermSource<'a>>(
        &self,
        src: S,
        pb: RawWord,
        atoms: Option<&AtomTable>,
        forward: bool,
    ) -> BTreeCursor<'_> {
        let Some(atoms) = atoms else {
            return if forward {
                self.cursor_first()
            } else {
                self.cursor_last()
            };
        };
        let mut cmp =
            |entry: &OrderedEntry| cmp_partly_bound(src, pb, &entry.row, entry.key_word, atoms);
        if forward {
            BTreeCursor::seek_partly_bound_forward(self.root.as_ref(), &mut cmp)
        } else {
            BTreeCursor::seek_partly_bound_backward(self.root.as_ref(), &mut cmp)
        }
    }
}

// ============================================================================
// Counter Update Spec (`{Pos, Incr}` / `{Pos, Incr, Threshold, SetValue}`)
// ============================================================================

/// Argument to `EtsTable::update_counter_in_heap`.
#[derive(Clone, Copy, Debug)]
pub struct CounterOp {
    pub pos_1based: usize,
    pub incr: RawWord,
    pub threshold: Option<(RawWord, RawWord)>,
}

impl CounterOp {
    #[inline]
    pub const fn incr(pos_1based: usize, incr: RawWord) -> Self {
        Self {
            pos_1based,
            incr,
            threshold: None,
        }
    }

    #[inline]
    pub const fn with_threshold(
        pos_1based: usize,
        incr: RawWord,
        threshold: RawWord,
        set_value: RawWord,
    ) -> Self {
        Self {
            pos_1based,
            incr,
            threshold: Some((threshold, set_value)),
        }
    }
}

// ============================================================================
// Unified 4-Mode `EtsTable`
// ============================================================================

enum EtsStorage {
    Set(Box<[RwLock<SetShard>], OriginAlloc<Ets>>),
    OrderedSet(RwLock<OrderedSetStore>),
    Bag {
        shards: Box<[RwLock<BagShard>], OriginAlloc<Ets>>,
        dedup_rows: bool,
    },
}

/// Complete 4-mode `SPACE_DETACHED` ETS table (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`)
/// backed by `OriginAlloc<Ets>`.
pub struct EtsTable {
    table_type: EtsTableType,
    keypos_1based: usize,
    atoms: Option<Arc<AtomTable>>,
    fix_count: core::sync::atomic::AtomicUsize,
    /// Objects deleted while the table was fixed: OTP keeps them as pseudo-deleted
    /// until the last fixation ends, and `ets:info(T, stats)` reports them.
    kept: core::sync::atomic::AtomicUsize,
    storage: EtsStorage,
}

impl EtsTable {
    pub fn new(table_type: EtsTableType, keypos_1based: usize) -> Result<Self, HeapErr> {
        Self::create(table_type, keypos_1based, None)
    }

    pub fn with_atoms(
        table_type: EtsTableType,
        keypos_1based: usize,
        atoms: Arc<AtomTable>,
    ) -> Result<Self, HeapErr> {
        Self::create(table_type, keypos_1based, Some(atoms))
    }

    fn create(
        table_type: EtsTableType,
        keypos_1based: usize,
        atoms: Option<Arc<AtomTable>>,
    ) -> Result<Self, HeapErr> {
        if keypos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let storage = match table_type {
            EtsTableType::Set => {
                let mut vec: Vec<RwLock<SetShard>, OriginAlloc<Ets>> =
                    Vec::with_capacity_in(ETS_SHARDS, OriginAlloc::new());
                for _ in 0..ETS_SHARDS {
                    vec.push(RwLock::new(SetShard::default()));
                }
                EtsStorage::Set(vec.into_boxed_slice())
            }
            EtsTableType::OrderedSet => EtsStorage::OrderedSet(RwLock::new(OrderedSetStore::new())),
            EtsTableType::Bag | EtsTableType::DuplicateBag => {
                let mut vec: Vec<RwLock<BagShard>, OriginAlloc<Ets>> =
                    Vec::with_capacity_in(ETS_SHARDS, OriginAlloc::new());
                for _ in 0..ETS_SHARDS {
                    vec.push(RwLock::new(BagShard::default()));
                }
                EtsStorage::Bag {
                    shards: vec.into_boxed_slice(),
                    dedup_rows: table_type == EtsTableType::Bag,
                }
            }
        };
        Ok(Self {
            table_type,
            keypos_1based,
            atoms,
            fix_count: core::sync::atomic::AtomicUsize::new(0),
            kept: core::sync::atomic::AtomicUsize::new(0),
            storage,
        })
    }

    pub fn set_fixed(&self, fix: bool) {
        use core::sync::atomic::Ordering as AOrd;
        if fix {
            self.fix_count.fetch_add(1, AOrd::Relaxed);
        } else {
            let _ = self
                .fix_count
                .try_update(AOrd::Relaxed, AOrd::Relaxed, |n| Some(n.saturating_sub(1)));
            if self.fix_count.load(AOrd::Relaxed) == 0 {
                self.kept.store(0, AOrd::Relaxed);
            }
        }
    }

    #[inline]
    pub fn is_fixed(&self) -> bool {
        self.fix_count.load(core::sync::atomic::Ordering::Relaxed) > 0
    }

    /// Records `n` objects deleted while the table is fixed.
    #[inline]
    pub fn note_kept(&self, n: usize) {
        self.kept
            .fetch_add(n, core::sync::atomic::Ordering::Relaxed);
    }

    /// Objects deleted under the current fixation.
    #[inline]
    pub fn kept(&self) -> usize {
        self.kept.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// `ets:info(T, binary)`: `{Id, Size, Refc}` for every reference-counted
    /// binary the stored objects refer to, one per reference.
    pub fn binary_infos(&self) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        let mut record_row = |row: &DetachedRow| row_binary_refs(row, &mut out);
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    record_row(&e.row);
                }
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let SetSlot::Occupied(e) = slot {
                            record_row(&e.row);
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                record_row(r);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// `erts_internal:ets_lookup_binary_info/2`: the [`Self::binary_infos`]
    /// descriptors of the objects stored under `key`.
    pub fn binary_infos_for_key(
        &self,
        heap: &HeapMut<'_>,
        key: RawWord,
    ) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash)
                    && let SetSlot::Occupied(entry) = &guard.slots[idx]
                {
                    row_binary_refs(&entry.row, &mut out);
                }
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                if let Some(entry) = guard.get(heap, key, self.atoms.as_deref()) {
                    row_binary_refs(&entry.row, &mut out);
                }
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash)
                    && let BagSlot::Occupied(entry) = &guard.slots[idx]
                {
                    for row in &entry.rows {
                        row_binary_refs(row, &mut out);
                    }
                }
            }
        }
        out
    }

    #[inline(always)]
    pub const fn table_type(&self) -> EtsTableType {
        self.table_type
    }

    #[inline(always)]
    pub const fn keypos_1based(&self) -> usize {
        self.keypos_1based
    }

    pub fn len(&self) -> usize {
        match &self.storage {
            EtsStorage::Set(shards) => shards.iter().map(|s| s.read().unwrap().len).sum(),
            EtsStorage::OrderedSet(store) => store.read().unwrap().len(),
            EtsStorage::Bag { shards, .. } => {
                shards.iter().map(|s| s.read().unwrap().row_count).sum()
            }
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Exports `--emit=asm` hot immediate lookup probe (`0` `sret`, `0` `panic_bounds_check`).
    #[inline(never)]
    pub fn lookup_small_or_atom_probe(&self, key: RawWord, pos_1based: usize) -> Option<RawWord> {
        if key.is_direct_ptr() || (key.0 & TAG_MASK) == TAG_OVERFLOW || pos_1based == 0 {
            return None;
        }
        let EtsStorage::Set(shards) = &self.storage else {
            return None;
        };
        let hash = key.phash2_mix32() as u64;
        let shard = shards.get((hash as usize) & ETS_SHARD_MASK)?;
        let guard = shard.read().ok()?;
        guard.lookup_imm_by_hash(key, hash, pos_1based)
    }

    /// Exports `--emit=asm` hot in-place `i61` counter update probe (`0` `sret`, `0` `panic_bounds_check`, `0` allocs).
    #[inline(never)]
    pub fn update_counter_small_probe(
        &self,
        key: RawWord,
        pos_1based: usize,
        incr: i64,
    ) -> Option<RawWord> {
        if key.is_direct_ptr()
            || (key.0 & TAG_MASK) == TAG_OVERFLOW
            || pos_1based == 0
            || pos_1based == self.keypos_1based
        {
            return None;
        }
        let EtsStorage::Set(shards) = &self.storage else {
            return None;
        };
        let hash = key.phash2_mix32() as u64;
        let shard = shards.get((hash as usize) & ETS_SHARD_MASK)?;
        let mut guard = shard.write().ok()?;
        guard.update_counter_small_in_place(key, hash, pos_1based, incr)
    }

    fn validate_tuple_root(&self, heap: &HeapMut<'_>, tuple_root: RawWord) -> Result<(), HeapErr> {
        let Some(tail) = heap.object_tail(tuple_root, TAG_TUPLE) else {
            return Err(HeapErr::BadArg);
        };
        let Some(&hdr) = tail.first() else {
            return Err(HeapErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(HeapErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if self.keypos_1based > arity || tail.get(self.keypos_1based).is_none() {
            return Err(HeapErr::BadArg);
        }
        Ok(())
    }

    pub fn insert(&self, owner: &mut RegionOwner, tuple_root: RawWord) -> Result<(), HeapErr> {
        let mut res = Err(HeapErr::BadArg);
        let _ = owner.with_heap_mut(|heap| {
            res = self.insert_in_heap(heap, tuple_root);
        });
        res
    }

    /// Inserts `tuple_root` (supporting `TAG_OVERFLOW` and arbitrary compound keys) into the table.
    pub fn insert_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<(), HeapErr> {
        let Some(tail) = heap.object_tail(tuple_root, TAG_TUPLE) else {
            return Err(HeapErr::BadArg);
        };
        let Some(&hdr) = tail.first() else {
            return Err(HeapErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(HeapErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if self.keypos_1based > arity {
            return Err(HeapErr::BadArg);
        }
        let Some(obj) = tail.get(..1 + arity) else {
            return Err(HeapErr::BadArg);
        };
        if obj[1..].iter().all(|&w| is_immediate_word(w)) {
            let key_word = obj[self.keypos_1based];
            match &self.storage {
                EtsStorage::Set(shards) => {
                    let hash = key_word.phash2_mix32() as u64;
                    let shard_idx = (hash as usize) & ETS_SHARD_MASK;
                    let mut guard = shards[shard_idx].write().unwrap();
                    guard.upsert_flat_immediate_tuple(hash, key_word, obj);
                }
                EtsStorage::OrderedSet(store) => {
                    let mut guard = store.write().unwrap();
                    if let Some(existing) = guard.get_mut(&*heap, key_word, self.atoms.as_deref()) {
                        existing.row.overwrite_with_flat_immediate_tuple(obj);
                        existing.key_word = key_word;
                    } else {
                        let row = DetachedRow::from_flat_immediate_tuple(obj, SPACE_DETACHED);
                        guard.insert(OrderedEntry { key_word, row }, true, self.atoms.as_deref());
                    }
                }
                EtsStorage::Bag { shards, dedup_rows } => {
                    let hash = key_word.phash2_mix32() as u64;
                    let shard_idx = (hash as usize) & ETS_SHARD_MASK;
                    let row = DetachedRow::from_flat_immediate_tuple(obj, SPACE_DETACHED);
                    let mut guard = shards[shard_idx].write().unwrap();
                    guard.insert_row(hash, key_word, row, *dedup_rows);
                }
            }
            return Ok(());
        }

        let row = DetachedRow::from_heap_mut(heap, tuple_root)?;
        let key_word = row
            .root_tuple_element_1based(self.keypos_1based)
            .ok_or(HeapErr::BadArg)?;
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&row, key_word);
                let shard_idx = (hash as usize) & ETS_SHARD_MASK;
                let mut guard = shards[shard_idx].write().unwrap();
                guard.insert_row(hash, key_word, row);
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                guard.insert(OrderedEntry { key_word, row }, true, self.atoms.as_deref());
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let hash = hash_term_exact(&row, key_word);
                let shard_idx = (hash as usize) & ETS_SHARD_MASK;
                let mut guard = shards[shard_idx].write().unwrap();
                guard.insert_row(hash, key_word, row, *dedup_rows);
            }
        }
        Ok(())
    }

    /// Inserts `tuple_root` only if `key` is not already present (`ets:insert_new/2`).
    pub fn insert_new_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<bool, HeapErr> {
        self.validate_tuple_root(heap, tuple_root)?;
        let row = DetachedRow::from_heap_mut(heap, tuple_root)?;
        let key_word = row
            .root_tuple_element_1based(self.keypos_1based)
            .ok_or(HeapErr::BadArg)?;
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&row, key_word);
                let shard_idx = (hash as usize) & ETS_SHARD_MASK;
                let mut guard = shards[shard_idx].write().unwrap();
                if guard.find_slot_index(&row, key_word, hash).is_some() {
                    return Ok(false);
                }
                guard.insert_row(hash, key_word, row);
                Ok(true)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                Ok(guard.insert(OrderedEntry { key_word, row }, false, self.atoms.as_deref()))
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let hash = hash_term_exact(&row, key_word);
                let shard_idx = (hash as usize) & ETS_SHARD_MASK;
                let mut guard = shards[shard_idx].write().unwrap();
                if guard.find_slot_index(&row, key_word, hash).is_some() {
                    return Ok(false);
                }
                guard.insert_row(hash, key_word, row, *dedup_rows);
                Ok(true)
            }
        }
    }

    pub fn member_in_heap(&self, heap: &HeapMut<'_>, key: RawWord) -> bool {
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                guard.find_slot_index(heap, key, hash).is_some()
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                guard.get(heap, key, self.atoms.as_deref()).is_some()
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                guard.find_slot_index(heap, key, hash).is_some()
            }
        }
    }

    /// OTP `ets:lookup(Tab, Key)` — returns `[Row, ...]` or `[]`.
    pub fn lookup_in_heap(&self, heap: &mut HeapMut<'_>, key: RawWord) -> RawWord {
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash) else {
                    return RawWord::nil();
                };
                let SetSlot::Occupied(entry) = &guard.slots[idx] else {
                    return RawWord::nil();
                };
                let copied = entry.row.copy_to_heap(heap, entry.row.root);
                heap.alloc_cons(copied, RawWord::nil())
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let Some(entry) = guard.get(&*heap, key, self.atoms.as_deref()) else {
                    return RawWord::nil();
                };
                let copied = entry.row.copy_to_heap(heap, entry.row.root);
                heap.alloc_cons(copied, RawWord::nil())
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash) else {
                    return RawWord::nil();
                };
                let BagSlot::Occupied(entry) = &guard.slots[idx] else {
                    return RawWord::nil();
                };
                let mut acc = RawWord::nil();
                for row in entry.rows.iter().rev() {
                    let copied = row.copy_to_heap(heap, row.root);
                    acc = heap.alloc_cons(copied, acc);
                }
                acc
            }
        }
    }

    /// OTP `ets:lookup_element(Tab, Key, Pos)`: returns element for `Set`/`OrderedSet`,
    /// or list of elements in insertion order for `Bag`/`DuplicateBag`.
    pub fn lookup_element_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        pos_1based: usize,
    ) -> Result<RawWord, HeapErr> {
        if pos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                let idx = guard
                    .find_slot_index(&*heap, key, hash)
                    .ok_or(HeapErr::BadArg)?;
                let SetSlot::Occupied(entry) = &guard.slots[idx] else {
                    return Err(HeapErr::BadArg);
                };
                let elem = entry
                    .row
                    .root_tuple_element_1based(pos_1based)
                    .ok_or(HeapErr::BadArg)?;
                if !elem.is_direct_ptr() {
                    Ok(elem)
                } else {
                    Ok(entry.row.copy_to_heap(heap, elem))
                }
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let entry = guard
                    .get(&*heap, key, self.atoms.as_deref())
                    .ok_or(HeapErr::BadArg)?;
                let row = &entry.row;
                let elem = row
                    .root_tuple_element_1based(pos_1based)
                    .ok_or(HeapErr::BadArg)?;
                if !elem.is_direct_ptr() {
                    Ok(elem)
                } else {
                    Ok(row.copy_to_heap(heap, elem))
                }
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key);
                let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                let idx = guard
                    .find_slot_index(&*heap, key, hash)
                    .ok_or(HeapErr::BadArg)?;
                let BagSlot::Occupied(entry) = &guard.slots[idx] else {
                    return Err(HeapErr::BadArg);
                };
                let mut elems = Vec::with_capacity(entry.rows.len());
                for row in &entry.rows {
                    let elem = row
                        .root_tuple_element_1based(pos_1based)
                        .ok_or(HeapErr::BadArg)?;
                    elems.push((row, elem));
                }
                let mut acc = RawWord::nil();
                for (row, elem) in elems.into_iter().rev() {
                    let val = if !elem.is_direct_ptr() {
                        elem
                    } else {
                        row.copy_to_heap(heap, elem)
                    };
                    acc = heap.alloc_cons(val, acc);
                }
                Ok(acc)
            }
        }
    }

    /// OTP `ets:take(Tab, Key)` — removes and returns `[Row, ...]` or `[]`.
    pub fn take_in_heap(&self, heap: &mut HeapMut<'_>, key: RawWord) -> RawWord {
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash) else {
                    return RawWord::nil();
                };
                let Some(row) = guard.remove_at(idx) else {
                    return RawWord::nil();
                };
                drop(guard);
                let copied = row.copy_to_heap(heap, row.root);
                heap.alloc_cons(copied, RawWord::nil())
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let Some(entry) = guard.remove(&*heap, key, self.atoms.as_deref()) else {
                    return RawWord::nil();
                };
                drop(guard);
                let copied = entry.row.copy_to_heap(heap, entry.row.root);
                heap.alloc_cons(copied, RawWord::nil())
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash) else {
                    return RawWord::nil();
                };
                let Some(rows) = guard.remove_bucket_at(idx) else {
                    return RawWord::nil();
                };
                drop(guard);
                let mut acc = RawWord::nil();
                for row in rows.iter().rev() {
                    let copied = row.copy_to_heap(heap, row.root);
                    acc = heap.alloc_cons(copied, acc);
                }
                acc
            }
        }
    }

    /// OTP `ets:delete(Tab, Key)`.
    pub fn delete_key_in_heap(&self, heap: &HeapMut<'_>, key: RawWord) -> bool {
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash) {
                    guard.remove_at(idx).is_some()
                } else {
                    false
                }
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                guard.remove(heap, key, self.atoms.as_deref()).is_some()
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash) {
                    guard.remove_bucket_at(idx).is_some()
                } else {
                    false
                }
            }
        }
    }

    /// OTP `ets:delete_object(Tab, Object)`. Returns number of deleted row instances.
    pub fn delete_object_in_heap(
        &self,
        heap: &HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<usize, HeapErr> {
        self.validate_tuple_root(heap, tuple_root)?;
        let tail = heap
            .object_tail(tuple_root, TAG_TUPLE)
            .ok_or(HeapErr::BadArg)?;
        let key = *tail.get(self.keypos_1based).ok_or(HeapErr::BadArg)?;
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash)
                    && let SetSlot::Occupied(entry) = &guard.slots[idx]
                    && term_eq_exact_cross(&entry.row, entry.row.root, heap, tuple_root)
                {
                    guard.remove_at(idx);
                    return Ok(1);
                }
                Ok(0)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                if guard
                    .remove_if(heap, key, self.atoms.as_deref(), |entry| {
                        term_eq_exact_cross(&entry.row, entry.row.root, heap, tuple_root)
                    })
                    .is_some()
                {
                    return Ok(1);
                }
                Ok(0)
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                let Some(idx) = guard.find_slot_index(heap, key, hash) else {
                    return Ok(0);
                };
                let (removed, become_empty) =
                    if let BagSlot::Occupied(entry) = &mut guard.slots[idx] {
                        let before = entry.rows.len();
                        entry
                            .rows
                            .retain(|r| !term_eq_exact_cross(r, r.root, heap, tuple_root));
                        let rem = before - entry.rows.len();
                        (rem, entry.rows.is_empty())
                    } else {
                        (0, false)
                    };
                guard.row_count -= removed;
                if become_empty {
                    let _ = core::mem::replace(&mut guard.slots[idx], BagSlot::Tombstone);
                    guard.key_count -= 1;
                    guard.tombstones += 1;
                }
                Ok(removed)
            }
        }
    }

    pub fn delete_all_objects(&self) {
        match &self.storage {
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    *s.write().unwrap() = SetShard::default();
                }
            }
            EtsStorage::OrderedSet(store) => {
                store.write().unwrap().clear();
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    *s.write().unwrap() = BagShard::default();
                }
            }
        }
    }

    /// OTP `ets:update_element(Tab, Key, [{Pos, Val}])`: returns `Ok(true)` if key existed,
    /// `Ok(false)` if missing, `Err(BadArg)` on `bag`/`duplicate_bag` or invalid `Pos`.
    pub fn update_element_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        updates: &[(usize, RawWord)],
    ) -> Result<bool, HeapErr> {
        if matches!(
            self.table_type,
            EtsTableType::Bag | EtsTableType::DuplicateBag
        ) {
            return Err(HeapErr::BadArg);
        }
        for &(pos, _) in updates {
            if pos == 0 || pos == self.keypos_1based {
                return Err(HeapErr::BadArg);
            }
        }
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash) else {
                    return Ok(false);
                };
                let SetSlot::Occupied(entry) = &mut guard.slots[idx] else {
                    return Ok(false);
                };
                let arity = entry.row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
                for &(pos, _) in updates {
                    if pos > arity {
                        return Err(HeapErr::BadArg);
                    }
                }
                if updates.is_empty() {
                    return Ok(true);
                }
                let root_idx = entry.row.root.ptr_index();
                if updates.iter().all(|&(pos, new_val)| {
                    is_immediate_word(new_val)
                        && entry
                            .row
                            .words
                            .get(root_idx + pos)
                            .is_some_and(|&old| is_immediate_word(old))
                }) {
                    for &(pos, new_val) in updates {
                        entry.row.words[root_idx + pos] = new_val;
                    }
                    return Ok(true);
                }
                let updated = rebuild_row_with_updates(&entry.row, heap, updates)?;
                let new_key = updated
                    .root_tuple_element_1based(self.keypos_1based)
                    .ok_or(HeapErr::BadArg)?;
                entry.row = updated;
                entry.key_word = new_key;
                Ok(true)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let Some(entry) = guard.get_mut(&*heap, key, self.atoms.as_deref()) else {
                    return Ok(false);
                };
                let arity = entry.row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
                for &(pos, _) in updates {
                    if pos > arity {
                        return Err(HeapErr::BadArg);
                    }
                }
                if updates.is_empty() {
                    return Ok(true);
                }
                let root_idx = entry.row.root.ptr_index();
                if updates.iter().all(|&(pos, new_val)| {
                    is_immediate_word(new_val)
                        && entry
                            .row
                            .words
                            .get(root_idx + pos)
                            .is_some_and(|&old| is_immediate_word(old))
                }) {
                    for &(pos, new_val) in updates {
                        entry.row.words[root_idx + pos] = new_val;
                    }
                    return Ok(true);
                }
                let updated = rebuild_row_with_updates(&entry.row, heap, updates)?;
                let new_key = updated
                    .root_tuple_element_1based(self.keypos_1based)
                    .ok_or(HeapErr::BadArg)?;
                entry.row = updated;
                entry.key_word = new_key;
                Ok(true)
            }
            EtsStorage::Bag { .. } => Err(HeapErr::BadArg),
        }
    }

    /// OTP `ets:update_counter(Tab, Key, Op)` — atomic `Small` fast path + seamless `i61 <-> BigInt`
    /// promotion/demotion and `{Pos, Incr, Threshold, SetValue}` reset.
    pub fn update_counter_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        op: CounterOp,
    ) -> Result<RawWord, HeapErr> {
        let mut results = self.update_counter_many_in_heap(heap, key, &[op])?;
        Ok(results.pop().unwrap_or(RawWord::small(0)))
    }

    /// Atomic multi-op `ets:update_counter(Tab, Key, [Op, ...])`.
    pub fn update_counter_many_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        ops: &[CounterOp],
    ) -> Result<Vec<RawWord>, HeapErr> {
        if matches!(
            self.table_type,
            EtsTableType::Bag | EtsTableType::DuplicateBag
        ) || ops.is_empty()
        {
            return Err(HeapErr::BadArg);
        }
        for op in ops {
            if op.pos_1based == 0 || op.pos_1based == self.keypos_1based {
                return Err(HeapErr::BadArg);
            }
        }

        // Fast `Small`-only 1-op path for `Set` without touching `HeapMut`!
        if ops.len() == 1
            && ops[0].threshold.is_none()
            && let Some(incr_i) = ops[0].incr.as_small()
            && let EtsStorage::Set(_) = &self.storage
            && !key.is_direct_ptr()
            && (key.0 & TAG_MASK) != TAG_OVERFLOW
            && let Some(res) = self.update_counter_small_probe(key, ops[0].pos_1based, incr_i)
        {
            return Ok(vec![res]);
        }

        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let mut guard = shards[(hash as usize) & ETS_SHARD_MASK].write().unwrap();
                let idx = guard
                    .find_slot_index(&*heap, key, hash)
                    .ok_or(HeapErr::BadArg)?;
                let SetSlot::Occupied(entry) = &mut guard.slots[idx] else {
                    return Err(HeapErr::BadArg);
                };
                apply_counter_ops_on_row(
                    &mut entry.row,
                    &mut entry.key_word,
                    self.keypos_1based,
                    heap,
                    ops,
                )
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let entry = guard
                    .get_mut(&*heap, key, self.atoms.as_deref())
                    .ok_or(HeapErr::BadArg)?;
                apply_counter_ops_on_row(
                    &mut entry.row,
                    &mut entry.key_word,
                    self.keypos_1based,
                    heap,
                    ops,
                )
            }
            EtsStorage::Bag { .. } => Err(HeapErr::BadArg),
        }
    }

    // --- Navigation (`first`, `last`, `next`, `prev`, `slot`, `tab2list`) ---

    pub fn first_in_heap(&self, heap: &mut HeapMut<'_>) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let first = guard.first()?;
                Some(first.row.copy_to_heap(heap, first.key_word))
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let SetSlot::Occupied(e) = slot {
                            return Some(e.row.copy_to_heap(heap, e.key_word));
                        }
                    }
                }
                None
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let BagSlot::Occupied(e) = slot
                            && let Some(row) = e.rows.first()
                        {
                            return Some(row.copy_to_heap(heap, e.key_word));
                        }
                    }
                }
                None
            }
        }
    }

    /// `ets:last/1`. A hash table's last key is its first (`db_last_hash` is
    /// `db_first_hash` in `erl_db_hash.c`).
    pub fn last_in_heap(&self, heap: &mut HeapMut<'_>) -> Option<RawWord> {
        let EtsStorage::OrderedSet(store) = &self.storage else {
            return self.first_in_heap(heap);
        };
        let guard = store.read().unwrap();
        let last = guard.last()?;
        Some(last.row.copy_to_heap(heap, last.key_word))
    }

    pub fn next_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
    ) -> Result<Option<RawWord>, HeapErr> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                Ok(guard
                    .next_entry(&*heap, key, self.atoms.as_deref())
                    .map(|e| e.row.copy_to_heap(heap, e.key_word)))
            }
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let start_shard = (hash as usize) & ETS_SHARD_MASK;
                let mut after_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    match guard.find_slot_index(&*heap, key, hash) {
                        Some(slot_idx) => slot_idx + 1,
                        // A key deleted under a fixation still has its place in
                        // the walk, as OTP's pseudo-deleted object does.
                        None if self.is_fixed() && !guard.slots.is_empty() => {
                            ((hash >> 4) as usize) & (guard.slots.len() - 1)
                        }
                        None => return Err(HeapErr::BadArg),
                    }
                };
                for s_idx in start_shard..ETS_SHARDS {
                    let guard = shards[s_idx].read().unwrap();
                    for slot in guard.slots.get(after_slot..).unwrap_or(&[]) {
                        if let SetSlot::Occupied(e) = slot {
                            return Ok(Some(e.row.copy_to_heap(heap, e.key_word)));
                        }
                    }
                    after_slot = 0;
                }
                Ok(None)
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key);
                let start_shard = (hash as usize) & ETS_SHARD_MASK;
                let mut after_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    match guard.find_slot_index(&*heap, key, hash) {
                        Some(slot_idx) => slot_idx + 1,
                        // A key deleted under a fixation still has its place in
                        // the walk, as OTP's pseudo-deleted object does.
                        None if self.is_fixed() && !guard.slots.is_empty() => {
                            ((hash >> 4) as usize) & (guard.slots.len() - 1)
                        }
                        None => return Err(HeapErr::BadArg),
                    }
                };
                for s_idx in start_shard..ETS_SHARDS {
                    let guard = shards[s_idx].read().unwrap();
                    for slot in guard.slots.get(after_slot..).unwrap_or(&[]) {
                        if let BagSlot::Occupied(e) = slot
                            && let Some(r) = e.rows.first()
                        {
                            return Ok(Some(r.copy_to_heap(heap, e.key_word)));
                        }
                    }
                    after_slot = 0;
                }
                Ok(None)
            }
        }
    }

    /// `ets:prev/2`. A hash table's previous key is its next one
    /// (`db_prev_hash` is `db_next_hash` in `erl_db_hash.c`).
    pub fn prev_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
    ) -> Result<Option<RawWord>, HeapErr> {
        let EtsStorage::OrderedSet(store) = &self.storage else {
            return self.next_in_heap(heap, key);
        };
        let guard = store.read().unwrap();
        Ok(guard
            .prev_entry(&*heap, key, self.atoms.as_deref())
            .map(|e| e.row.copy_to_heap(heap, e.key_word)))
    }

    /// The number of `ets:slot/2` slots: an ordered table's objects, a hash
    /// table's buckets.
    pub fn slot_count(&self) -> usize {
        match &self.storage {
            EtsStorage::OrderedSet(store) => store.read().unwrap().len(),
            EtsStorage::Set(shards) => shards.iter().map(|s| s.read().unwrap().slots.len()).sum(),
            EtsStorage::Bag { shards, .. } => {
                shards.iter().map(|s| s.read().unwrap().slots.len()).sum()
            }
        }
    }

    pub fn slot_in_heap(&self, heap: &mut HeapMut<'_>, pos_0based: usize) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let e = guard.get_by_rank(pos_0based)?;
                let copied = e.row.copy_to_heap(heap, e.row.root);
                Some(heap.alloc_cons(copied, RawWord::nil()))
            }
            // A hash table's slot is a bucket, as in `db_slot_hash`: possibly
            // empty, numbered across the shards as the chunked select walks them.
            EtsStorage::Set(shards) => {
                let mut rem = pos_0based;
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    if let Some(slot) = guard.slots.get(rem) {
                        let SetSlot::Occupied(e) = slot else {
                            return Some(RawWord::nil());
                        };
                        let copied = e.row.copy_to_heap(heap, e.row.root);
                        return Some(heap.alloc_cons(copied, RawWord::nil()));
                    }
                    rem -= guard.slots.len();
                }
                None
            }
            EtsStorage::Bag { shards, .. } => {
                let mut rem = pos_0based;
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    if let Some(slot) = guard.slots.get(rem) {
                        let BagSlot::Occupied(e) = slot else {
                            return Some(RawWord::nil());
                        };
                        let mut acc = RawWord::nil();
                        for r in e.rows.iter().rev() {
                            let copied = r.copy_to_heap(heap, r.root);
                            acc = heap.alloc_cons(copied, acc);
                        }
                        return Some(acc);
                    }
                    rem -= guard.slots.len();
                }
                None
            }
        }
    }

    pub fn tab2list_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        let mut rows: Vec<RawWord> = Vec::new();
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                rows.reserve(guard.len());
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    rows.push(e.row.copy_to_heap(heap, e.row.root));
                }
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let SetSlot::Occupied(e) = slot {
                            rows.push(e.row.copy_to_heap(heap, e.row.root));
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                rows.push(r.copy_to_heap(heap, r.root));
                            }
                        }
                    }
                }
            }
        }
        let mut acc = RawWord::nil();
        for w in rows.into_iter().rev() {
            acc = heap.alloc_cons(w, acc);
        }
        acc
    }

    // --- Select / Count / Delete / MatchObject ---

    pub fn select_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
    ) -> RawWord {
        let mut scan = ScanState::new();
        let mut out_words: Vec<RawWord> = Vec::new();

        self.for_each_row_with_key_hint(ms, |row| {
            if let Some(m) = ms.run_row(row, &mut scan, self.atoms.as_deref(), host) {
                let val = ms.value_to_heap(row, &scan, &m, heap);
                out_words.push(val);
            }
        });

        let mut acc = RawWord::nil();
        for w in out_words.into_iter().rev() {
            acc = heap.alloc_cons(w, acc);
        }
        acc
    }

    pub fn select_count(&self, ms: &CompiledMatchSpec, host: &dyn Host) -> usize {
        let mut scan = ScanState::new();
        let mut count = 0usize;
        self.for_each_row_with_key_hint(ms, |row| {
            if let Some(m) = ms.run_row(row, &mut scan, self.atoms.as_deref(), host)
                && CompiledMatchSpec::is_true(&m)
            {
                count += 1;
            }
        });
        count
    }

    pub fn select_delete(&self, ms: &CompiledMatchSpec, host: &dyn Host) -> usize {
        let mut scan = ScanState::new();
        let mut deleted = 0usize;
        let atoms = self.atoms.as_deref();

        match &self.storage {
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let mut guard = s.write().unwrap();
                    for idx in 0..guard.slots.len() {
                        let should_del = match &guard.slots[idx] {
                            SetSlot::Occupied(e) => ms
                                .run_row(&e.row, &mut scan, atoms, host)
                                .is_some_and(|m| CompiledMatchSpec::is_true(&m)),
                            _ => false,
                        };
                        if should_del {
                            guard.remove_at(idx);
                            deleted += 1;
                        }
                    }
                }
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let mut to_delete: Vec<usize> = Vec::new();
                {
                    let mut cursor = guard.cursor_first();
                    let mut rank = 0usize;
                    while let Some(entry) = cursor.next_forward() {
                        if ms
                            .run_row(&entry.row, &mut scan, atoms, host)
                            .is_some_and(|m| CompiledMatchSpec::is_true(&m))
                        {
                            to_delete.push(rank);
                        }
                        rank += 1;
                    }
                }
                deleted += to_delete.len();
                if to_delete.len() == guard.len() {
                    guard.clear();
                } else {
                    for rank in to_delete.into_iter().rev() {
                        let _ = guard.remove_by_rank(rank);
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let mut guard = s.write().unwrap();
                    for idx in 0..guard.slots.len() {
                        let (d, empty_now) = if let BagSlot::Occupied(entry) = &mut guard.slots[idx]
                        {
                            let before = entry.rows.len();
                            entry.rows.retain(|r| {
                                !ms.run_row(r, &mut scan, atoms, host)
                                    .is_some_and(|m| CompiledMatchSpec::is_true(&m))
                            });
                            let d = before - entry.rows.len();
                            (d, entry.rows.is_empty())
                        } else {
                            (0, false)
                        };
                        deleted += d;
                        guard.row_count -= d;
                        if empty_now {
                            let _ = core::mem::replace(&mut guard.slots[idx], BagSlot::Tombstone);
                            guard.key_count -= 1;
                            guard.tombstones += 1;
                        }
                    }
                }
            }
        }
        deleted
    }

    pub fn match_object_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        pat_word: RawWord,
    ) -> Result<RawWord, HeapErr> {
        let ms = CompiledMatchSpec::compile_match_object_from_heap(heap, atoms, pat_word)?;
        // A pattern has no special forms, so no process is consulted.
        let host = crate::match_spec::LocalProcess {
            self_pid: RawWord::nil(),
            node: 0,
        };
        Ok(self.select_in_heap(heap, &ms, &host))
    }

    /// Bounded range select over an `ordered_set` B-tree from `from` (forward or
    /// `backward`), appending each match's value to `found` in visit order and
    /// counting it in `got`. Without `found`, counts only matches whose value is
    /// `true`. Stops at `end_condition` (a partly bound key), at `chunk` matches
    /// when `chunk > 0`, or at `budget` visited objects.
    #[allow(clippy::too_many_arguments)]
    pub fn ordered_select_walk(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        from: WalkFrom,
        backward: bool,
        end_condition: Option<RawWord>,
        chunk: usize,
        budget: usize,
        mut found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> Result<OrderedWalk, HeapErr> {
        let EtsStorage::OrderedSet(store) = &self.storage else {
            return Err(HeapErr::BadArg);
        };
        let atoms = self.atoms.as_deref();
        let guard = store.read().unwrap();
        let forward = !backward;
        let mut cursor = match from {
            WalkFrom::End => {
                if forward {
                    guard.cursor_first()
                } else {
                    guard.cursor_last()
                }
            }
            WalkFrom::After(key) => guard.cursor_after(&*heap, key, atoms, forward),
            WalkFrom::PartlyBound(pb) => guard.cursor_partly_bound(&*heap, pb, atoms, forward),
        };
        let mut scan = ScanState::new();
        let mut last: Option<&OrderedEntry> = None;
        let mut visits = 0usize;
        let mut exhausted = false;
        let past_end = if backward {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        while let Some(entry) = cursor.next(forward) {
            if let (Some(end), Some(atoms)) = (end_condition, atoms)
                && cmp_partly_bound(&*heap, end, &entry.row, entry.key_word, atoms) == past_end
            {
                break;
            }
            last = Some(entry);
            if let Some(m) = ms.run_row(&entry.row, &mut scan, atoms, host) {
                take_match(ms, &entry.row, &scan, &m, heap, found.as_deref_mut(), got);
            }
            visits += 1;
            if visits >= budget {
                exhausted = true;
                break;
            }
            if chunk > 0 && *got == chunk {
                break;
            }
        }
        let last = last.map(|entry| entry.row.copy_to_heap(heap, entry.key_word));
        Ok(OrderedWalk { last, exhausted })
    }

    /// Matches the object of an ordered table whose key is `key`, if any. A
    /// match's value goes to `found`; without it, a match whose value is `true`
    /// is counted in `got`.
    pub fn ordered_select_key(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        key: RawWord,
        found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> Result<(), HeapErr> {
        let EtsStorage::OrderedSet(store) = &self.storage else {
            return Err(HeapErr::BadArg);
        };
        let atoms = self.atoms.as_deref();
        let guard = store.read().unwrap();
        if let Some(entry) = guard.get(&*heap, key, atoms) {
            let mut scan = ScanState::new();
            if let Some(m) = ms.run_row(&entry.row, &mut scan, atoms, host) {
                take_match(ms, &entry.row, &scan, &m, heap, found, got);
            }
        }
        Ok(())
    }

    /// One pass of `erl_db_hash.c`'s select over a hash table, from slot
    /// `slot_ix` of the table's slots numbered in order, pushing each match
    /// onto the front of `match_list`. A slot is matched whole; with a `chunk`,
    /// the pass stops between slots once `got` reaches it. Returns the slot to
    /// resume from, or `None` at the end of the table.
    ///
    /// # Errors
    /// `HeapErr::BadArg` for a slot past the end of the table.
    #[allow(clippy::too_many_arguments)]
    pub fn hash_select_walk(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        slot_ix: usize,
        chunk: usize,
        match_list: &mut std::collections::VecDeque<RawWord>,
        got: &mut usize,
    ) -> Result<Option<usize>, HeapErr> {
        let atoms = self.atoms.as_deref();
        let mut scan = ScanState::new();
        let mut visit = |heap: &mut HeapMut<'_>, row: &DetachedRow, got: &mut usize| {
            if let Some(m) = ms.run_row(row, &mut scan, atoms, host) {
                match_list.push_front(ms.value_to_heap(row, &scan, &m, heap));
                *got += 1;
            }
        };
        macro_rules! walk_shards {
            ($shards:expr, |$slot:ident, $heap:ident, $got:ident| $body:block) => {{
                let lens: Vec<usize> = $shards
                    .iter()
                    .map(|s| s.read().unwrap().slots.len())
                    .collect();
                let total: usize = lens.iter().sum();
                if total == 0 {
                    return Ok(None);
                }
                if slot_ix >= total {
                    return Err(HeapErr::BadArg);
                }
                let mut ix = slot_ix;
                let (mut shard, mut local) = (0usize, slot_ix);
                while local >= lens[shard] {
                    local -= lens[shard];
                    shard += 1;
                }
                while shard < lens.len() {
                    let guard = $shards[shard].read().unwrap();
                    while local < guard.slots.len() {
                        {
                            let $slot = &guard.slots[local];
                            let $heap = &mut *heap;
                            let $got = &mut *got;
                            $body
                        }
                        local += 1;
                        ix += 1;
                        if ix >= total {
                            return Ok(None);
                        }
                        if chunk > 0 && *got >= chunk {
                            return Ok(Some(ix));
                        }
                    }
                    shard += 1;
                    local = 0;
                }
                Ok(None)
            }};
        }
        match &self.storage {
            EtsStorage::Set(shards) => walk_shards!(shards, |slot, h, g| {
                if let SetSlot::Occupied(e) = slot {
                    visit(h, &e.row, g);
                }
            }),
            EtsStorage::Bag { shards, .. } => walk_shards!(shards, |slot, h, g| {
                // OTP's bucket chain keeps a key's newest object first.
                if let BagSlot::Occupied(e) = slot {
                    for row in e.rows.iter().rev() {
                        visit(h, row, g);
                    }
                }
            }),
            EtsStorage::OrderedSet(_) => Err(HeapErr::BadArg),
        }
    }

    /// Matches the objects of a hash table under each of `keys`, each key once,
    /// pushing matches onto the front of `match_list` (`mpi.key_given`).
    pub fn hash_select_keys(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        keys: &[RawWord],
        match_list: &mut std::collections::VecDeque<RawWord>,
        got: &mut usize,
    ) -> Result<(), HeapErr> {
        let atoms = self.atoms.as_deref();
        let mut scan = ScanState::new();
        for (i, &key) in keys.iter().enumerate() {
            if keys[..i]
                .iter()
                .any(|&seen| term_eq_exact_cross(&*heap, seen, &*heap, key))
            {
                continue;
            }
            let hash = hash_term_exact(&*heap, key);
            let shard = (hash as usize) & ETS_SHARD_MASK;
            let rows: Vec<DetachedRow> = match &self.storage {
                EtsStorage::Set(shards) => {
                    let guard = shards[shard].read().unwrap();
                    match guard
                        .find_slot_index(&*heap, key, hash)
                        .map(|i| &guard.slots[i])
                    {
                        Some(SetSlot::Occupied(e)) => vec![e.row.clone()],
                        _ => Vec::new(),
                    }
                }
                EtsStorage::Bag { shards, .. } => {
                    let guard = shards[shard].read().unwrap();
                    match guard
                        .find_slot_index(&*heap, key, hash)
                        .map(|i| &guard.slots[i])
                    {
                        Some(BagSlot::Occupied(e)) => e.rows.iter().rev().cloned().collect(),
                        _ => Vec::new(),
                    }
                }
                EtsStorage::OrderedSet(_) => return Err(HeapErr::BadArg),
            };
            for row in &rows {
                if let Some(m) = ms.run_row(row, &mut scan, atoms, host) {
                    match_list.push_front(ms.value_to_heap(row, &scan, &m, heap));
                    *got += 1;
                }
            }
        }
        Ok(())
    }

    fn for_each_row_with_key_hint(&self, ms: &CompiledMatchSpec, mut f: impl FnMut(&DetachedRow)) {
        // Fast single-key probe when a single-clause MatchSpec pins `keypos_1based` to a literal.
        if let Some(key_word) = ms.single_literal_key_at(self.keypos_1based) {
            let consts = ms.consts();
            match &self.storage {
                EtsStorage::Set(shards) => {
                    let hash = hash_term_exact(consts, key_word);
                    let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                    if let Some(idx) = guard.find_slot_index(consts, key_word, hash)
                        && let SetSlot::Occupied(e) = &guard.slots[idx]
                    {
                        f(&e.row);
                    }
                    return;
                }
                EtsStorage::OrderedSet(store) => {
                    let guard = store.read().unwrap();
                    if let Some(entry) = guard.get(consts, key_word, self.atoms.as_deref()) {
                        f(&entry.row);
                    }
                    return;
                }
                EtsStorage::Bag { shards, .. } => {
                    let hash = hash_term_exact(consts, key_word);
                    let guard = shards[(hash as usize) & ETS_SHARD_MASK].read().unwrap();
                    if let Some(idx) = guard.find_slot_index(consts, key_word, hash)
                        && let BagSlot::Occupied(e) = &guard.slots[idx]
                    {
                        for r in &e.rows {
                            f(r);
                        }
                    }
                    return;
                }
            }
        }

        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    f(&e.row);
                }
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let SetSlot::Occupied(e) = slot {
                            f(&e.row);
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                f(r);
                            }
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// Chunked select (`erl_db_tree.c`, `erl_db_hash.c`)
// ============================================================================

/// Whether `w` is `'_'` or a match variable `'$N'` (`db_is_variable`).
pub fn is_ms_wildcard<'a, S: TermSource<'a>>(src: S, w: RawWord, atoms: &AtomTable) -> bool {
    let _ = src;
    let Some(id) = w.as_atom() else {
        return false;
    };
    let Some(name) = atoms.resolve(id) else {
        return false;
    };
    if name == "_" {
        return true;
    }
    let Some(digits) = name.strip_prefix('$') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
}

/// `db_is_fully_bound`: no wildcard anywhere and no map, since a map in a
/// pattern matches any superset.
pub fn ms_is_fully_bound<'a, S: TermSource<'a>>(src: S, root: RawWord, atoms: &AtomTable) -> bool {
    let mut stack = vec![root];
    while let Some(w) = stack.pop() {
        if is_ms_wildcard(src, w, atoms) {
            return false;
        }
        match src.ptr_tag(w) {
            Some(TAG_CONS) => {
                if let Some(cell) = src.object_tail(w, TAG_CONS) {
                    stack.extend(cell.iter().take(2).copied());
                }
            }
            Some(TAG_TUPLE) => {
                if let Some(t) = src.object_tail(w, TAG_TUPLE) {
                    let n = RawWord::header_payload(t[0].0);
                    stack.extend(t.iter().skip(1).take(n).copied());
                }
            }
            Some(TAG_BOXED)
                if src.object_tail(w, TAG_BOXED).is_some_and(|t| {
                    matches!(t[0].0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)
                }) =>
            {
                return false;
            }
            _ => {}
        }
    }
    true
}

/// `db_has_map`.
pub fn ms_has_map<'a, S: TermSource<'a>>(src: S, root: RawWord) -> bool {
    let mut stack = vec![root];
    while let Some(w) = stack.pop() {
        match src.ptr_tag(w) {
            Some(TAG_CONS) => {
                if let Some(cell) = src.object_tail(w, TAG_CONS) {
                    stack.extend(cell.iter().take(2).copied());
                }
            }
            Some(TAG_TUPLE) => {
                if let Some(t) = src.object_tail(w, TAG_TUPLE) {
                    let n = RawWord::header_payload(t[0].0);
                    stack.extend(t.iter().skip(1).take(n).copied());
                }
            }
            Some(TAG_BOXED)
                if src.object_tail(w, TAG_BOXED).is_some_and(|t| {
                    matches!(t[0].0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn term_cmp_named<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    atoms: &AtomTable,
) -> Ordering {
    atoms.with_read_slice(|slice| {
        let resolver = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
        term_cmp_cross(sa, a, sb, b, false, Some(&resolver), Some(atoms))
    })
}

/// `cmp_partly_bound`: compares a key pattern whose wildcards match anything
/// against a ground key, element by element through tuples and lists.
pub fn cmp_partly_bound<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    pat_src: SA,
    pat: RawWord,
    key_src: SB,
    key: RawWord,
    atoms: &AtomTable,
) -> Ordering {
    if is_ms_wildcard(pat_src, pat, atoms) {
        return Ordering::Equal;
    }
    match (pat_src.ptr_tag(pat), key_src.ptr_tag(key)) {
        (Some(TAG_CONS), Some(TAG_CONS)) => {
            let (mut a, mut b) = (pat, key);
            loop {
                let (Some(ca), Some(cb)) = (
                    pat_src.object_tail(a, TAG_CONS),
                    key_src.object_tail(b, TAG_CONS),
                ) else {
                    return term_cmp_named(pat_src, a, key_src, b, atoms);
                };
                let c = cmp_partly_bound(pat_src, ca[0], key_src, cb[0], atoms);
                if c != Ordering::Equal {
                    return c;
                }
                let (ta, tb) = (ca[1], cb[1]);
                if pat_src.ptr_tag(ta) != Some(TAG_CONS) || key_src.ptr_tag(tb) != Some(TAG_CONS) {
                    return cmp_partly_bound(pat_src, ta, key_src, tb, atoms);
                }
                a = ta;
                b = tb;
            }
        }
        (Some(TAG_TUPLE), Some(TAG_TUPLE)) => {
            let (Some(ta), Some(tb)) = (
                pat_src.object_tail(pat, TAG_TUPLE),
                key_src.object_tail(key, TAG_TUPLE),
            ) else {
                return term_cmp_named(pat_src, pat, key_src, key, atoms);
            };
            let (na, nb) = (
                RawWord::header_payload(ta[0].0),
                RawWord::header_payload(tb[0].0),
            );
            if na != nb {
                return na.cmp(&nb);
            }
            for i in 1..=na {
                let c = cmp_partly_bound(pat_src, ta[i], key_src, tb[i], atoms);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        }
        _ => term_cmp_named(pat_src, pat, key_src, key, atoms),
    }
}

/// Whether pattern `a` can match a key beyond any pattern `b` can, in direction `toward`.
pub fn partly_bound_can_match<'a, S: TermSource<'a>>(
    src: S,
    a: RawWord,
    b: RawWord,
    toward: Ordering,
    atoms: &AtomTable,
) -> bool {
    can_match_step(src, a, b, toward, atoms).0
}

fn term_def<'a, S: TermSource<'a>>(src: S, w: RawWord) -> u64 {
    if w.0 == dreamvm_core_word::EMPTY_TUPLE_RAW {
        return 2;
    }
    match src.ptr_tag(w) {
        Some(TAG_CONS) => 1,
        Some(TAG_TUPLE) => 2,
        Some(TAG_BOXED) => {
            let sub = src
                .object_tail(w, TAG_BOXED)
                .map_or(0, |t| t[0].0 & HDR_SUBTAG_MASK);
            let canonical = match sub {
                HDR_HEAP_BIN | HDR_SUB_BIN | HDR_REFC_BIN => HDR_HEAP_BIN,
                HDR_FLATMAP | HDR_HAMT_NODE => HDR_FLATMAP,
                other => other,
            };
            0x100 | canonical
        }
        _ if w.as_small().is_some() => 3,
        _ if w.is_atom() => 4,
        _ if w.is_nil() => 5,
        _ => 0x200 | (w.0 & 0xFF),
    }
}

/// Returns `(can_match_beyond, decided)` using canonical BEAM arithmetic term order,
/// stopping at distinct concrete representations (such as `1` vs `1.0`) to match
/// `do_partly_bound_can_match_*` (`erl_db_tree.c`).
fn can_match_step<'a, S: TermSource<'a>>(
    src: S,
    a: RawWord,
    b: RawWord,
    toward: Ordering,
    atoms: &AtomTable,
) -> (bool, bool) {
    let (wa, wb) = (is_ms_wildcard(src, a, atoms), is_ms_wildcard(src, b, atoms));
    if wa {
        return (!wb, true);
    }
    if wb {
        return (false, true);
    }
    if a == b {
        return (false, false);
    }
    if term_def(src, a) != term_def(src, b) {
        return (term_cmp_named(src, a, src, b, atoms) == toward, true);
    }
    match (src.ptr_tag(a), src.ptr_tag(b)) {
        (Some(TAG_TUPLE), Some(TAG_TUPLE)) => {
            let (Some(ta), Some(tb)) =
                (src.object_tail(a, TAG_TUPLE), src.object_tail(b, TAG_TUPLE))
            else {
                return (false, false);
            };
            let (na, nb) = (
                RawWord::header_payload(ta[0].0),
                RawWord::header_payload(tb[0].0),
            );
            if na != nb {
                return (na.cmp(&nb) == toward, true);
            }
            for i in 1..=na {
                let step = can_match_step(src, ta[i], tb[i], toward, atoms);
                if step.0 || step.1 {
                    return step;
                }
            }
            (false, false)
        }
        (Some(TAG_CONS), Some(TAG_CONS)) => {
            let (mut x, mut y) = (a, b);
            loop {
                let (Some(cx), Some(cy)) =
                    (src.object_tail(x, TAG_CONS), src.object_tail(y, TAG_CONS))
                else {
                    return (false, false);
                };
                let step = can_match_step(src, cx[0], cy[0], toward, atoms);
                if step.0 || step.1 {
                    return step;
                }
                if cx[1] == cy[1] {
                    return (false, false);
                }
                if src.ptr_tag(cx[1]) != Some(TAG_CONS) || src.ptr_tag(cy[1]) != Some(TAG_CONS) {
                    return can_match_step(src, cx[1], cy[1], toward, atoms);
                }
                x = cx[1];
                y = cy[1];
            }
        }
        _ => {
            let c = term_cmp_named(src, a, src, b, atoms);
            (c == toward, c != Ordering::Equal)
        }
    }
}

/// Keeps an ordered select's match: its value goes to `found` and counts in
/// `got`, or without `found` it counts when the value is `true`.
fn take_match(
    ms: &CompiledMatchSpec,
    row: &DetachedRow,
    scan: &ScanState,
    m: &RowMatch,
    heap: &mut HeapMut<'_>,
    found: Option<&mut Vec<RawWord>>,
    got: &mut usize,
) {
    match found {
        Some(found) => {
            found.push(ms.value_to_heap(row, scan, m, heap));
            *got += 1;
        }
        None => *got += usize::from(CompiledMatchSpec::is_true(m)),
    }
}

/// Where one `EtsTable::ordered_select_walk` pass starts.
#[derive(Clone, Copy)]
pub enum WalkFrom {
    /// The table's first object, or its last walking backward.
    End,
    /// The object strictly after this key (or strictly before when walking backward).
    After(RawWord),
    /// The first key matching or after this partly bound key (or last matching
    /// or before when walking backward).
    PartlyBound(RawWord),
}

/// The end of one `EtsTable::ordered_select_walk` pass.
pub struct OrderedWalk {
    /// The key of the last object visited, in the caller's heap.
    pub last: Option<RawWord>,
    /// Whether the pass stopped on its visit budget.
    pub exhausted: bool,
}

// ============================================================================
// Row Update & BigInt Counter Helpers
// ============================================================================

fn rebuild_row_with_updates(
    row: &DetachedRow,
    heap: &mut HeapMut<'_>,
    updates: &[(usize, RawWord)],
) -> Result<DetachedRow, HeapErr> {
    let arity = row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
    let root_idx = row.root.ptr_index();
    let mut elems: Vec<RawWord> = row
        .words
        .get(root_idx + 1..root_idx + 1 + arity)
        .ok_or(HeapErr::BadArg)?
        .to_vec();

    // Copy original row elements into a fresh `DetachedRow`, swapping updated positions
    // with values copied from `heap`.
    let mut words: EtsWordVec = Vec::with_capacity_in(row.words.len().max(16), OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
    let mut row_memo: HashMap<u64, RawWord> = HashMap::new();
    let mut heap_memo: HashMap<u64, RawWord> = HashMap::new();

    for &(pos, new_val) in updates {
        let copied = copy_heap_to_slab_iter(
            heap,
            new_val,
            SPACE_DETACHED,
            &mut words,
            &mut shared_bins,
            &mut cold_refs,
            &mut heap_memo,
        )?;
        elems[pos - 1] = copied;
    }

    let mut is_updated = vec![false; arity];
    for &(pos, _) in updates {
        is_updated[pos - 1] = true;
    }
    for (i, slot) in elems.iter_mut().enumerate() {
        if !is_updated[i] {
            *slot = copy_detached_subdag(
                row,
                *slot,
                &mut words,
                &mut shared_bins,
                &mut cold_refs,
                &mut row_memo,
            );
        }
    }

    let tuple_idx = words.len();
    words.push(RawWord::tuple_header(arity));
    words.extend_from_slice(&elems);
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    Ok(DetachedRow {
        words,
        shared_bins,
        cold_refs,
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, tuple_idx),
    })
}

fn copy_detached_subdag(
    src: &DetachedRow,
    root: RawWord,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    cold_refs: &mut EtsColdVec,
    memo: &mut HashMap<u64, RawWord>,
) -> RawWord {
    if !root.is_direct_ptr() {
        return root;
    }
    let mut root_out = RawWord::nil();
    let mut stack: Vec<(usize, bool, RawWord)> = vec![(0, true, root)];
    while let Some((dst_slot, is_root, w)) = stack.pop() {
        let resolved = if w.is_direct_ptr() {
            if let Some(&cached) = memo.get(&w.0) {
                cached
            } else if w.tag() == TAG_CONS {
                let pair = &src.words[w.ptr_index()..w.ptr_index() + 2];
                let dst_idx = words.len();
                words.push(pair[0]);
                words.push(pair[1]);
                let out = RawWord::direct(TAG_CONS, SPACE_DETACHED, dst_idx);
                memo.insert(w.0, out);
                stack.push((dst_idx + 1, false, pair[1]));
                stack.push((dst_idx, false, pair[0]));
                out
            } else {
                let s_idx = w.ptr_index();
                let hdr = src.words[s_idx];
                let layout = decode_layout_ext(hdr.0).expect("valid detached header");
                if layout.marks_refc_bin {
                    let src_bin_id = src.words[s_idx + 1].0 as usize;
                    let dst_bin_id = shared_bins.len() as u32;
                    shared_bins.push(Arc::clone(&src.shared_bins[src_bin_id]));
                    let dst_idx = words.len();
                    words.push(hdr);
                    words.push(RawWord(dst_bin_id as u64));
                    let out = RawWord::direct(w.tag(), SPACE_DETACHED, dst_idx);
                    memo.insert(w.0, out);
                    out
                } else {
                    let obj = &src.words[s_idx..s_idx + layout.total_words];
                    if let Some((slot, generation)) = cold_handle_key(obj) {
                        for cold in row_cold_carriers(src, slot, generation) {
                            push_cold_carrier(cold_refs, cold);
                        }
                    }
                    let dst_idx = words.len();
                    words.extend_from_slice(obj);
                    let out = RawWord::direct(w.tag(), SPACE_DETACHED, dst_idx);
                    memo.insert(w.0, out);
                    for off in (layout.traced_start..layout.traced_end).rev() {
                        stack.push((dst_idx + off, false, obj[off]));
                    }
                    out
                }
            }
        } else {
            w
        };
        if is_root {
            root_out = resolved;
        } else {
            words[dst_slot] = resolved;
        }
    }
    root_out
}

fn apply_counter_ops_on_row(
    row: &mut DetachedRow,
    key_word: &mut RawWord,
    keypos_1based: usize,
    heap: &mut HeapMut<'_>,
    ops: &[CounterOp],
) -> Result<Vec<RawWord>, HeapErr> {
    let arity = row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
    let root_idx = row.root.ptr_index();
    let mut staged_vals: Vec<OwnedBigInt> = Vec::with_capacity(arity);
    let mut is_int_slot = vec![false; arity];
    for (i, flag) in is_int_slot.iter_mut().enumerate() {
        let w = row.words[root_idx + 1 + i];
        match OwnedBigInt::from_compare_source(CmpSrc(&*row), w) {
            Some(bv) => {
                *flag = true;
                staged_vals.push(bv);
            }
            None => staged_vals.push(OwnedBigInt::zero()),
        }
    }

    let mut out_vals: Vec<OwnedBigInt> = Vec::with_capacity(ops.len());
    let mut touched = vec![false; arity];

    for op in ops {
        if op.pos_1based == 0 || op.pos_1based == keypos_1based || op.pos_1based > arity {
            return Err(HeapErr::BadArg);
        }
        let slot_idx = op.pos_1based - 1;
        if !is_int_slot[slot_idx] {
            return Err(HeapErr::BadArg);
        }
        let incr =
            OwnedBigInt::from_compare_source(CmpSrc(&*heap), op.incr).ok_or(HeapErr::BadArg)?;
        let mut next = staged_vals[slot_idx].add_signed(&incr)?;
        if let Some((thr_raw, set_raw)) = op.threshold {
            let thr =
                OwnedBigInt::from_compare_source(CmpSrc(&*heap), thr_raw).ok_or(HeapErr::BadArg)?;
            let set_val =
                OwnedBigInt::from_compare_source(CmpSrc(&*heap), set_raw).ok_or(HeapErr::BadArg)?;
            let triggered = if !incr.neg || incr.is_zero() {
                next.cmp_val(&thr) == Ordering::Greater
            } else {
                next.cmp_val(&thr) == Ordering::Less
            };
            if triggered {
                next = set_val;
            }
        }
        staged_vals[slot_idx] = next.clone();
        touched[slot_idx] = true;
        out_vals.push(next);
    }

    // Fast path: if every touched slot already held a Small and ends as Small, update in place!
    let all_in_place_small = (0..arity).all(|i| {
        !touched[i]
            || (!row.words[root_idx + 1 + i].is_direct_ptr()
                && staged_vals[i].try_as_small().is_some())
    });
    if all_in_place_small {
        for (i, &t) in touched.iter().enumerate() {
            if t {
                row.words[root_idx + 1 + i] = staged_vals[i].try_as_small().unwrap();
            }
        }
    } else {
        // Rebuild compact row with updated BigInt / demoted Small values.
        let mut words: EtsWordVec =
            Vec::with_capacity_in(row.words.len().max(16), OriginAlloc::new());
        words.push(RawWord::nil());
        let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
        let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
        let mut memo: HashMap<u64, RawWord> = HashMap::new();
        let mut new_elems: Vec<RawWord> = Vec::with_capacity(arity);
        for i in 0..arity {
            if touched[i] {
                new_elems.push(staged_vals[i].alloc_in_words(&mut words, SPACE_DETACHED));
            } else {
                let orig = row.words[root_idx + 1 + i];
                new_elems.push(copy_detached_subdag(
                    row,
                    orig,
                    &mut words,
                    &mut shared_bins,
                    &mut cold_refs,
                    &mut memo,
                ));
            }
        }
        let tuple_idx = words.len();
        words.push(RawWord::tuple_header(arity));
        words.extend_from_slice(&new_elems);
        words.shrink_to_fit();
        shared_bins.shrink_to_fit();
        *row = DetachedRow {
            words,
            shared_bins,
            cold_refs,
            root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, tuple_idx),
        };
        *key_word = row
            .root_tuple_element_1based(keypos_1based)
            .ok_or(HeapErr::BadArg)?;
    }

    Ok(out_vals
        .into_iter()
        .map(|v| v.alloc_in_heap(heap))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin_alloc::AllocCategory;

    fn assert_btree_invariants(node: &BTreeNode, is_root: bool) -> (usize, usize) {
        if !is_root {
            assert!(
                node.entries.len() >= BTREE_MIN_KEYS && node.entries.len() <= BTREE_MAX_KEYS,
                "non-root node has {} keys (expected {}..={})",
                node.entries.len(),
                BTREE_MIN_KEYS,
                BTREE_MAX_KEYS
            );
        } else {
            assert!(
                !node.entries.is_empty() && node.entries.len() <= BTREE_MAX_KEYS,
                "root node has {} keys",
                node.entries.len()
            );
        }
        if node.is_leaf() {
            assert_eq!(node.subtree_len, node.entries.len());
            return (node.entries.len(), 1);
        }
        assert_eq!(node.children.len(), node.entries.len() + 1);
        let mut total = node.entries.len();
        let mut expected_height = None;
        for child in &node.children {
            let (sz, h) = assert_btree_invariants(child, false);
            total += sz;
            match expected_height {
                None => expected_height = Some(h),
                Some(prev) => assert_eq!(prev, h, "all B-tree leaves must share depth"),
            }
        }
        assert_eq!(node.subtree_len, total);
        (total, expected_height.unwrap_or(0) + 1)
    }

    fn make_entry(owner: &mut RegionOwner, key: i64, val: i64) -> OrderedEntry {
        let mut row = None;
        let _ = owner.with_heap_mut(|h| {
            let tup = h.alloc_tuple2(RawWord::small(key), RawWord::small(val));
            row = Some(DetachedRow::from_heap_mut(h, tup).unwrap());
        });
        let row = row.unwrap();
        let key_word = row.root_tuple_element_1based(1).unwrap();
        OrderedEntry { key_word, row }
    }

    #[test]
    fn ordered_set_btree_random_insert_delete_navigation_and_ranks() {
        let base_ets = Ets::live_bytes();
        {
            let mut owner = RegionOwner::with_capacity(4096, 1024);
            let mut store = OrderedSetStore::new();
            let mut model: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();

            let mut x = 13u32;
            for step in 0..1200 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let key = ((x >> 8) % 400) as i64 - 200;
                if step % 3 == 0 && model.contains_key(&key) {
                    let (removed, _) = owner
                        .with_heap_mut(|h| store.remove(&*h, RawWord::small(key), None))
                        .unwrap();
                    assert!(removed.is_some());
                    model.remove(&key);
                } else {
                    let val = step as i64;
                    let entry = make_entry(&mut owner, key, val);
                    let was_new = store.insert(entry, true, None);
                    assert_eq!(was_new, model.insert(key, val).is_none());
                }
                assert_eq!(store.len(), model.len());
                if let Some(root) = store.root.as_ref() {
                    let (sz, _) = assert_btree_invariants(root, true);
                    assert_eq!(sz, model.len());
                }
            }

            let keys: Vec<i64> = model.keys().copied().collect();
            // Verify O(log N) rank lookup (`slot`), `first`, `last`, and forward/backward cursors.
            assert_eq!(
                store.first().and_then(|e| e.key_word.as_small()),
                keys.first().copied()
            );
            assert_eq!(
                store.last().and_then(|e| e.key_word.as_small()),
                keys.last().copied()
            );
            for (rank, &k) in keys.iter().enumerate() {
                let got = store.get_by_rank(rank).unwrap();
                assert_eq!(got.key_word.as_small(), Some(k));
                assert_eq!(
                    got.row
                        .root_tuple_element_1based(2)
                        .and_then(RawWord::as_small),
                    Some(model[&k])
                );
            }
            assert!(store.get_by_rank(keys.len()).is_none());

            // Verify `next` and `prev` on both present and absent keys.
            let _ = owner.with_heap_mut(|h| {
                for probe in -210..=210i64 {
                    let exp_next = model
                        .range((std::ops::Bound::Excluded(probe), std::ops::Bound::Unbounded))
                        .next()
                        .map(|(&k, _)| k);
                    let exp_prev = model
                        .range((std::ops::Bound::Unbounded, std::ops::Bound::Excluded(probe)))
                        .next_back()
                        .map(|(&k, _)| k);
                    assert_eq!(
                        store
                            .next_entry(&*h, RawWord::small(probe), None)
                            .and_then(|e| e.key_word.as_small()),
                        exp_next,
                        "next({probe})"
                    );
                    assert_eq!(
                        store
                            .prev_entry(&*h, RawWord::small(probe), None)
                            .and_then(|e| e.key_word.as_small()),
                        exp_prev,
                        "prev({probe})"
                    );
                }

                // Verify cursor_after forward & backward on absent and present keys.
                for probe in [-210i64, -50, 0, 50, 210] {
                    let mut fwd_cur = store.cursor_after(&*h, RawWord::small(probe), None, true);
                    let mut fwd = Vec::new();
                    while let Some(e) = fwd_cur.next_forward() {
                        fwd.push(e.key_word.as_small().unwrap());
                    }
                    let exp_fwd: Vec<i64> = keys.iter().copied().filter(|&k| k > probe).collect();
                    assert_eq!(fwd, exp_fwd);

                    let mut bwd_cur = store.cursor_after(&*h, RawWord::small(probe), None, false);
                    let mut bwd = Vec::new();
                    while let Some(e) = bwd_cur.next_backward() {
                        bwd.push(e.key_word.as_small().unwrap());
                    }
                    let exp_bwd: Vec<i64> =
                        keys.iter().copied().filter(|&k| k < probe).rev().collect();
                    assert_eq!(bwd, exp_bwd);
                }
            });

            // Remove all entries via `remove_by_rank` from alternating ends and verify invariants.
            while store.len() > 0 {
                let target = if store.len().is_multiple_of(2) {
                    store.len() / 2
                } else {
                    0
                };
                assert!(store.remove_by_rank(target).is_some());
                if let Some(root) = store.root.as_ref() {
                    let (sz, _) = assert_btree_invariants(root, true);
                    assert_eq!(sz, store.len());
                }
            }
            assert_eq!(store.len(), 0);
        }
        assert_eq!(Ets::live_bytes(), base_ets);
    }

    #[test]
    fn ordered_set_replaces_1_with_1_0_preserving_beam_arithmetic_order() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let tab = EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
        let mut owner = RegionOwner::with_capacity(2048, 512);
        let _ = owner.with_heap_mut(|h| {
            let a = RawWord::atom(atoms.intern("a"));
            let b = RawWord::atom(atoms.intern("b"));
            let r1 = h.alloc_tuple2(RawWord::small(1), a);
            tab.insert_in_heap(h, r1).unwrap();
            let f1 = h.alloc_float(1.0);
            let r2 = h.alloc_tuple2(f1, b);
            tab.insert_in_heap(h, r2).unwrap();
            assert_eq!(tab.len(), 1);
            // Lookup by integer 1 returns {1.0, b} (key replaced by 1.0!).
            let elem1 = tab.lookup_element_in_heap(h, RawWord::small(1), 1).unwrap();
            let elem2 = tab.lookup_element_in_heap(h, RawWord::small(1), 2).unwrap();
            assert_eq!(elem2, b);
            assert!(elem1.is_direct_ptr(), "replaced key must be float 1.0");
            // insert_new with integer 1 must return false when 1.0 is present.
            assert!(!tab.insert_new_in_heap(h, r1).unwrap());
        });
    }

    #[test]
    fn flat_immediate_tuple_overwrite_and_update_element_allocate_zero_ets_bytes() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ok = RawWord::atom(atoms.intern("ok"));
        let next = RawWord::atom(atoms.intern("next"));
        for ty in [EtsTableType::Set, EtsTableType::OrderedSet] {
            let tab = EtsTable::with_atoms(ty, 1, Arc::clone(&atoms)).unwrap();
            let mut owner = RegionOwner::with_capacity(2048, 512);
            let _ = owner.with_heap_mut(|h| {
                let row1 = h.alloc_tuple(&[RawWord::small(7), RawWord::small(10), ok]);
                tab.insert_in_heap(h, row1).unwrap();
                let ets_after_insert = Ets::live_bytes();

                // Overwriting the existing key with a same-arity flat immediate tuple reuses
                // the existing row slab in place (zero ETS byte delta).
                let row2 = h.alloc_tuple(&[RawWord::small(7), RawWord::small(20), next]);
                tab.insert_in_heap(h, row2).unwrap();
                assert_eq!(
                    Ets::live_bytes(),
                    ets_after_insert,
                    "flat immediate overwrite must not allocate for {ty:?}"
                );
                assert_eq!(
                    tab.lookup_element_in_heap(h, RawWord::small(7), 2).unwrap(),
                    RawWord::small(20)
                );
                assert_eq!(
                    tab.lookup_element_in_heap(h, RawWord::small(7), 3).unwrap(),
                    next
                );

                // In-place immediate update_element also allocates zero ETS bytes.
                assert!(
                    tab.update_element_in_heap(
                        h,
                        RawWord::small(7),
                        &[(2, RawWord::small(99)), (3, ok)]
                    )
                    .unwrap()
                );
                assert_eq!(
                    Ets::live_bytes(),
                    ets_after_insert,
                    "immediate update_element must not allocate for {ty:?}"
                );
                let found = tab.lookup_in_heap(h, RawWord::small(7));
                let cell = h.object_tail(found, TAG_CONS).unwrap();
                let tup = h.object_tail(cell[0], TAG_TUPLE).unwrap();
                assert_eq!(tup[1], RawWord::small(7));
                assert_eq!(tup[2], RawWord::small(99));
                assert_eq!(tup[3], ok);
            });
        }
    }
}
