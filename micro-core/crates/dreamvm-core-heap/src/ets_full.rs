//! Complete 4-mode `SPACE_DETACHED` (`0b11`) ETS engine (`Set`, `OrderedSet`, `Bag`,
//! `DuplicateBag`) backed by `OriginAlloc<Ets>`, supporting `TAG_OVERFLOW` mid-BIF inputs,
//! structural value hashing (`=:=` vs `==`), atomic `update_element` & `update_counter` with
//! `i61 <-> BigInt` promotion/demotion, and the `DirectMatchSpec` bytecode compiler & evaluator.

use core::cmp::Ordering;
use core::hint::cold_path;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT,
    HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW, RawWord, SMALL_MAX,
    SMALL_MIN, SPACE_DETACHED, SPACE_LITERAL, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK,
    TAG_OVERFLOW, TAG_TUPLE,
};

use crate::bigint::{cmp_bigint_f64, cmp_i64_f64_lossless, cmp_int_slices};
use crate::origin_alloc::{Ets, OriginAlloc};
use crate::region::{
    HeaderLayout, HeapErr, HeapMut, RegionOwner, TrackedBinBox, TurnRead, alloc_tracked_bin_box,
    decode_header_layout,
};

pub const ETS_SHARDS: usize = 16;
pub const ETS_SHARD_MASK: usize = ETS_SHARDS - 1;

pub type EtsWordVec = Vec<RawWord, OriginAlloc<Ets>>;
pub type EtsBinVec = Vec<Arc<TrackedBinBox>, OriginAlloc<Ets>>;

/// OTP ETS table mode (`set`, `ordered_set`, `bag`, `duplicate_bag`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EtsTableType {
    Set,
    OrderedSet,
    Bag,
    DuplicateBag,
}

/// Self-contained compact `SPACE_DETACHED` (`0b11`) row slab accounted under `OriginAlloc<Ets>`.
pub struct DetachedRow {
    pub words: EtsWordVec,
    pub shared_bins: EtsBinVec,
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
        Self {
            words,
            shared_bins,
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

impl DetachedRow {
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
    let mut words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut memo: HashMap<u64, RawWord> = HashMap::new();

    let detached_root = copy_heap_to_slab_iter(
        src.0,
        root,
        target_space,
        &mut words,
        &mut shared_bins,
        &mut memo,
    )?;
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    Ok(DetachedRow {
        words,
        shared_bins,
        root: detached_root,
    })
}

fn copy_heap_to_slab_iter(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    target_space: usize,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    memo: &mut HashMap<u64, RawWord>,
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
        let resolved = if let Some(ptr_tag) = is_src_ptr(src_word) {
            if let Some(&cached) = memo.get(&src_word.0) {
                cached
            } else if ptr_tag == TAG_CONS {
                let pair = copy_read_tail(heap, src_word, TAG_CONS).ok_or(HeapErr::BadArg)?;
                let dst_idx = words.len();
                words.push(pair[0]);
                words.push(pair[1]);
                let out = RawWord::direct(TAG_CONS, target_space, dst_idx);
                memo.insert(src_word.0, out);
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
                    memo.insert(src_word.0, out);
                    out
                } else {
                    let dst_idx = words.len();
                    words.extend_from_slice(&obj);
                    let out = RawWord::direct(ptr_tag, target_space, dst_idx);
                    memo.insert(src_word.0, out);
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

fn copy_term_source_to_heap<'a, S: TermSource<'a>>(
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

    if !root.is_direct_ptr() {
        return root;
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
                    template: template.clone(),
                });
                for off in (layout.traced_start..layout.traced_end).rev() {
                    stack.push(Frame::Enter(template[off]));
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

/// Canonical structural value hash (`beam_eq_exact(a, b) => hash_term_exact(a) == hash_term_exact(b)`).
/// Never hashes heap pointer addresses!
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
    cold_path();
    let mut acc: u64 = 0x517C_C1B7_2722_0A95;
    let mut stack: Vec<RawWord> = vec![root];

    while let Some(cur) = stack.pop() {
        let Some(pt) = src.ptr_tag(cur) else {
            acc = mix_hash(acc, splitmix64(cur.0));
            continue;
        };
        match pt {
            TAG_CONS => {
                acc = mix_hash(acc, 0xC051_0001);
                if let Some(pair) = src.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) {
                    stack.push(pair[1]);
                    stack.push(pair[0]);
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
                        stack.push(e);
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
                        acc = mix_hash(acc, 0xB161_0000 ^ u64::from(neg) ^ ((len as u64) << 1));
                        if let Some(limbs) = tail.get(1..1 + len) {
                            for &l in limbs {
                                acc = mix_hash(acc, l.0);
                            }
                        }
                    }
                    HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                        if let Some(bs) = extract_bitstring(src, cur) {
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
                        let pairs = collect_map_pairs(src, cur);
                        acc = mix_hash(acc, 0x4A90_0000 ^ (pairs.len() as u64));
                        let mut xor_acc: u64 = 0;
                        let mut sum_acc: u64 = 0;
                        for (k, v) in pairs {
                            let hk = hash_term_exact_slow(src, k);
                            let hv = hash_term_exact_slow(src, v);
                            let pair_h = splitmix64(hk ^ splitmix64(hv));
                            xor_acc ^= pair_h;
                            sum_acc = sum_acc.wrapping_add(pair_h);
                        }
                        acc = mix_hash(acc, xor_acc);
                        acc = mix_hash(acc, sum_acc);
                    }
                    HDR_LOCAL_REF => {
                        let id = tail.get(1).map_or(0, |w| w.0);
                        acc = mix_hash(acc, 0x2EF0_0001);
                        acc = mix_hash(acc, id);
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
                                stack.push(e);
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
    acc
}

#[inline(always)]
fn read_cons<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<(RawWord, RawWord)> {
    let pair = src.object_tail(w, TAG_CONS)?.get(..2)?;
    Some((pair[0], pair[1]))
}

/// Cross-source exact structural equality (`=:=`, OTP 29).
#[inline(always)]
pub fn term_eq_exact_cross<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
) -> bool {
    let pa = sa.ptr_tag(a);
    let pb = sb.ptr_tag(b);
    if pa.is_none() && pb.is_none() {
        return a.0 == b.0;
    }
    if pa != pb {
        return false;
    }
    term_eq_exact_cross_slow(sa, a, sb, b)
}

#[cold]
#[inline(never)]
fn term_eq_exact_cross_slow<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
) -> bool {
    cold_path();
    let mut stack: Vec<(RawWord, RawWord)> = Vec::new();
    let mut cur_a = a;
    let mut cur_b = b;

    loop {
        let (Some(pta), Some(ptb)) = (sa.ptr_tag(cur_a), sb.ptr_tag(cur_b)) else {
            if sa.ptr_tag(cur_a).is_some() || sb.ptr_tag(cur_b).is_some() || cur_a.0 != cur_b.0 {
                return false;
            }
            match stack.pop() {
                Some((na, nb)) => {
                    cur_a = na;
                    cur_b = nb;
                    continue;
                }
                None => return true,
            }
        };
        if pta != ptb {
            return false;
        }
        match pta {
            TAG_CONS => {
                loop {
                    let (Some((ha, ta)), Some((hb, tb))) =
                        (read_cons(sa, cur_a), read_cons(sb, cur_b))
                    else {
                        return false;
                    };
                    if sa.ptr_tag(ha).is_none() && sb.ptr_tag(hb).is_none() {
                        if ha.0 != hb.0 {
                            return false;
                        }
                        if sa.ptr_tag(ta) == Some(TAG_CONS) && sb.ptr_tag(tb) == Some(TAG_CONS) {
                            cur_a = ta;
                            cur_b = tb;
                            continue;
                        }
                        cur_a = ta;
                        cur_b = tb;
                        break;
                    }
                    stack.push((ta, tb));
                    cur_a = ha;
                    cur_b = hb;
                    break;
                }
                continue;
            }
            TAG_TUPLE => {
                let (Some(ta), Some(tb)) = (
                    sa.object_tail(cur_a, TAG_TUPLE),
                    sb.object_tail(cur_b, TAG_TUPLE),
                ) else {
                    return false;
                };
                let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
                    return false;
                };
                if (ha.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || ha != hb {
                    return false;
                }
                let arity = RawWord::header_payload(ha.0);
                let (Some(ea), Some(eb)) = (ta.get(1..1 + arity), tb.get(1..1 + arity)) else {
                    return false;
                };
                for (&xa, &xb) in ea.iter().zip(eb.iter()).rev() {
                    stack.push((xa, xb));
                }
            }
            _ => {
                let (Some(ta), Some(tb)) = (
                    sa.object_tail(cur_a, TAG_BOXED),
                    sb.object_tail(cur_b, TAG_BOXED),
                ) else {
                    return false;
                };
                let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
                    return false;
                };
                let sub_a = ha.0 & HDR_SUBTAG_MASK;
                let sub_b = hb.0 & HDR_SUBTAG_MASK;
                match (sub_a, sub_b) {
                    (HDR_FLOAT, HDR_FLOAT) => {
                        if ta.get(1) != tb.get(1) {
                            return false;
                        }
                    }
                    (HDR_BIG_INT, HDR_BIG_INT) => {
                        if ha.0 != hb.0 {
                            return false;
                        }
                        let len = RawWord::header_payload(ha.0);
                        if ta.get(1..1 + len) != tb.get(1..1 + len) {
                            return false;
                        }
                    }
                    (
                        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN,
                        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN,
                    ) => {
                        let (Some(ba), Some(bb)) =
                            (extract_bitstring(sa, cur_a), extract_bitstring(sb, cur_b))
                        else {
                            return false;
                        };
                        if !ba.eq_exact(&bb) {
                            return false;
                        }
                    }
                    (HDR_FLATMAP | HDR_HAMT_NODE, HDR_FLATMAP | HDR_HAMT_NODE) => {
                        let mut pa = collect_map_pairs(sa, cur_a);
                        let mut pb = collect_map_pairs(sb, cur_b);
                        if pa.len() != pb.len() {
                            return false;
                        }
                        if pa.len() > 1 {
                            pa.sort_by(|(ka, _), (kb, _)| {
                                term_cmp_cross(sa, *ka, sa, *kb, true, None)
                            });
                            pb.sort_by(|(ka, _), (kb, _)| {
                                term_cmp_cross(sb, *ka, sb, *kb, true, None)
                            });
                        }
                        for (&(_, va), &(_, vb)) in pa.iter().zip(pb.iter()).rev() {
                            stack.push((va, vb));
                        }
                        for (&(ka, _), &(kb, _)) in pa.iter().zip(pb.iter()).rev() {
                            stack.push((ka, kb));
                        }
                    }
                    (HDR_CLOSURE, HDR_CLOSURE) => {
                        if ha.0 != hb.0 || ta.get(1) != tb.get(1) {
                            return false;
                        }
                        let len = RawWord::header_payload(ha.0);
                        let (Some(ea), Some(eb)) = (ta.get(2..2 + len), tb.get(2..2 + len)) else {
                            return false;
                        };
                        for (&xa, &xb) in ea.iter().zip(eb.iter()).rev() {
                            stack.push((xa, xb));
                        }
                    }
                    (HDR_LOCAL_REF, HDR_LOCAL_REF) => {
                        if ta.get(1) != tb.get(1) {
                            return false;
                        }
                    }
                    (HDR_EXTERNAL_ID, HDR_EXTERNAL_ID) | (HDR_COLD_HANDLE, HDR_COLD_HANDLE) => {
                        if ha.0 != hb.0 || ta.get(1) != tb.get(1) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
        match stack.pop() {
            Some((na, nb)) => {
                cur_a = na;
                cur_b = nb;
            }
            None => return true,
        }
    }
}

/// Cross-source OTP 29 total term comparison (`exact == true` for `=:=`/map-key order;
/// `exact == false` for `==`, `<`, `=<`, `>`, `>=`, and `ordered_set`).
pub fn term_cmp_cross<'a, 'b, 's, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    term_cmp_cross_slow(sa, a, sb, b, exact, resolve_atom)
}

#[cold]
#[inline(never)]
fn term_cmp_cross_slow<'a, 'b, 's, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
) -> Ordering {
    let mut stack: Vec<(RawWord, RawWord, bool)> = Vec::new();
    let mut cur_a = a;
    let mut cur_b = b;
    let mut cur_exact = exact;

    loop {
        if sa.ptr_tag(cur_a).is_none() && sb.ptr_tag(cur_b).is_none() && cur_a.0 == cur_b.0 {
            match stack.pop() {
                Some((na, nb, ex)) => {
                    cur_a = na;
                    cur_b = nb;
                    cur_exact = ex;
                    continue;
                }
                None => return Ordering::Equal,
            }
        }

        let ra = term_order_rank(sa, cur_a);
        let rb = term_order_rank(sb, cur_b);
        if ra != rb {
            return ra.cmp(&rb);
        }

        let step_ord = match ra {
            0 => cmp_numbers_cross(sa, cur_a, sb, cur_b, cur_exact),
            1 => {
                let ia = cur_a.as_atom().unwrap_or(0);
                let ib = cur_b.as_atom().unwrap_or(0);
                cmp_atom_ids(ia, ib, resolve_atom)
            }
            2 => cmp_references_cross(sa, cur_a, sb, cur_b),
            3 => cmp_closures_cross(sa, cur_a, sb, cur_b, resolve_atom, &mut stack, cur_exact),
            4 | 5 => cmp_port_or_pid_cross(sa, cur_a, sb, cur_b),
            6 => {
                if cur_a.0 == EMPTY_TUPLE_RAW && cur_b.0 == EMPTY_TUPLE_RAW {
                    Ordering::Equal
                } else if cur_a.0 == EMPTY_TUPLE_RAW {
                    Ordering::Less
                } else if cur_b.0 == EMPTY_TUPLE_RAW {
                    Ordering::Greater
                } else {
                    let (Some(ta), Some(tb)) = (
                        sa.object_tail(cur_a, TAG_TUPLE),
                        sb.object_tail(cur_b, TAG_TUPLE),
                    ) else {
                        return cur_a.0.cmp(&cur_b.0);
                    };
                    let aa = ta.first().map_or(0, |h| RawWord::header_payload(h.0));
                    let ab = tb.first().map_or(0, |h| RawWord::header_payload(h.0));
                    if aa != ab {
                        aa.cmp(&ab)
                    } else if aa == 0 {
                        Ordering::Equal
                    } else {
                        let (Some(ea), Some(eb)) = (ta.get(1..1 + aa), tb.get(1..1 + ab)) else {
                            return cur_a.0.cmp(&cur_b.0);
                        };
                        for (&xa, &xb) in ea.iter().zip(eb.iter()).rev() {
                            stack.push((xa, xb, cur_exact));
                        }
                        Ordering::Equal
                    }
                }
            }
            7 => {
                let mut pa = collect_map_pairs(sa, cur_a);
                let mut pb = collect_map_pairs(sb, cur_b);
                if pa.len() != pb.len() {
                    pa.len().cmp(&pb.len())
                } else if pa.is_empty() {
                    Ordering::Equal
                } else {
                    if pa.len() > 1 {
                        pa.sort_by(|(ka, _), (kb, _)| {
                            term_cmp_cross(sa, *ka, sa, *kb, true, resolve_atom)
                        });
                        pb.sort_by(|(ka, _), (kb, _)| {
                            term_cmp_cross(sb, *ka, sb, *kb, true, resolve_atom)
                        });
                    }
                    for (&(_, va), &(_, vb)) in pa.iter().zip(pb.iter()).rev() {
                        stack.push((va, vb, cur_exact));
                    }
                    for (&(ka, _), &(kb, _)) in pa.iter().zip(pb.iter()).rev() {
                        stack.push((ka, kb, true));
                    }
                    Ordering::Equal
                }
            }
            8 => Ordering::Equal,
            9 => {
                let mut ca = cur_a;
                let mut cb = cur_b;
                let mut stepped_pair = false;
                while sa.ptr_tag(ca) == Some(TAG_CONS) && sb.ptr_tag(cb) == Some(TAG_CONS) {
                    let (Some((ha, ta)), Some((hb, tb))) = (read_cons(sa, ca), read_cons(sb, cb))
                    else {
                        break;
                    };
                    if sa.ptr_tag(ha).is_none() && sb.ptr_tag(hb).is_none() && ha.0 == hb.0 {
                        ca = ta;
                        cb = tb;
                        continue;
                    }
                    stack.push((ta, tb, cur_exact));
                    cur_a = ha;
                    cur_b = hb;
                    stepped_pair = true;
                    break;
                }
                if stepped_pair {
                    continue;
                }
                cur_a = ca;
                cur_b = cb;
                continue;
            }
            10 => {
                if let (Some(ba), Some(bb)) =
                    (extract_bitstring(sa, cur_a), extract_bitstring(sb, cur_b))
                {
                    ba.cmp(&bb)
                } else {
                    cur_a.0.cmp(&cur_b.0)
                }
            }
            _ => cur_a.0.cmp(&cur_b.0),
        };

        if step_ord != Ordering::Equal {
            return step_ord;
        }
        match stack.pop() {
            Some((na, nb, ex)) => {
                cur_a = na;
                cur_b = nb;
                cur_exact = ex;
            }
            None => return Ordering::Equal,
        }
    }
}

#[inline]
fn cmp_atom_ids<'s>(ia: u32, ib: u32, resolve_atom: Option<&dyn Fn(u32) -> &'s str>) -> Ordering {
    if ia == ib {
        return Ordering::Equal;
    }
    match resolve_atom {
        Some(res) => res(ia).cmp(res(ib)).then_with(|| ia.cmp(&ib)),
        None => ia.cmp(&ib),
    }
}

#[inline]
fn term_order_rank<'a, S: TermSource<'a>>(src: S, w: RawWord) -> u8 {
    if w.as_small().is_some() {
        return 0;
    }
    if w.0 == NIL_RAW {
        return 8;
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return 6;
    }
    match w.0 & IMM_BYTE_MASK {
        IMM_ATOM_TAG => return 1,
        IMM_PORT_TAG => return 4,
        IMM_PID_TAG => return 5,
        _ => {}
    }
    match src.ptr_tag(w) {
        Some(TAG_TUPLE) => 6,
        Some(TAG_CONS) => 9,
        Some(TAG_BOXED) => {
            if let Some(hdr) = src.object_tail(w, TAG_BOXED).and_then(|s| s.first()) {
                match hdr.0 & HDR_SUBTAG_MASK {
                    HDR_BIG_INT | HDR_FLOAT => 0,
                    HDR_LOCAL_REF => 2,
                    HDR_CLOSURE => 3,
                    HDR_FLATMAP | HDR_HAMT_NODE => 7,
                    HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => 10,
                    HDR_EXTERNAL_ID => match (hdr.0 >> 7) & 0b11 {
                        0 => 5,
                        1 => 4,
                        2 => 2,
                        _ => 11,
                    },
                    _ => 11,
                }
            } else {
                11
            }
        }
        _ => 11,
    }
}

#[derive(Clone, Copy)]
enum NumRef<'a> {
    Small(i64),
    Big { neg: bool, limbs: &'a [RawWord] },
    Float(f64),
}

#[inline]
fn as_num<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<NumRef<'a>> {
    if let Some(i) = w.as_small() {
        return Some(NumRef::Small(i));
    }
    let tail = src.object_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLOAT => Some(NumRef::Float(f64::from_bits(tail.get(1)?.0))),
        HDR_BIG_INT => {
            let len = RawWord::header_payload(hdr);
            let limbs = tail.get(1..1 + len)?;
            Some(NumRef::Big {
                neg: RawWord::big_int_is_negative(hdr),
                limbs,
            })
        }
        _ => None,
    }
}

#[inline]
fn cmp_numbers_cross<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
) -> Ordering {
    let (Some(na), Some(nb)) = (as_num(sa, a), as_num(sb, b)) else {
        return a.0.cmp(&b.0);
    };
    match (na, nb) {
        (NumRef::Small(ia), NumRef::Small(ib)) => ia.cmp(&ib),
        (NumRef::Small(_), NumRef::Big { neg, .. }) => {
            if neg {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (NumRef::Big { neg, .. }, NumRef::Small(_)) => {
            if neg {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (NumRef::Big { neg: na, limbs: la }, NumRef::Big { neg: nb, limbs: lb }) => {
            cmp_int_slices(na, la, nb, lb)
        }
        (NumRef::Float(fa), NumRef::Float(fb)) => {
            if exact {
                fa.total_cmp(&fb)
            } else if fa == fb {
                Ordering::Equal
            } else if fa < fb {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (NumRef::Small(_) | NumRef::Big { .. }, NumRef::Float(_)) if exact => Ordering::Less,
        (NumRef::Float(_), NumRef::Small(_) | NumRef::Big { .. }) if exact => Ordering::Greater,
        (NumRef::Small(i), NumRef::Float(f)) => cmp_i64_f64_lossless(i, f),
        (NumRef::Float(f), NumRef::Small(i)) => cmp_i64_f64_lossless(i, f).reverse(),
        (NumRef::Big { neg, limbs }, NumRef::Float(f)) => cmp_bigint_f64(neg, limbs, f),
        (NumRef::Float(f), NumRef::Big { neg, limbs }) => cmp_bigint_f64(neg, limbs, f).reverse(),
    }
}

fn cmp_references_cross<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
) -> Ordering {
    let (Some(ta), Some(tb)) = (sa.object_tail(a, TAG_BOXED), sb.object_tail(b, TAG_BOXED)) else {
        return a.0.cmp(&b.0);
    };
    let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
        return a.0.cmp(&b.0);
    };
    let sub_a = ha.0 & HDR_SUBTAG_MASK;
    let sub_b = hb.0 & HDR_SUBTAG_MASK;
    match (sub_a, sub_b) {
        (HDR_LOCAL_REF, HDR_LOCAL_REF) => ta
            .get(1)
            .map_or(0, |w| w.0)
            .cmp(&tb.get(1).map_or(0, |w| w.0)),
        (HDR_LOCAL_REF, _) => Ordering::Less,
        (_, HDR_LOCAL_REF) => Ordering::Greater,
        _ => ha.0.cmp(&hb.0).then_with(|| {
            ta.get(1)
                .map_or(0, |w| w.0)
                .cmp(&tb.get(1).map_or(0, |w| w.0))
        }),
    }
}

fn cmp_port_or_pid_cross<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
) -> Ordering {
    match (sa.ptr_tag(a), sb.ptr_tag(b)) {
        (None, None) => a.0.cmp(&b.0),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(_), Some(_)) => {
            let (Some(ta), Some(tb)) = (sa.object_tail(a, TAG_BOXED), sb.object_tail(b, TAG_BOXED))
            else {
                return a.0.cmp(&b.0);
            };
            let ha = ta.first().map_or(0, |w| w.0);
            let hb = tb.first().map_or(0, |w| w.0);
            ha.cmp(&hb).then_with(|| {
                ta.get(1)
                    .map_or(0, |w| w.0)
                    .cmp(&tb.get(1).map_or(0, |w| w.0))
            })
        }
    }
}

fn cmp_closures_cross<'a, 'b, 's, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
    stack: &mut Vec<(RawWord, RawWord, bool)>,
    cur_exact: bool,
) -> Ordering {
    let (Some(ta), Some(tb)) = (sa.object_tail(a, TAG_BOXED), sb.object_tail(b, TAG_BOXED)) else {
        return a.0.cmp(&b.0);
    };
    let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
        return a.0.cmp(&b.0);
    };
    let ext_a = (((ha.0 >> 7) as u8) & CLOSURE_FLAG_EXT_FUN) != 0;
    let ext_b = (((hb.0 >> 7) as u8) & CLOSURE_FLAG_EXT_FUN) != 0;
    if ext_a != ext_b {
        return ext_a.cmp(&ext_b);
    }
    let packed_a = ta.get(1).map_or(0, |w| w.0);
    let packed_b = tb.get(1).map_or(0, |w| w.0);
    if ext_a {
        let mod_a = (packed_a >> 32) as u32;
        let fun_a = packed_a as u32;
        let arity_a = ta.get(2).and_then(|w| w.as_small()).unwrap_or(0);
        let mod_b = (packed_b >> 32) as u32;
        let fun_b = packed_b as u32;
        let arity_b = tb.get(2).and_then(|w| w.as_small()).unwrap_or(0);
        return cmp_atom_ids(mod_a, mod_b, resolve_atom)
            .then_with(|| cmp_atom_ids(fun_a, fun_b, resolve_atom))
            .then_with(|| arity_a.cmp(&arity_b));
    }
    let mod_a = packed_a as u32;
    let lam_a = (packed_a >> 32) as u32;
    let len_a = RawWord::header_payload(ha.0);
    let mod_b = packed_b as u32;
    let lam_b = (packed_b >> 32) as u32;
    let len_b = RawWord::header_payload(hb.0);
    let ord = cmp_atom_ids(mod_a, mod_b, resolve_atom)
        .then_with(|| lam_a.cmp(&lam_b))
        .then_with(|| len_a.cmp(&len_b));
    if ord != Ordering::Equal || len_a == 0 {
        return ord;
    }
    let (Some(ea), Some(eb)) = (ta.get(2..2 + len_a), tb.get(2..2 + len_b)) else {
        return a.0.cmp(&b.0);
    };
    for (&xa, &xb) in ea.iter().zip(eb.iter()).rev() {
        stack.push((xa, xb, cur_exact));
    }
    Ordering::Equal
}

#[derive(Clone, Copy)]
enum BitBacking<'a> {
    HeapBin {
        words: &'a [RawWord],
        total_bytes: usize,
    },
    RefcBin(&'a [u8]),
}

struct BitSlice<'a> {
    backing: BitBacking<'a>,
    bit_offset: usize,
    bit_len: usize,
}

impl<'a> BitSlice<'a> {
    #[inline(always)]
    fn byte_at(&self, byte_idx: usize) -> u8 {
        match self.backing {
            BitBacking::HeapBin { words, total_bytes } => {
                if byte_idx >= total_bytes {
                    return 0;
                }
                let w = words.get(byte_idx >> 3).map_or(0, |rw| rw.0);
                ((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8
            }
            BitBacking::RefcBin(slice) => slice.get(byte_idx).copied().unwrap_or(0),
        }
    }

    #[inline(always)]
    fn bit_at(&self, rel_bit: usize) -> u8 {
        let abs = self.bit_offset + rel_bit;
        let byte = self.byte_at(abs >> 3);
        (byte >> (7 - (abs & 7))) & 1
    }

    #[inline]
    fn read_bits_msb(&self, rel_bit: usize, count: usize) -> u64 {
        let mut acc = 0u64;
        for i in 0..count {
            acc = (acc << 1) | (self.bit_at(rel_bit + i) as u64);
        }
        acc << (64 - count)
    }

    fn cmp(&self, other: &Self) -> Ordering {
        let common_bits = self.bit_len.min(other.bit_len);
        if (self.bit_offset & 7) == 0 && (other.bit_offset & 7) == 0 {
            let base_a = self.bit_offset >> 3;
            let base_b = other.bit_offset >> 3;
            let common_bytes = common_bits >> 3;
            match (self.backing, other.backing) {
                (BitBacking::RefcBin(sa), BitBacking::RefcBin(sb)) => {
                    if let (Some(wa), Some(wb)) = (
                        sa.get(base_a..base_a + common_bytes),
                        sb.get(base_b..base_b + common_bytes),
                    ) {
                        let ord = wa.cmp(wb);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                }
                _ => {
                    for i in 0..common_bytes {
                        let ba = self.byte_at(base_a + i);
                        let bb = other.byte_at(base_b + i);
                        if ba != bb {
                            return ba.cmp(&bb);
                        }
                    }
                }
            }
            let tail_start = common_bytes * 8;
            for bit in tail_start..common_bits {
                let ba = self.bit_at(bit);
                let bb = other.bit_at(bit);
                if ba != bb {
                    return ba.cmp(&bb);
                }
            }
            return self.bit_len.cmp(&other.bit_len);
        }

        let mut pos = 0usize;
        while pos < common_bits {
            let chunk = (common_bits - pos).min(64);
            let va = self.read_bits_msb(pos, chunk);
            let vb = other.read_bits_msb(pos, chunk);
            if va != vb {
                return va.cmp(&vb);
            }
            pos += chunk;
        }
        self.bit_len.cmp(&other.bit_len)
    }

    fn eq_exact(&self, other: &Self) -> bool {
        self.bit_len == other.bit_len && self.cmp(other) == Ordering::Equal
    }
}

fn extract_bitstring<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<BitSlice<'a>> {
    let tail = src.object_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let (orig_word, orig_tail, bit_offset, bit_len) = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (
            w,
            tail,
            0usize,
            RawWord::header_payload(hdr).checked_mul(8)?,
        ),
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            let orig_tail = src.object_tail(orig, TAG_BOXED)?;
            let bit_off = (sub[2].0 as usize)
                .checked_mul(8)?
                .checked_add(bit_off_rem as usize)?;
            let bit_len = (sub[3].0 as usize)
                .checked_mul(8)?
                .checked_add(bit_len_rem as usize)?;
            (orig, orig_tail, bit_off, bit_len)
        }
        _ => return None,
    };

    let orig_hdr = orig_tail.first()?.0;
    let total_bytes = RawWord::header_payload(orig_hdr);
    let total_bits = total_bytes.checked_mul(8)?;
    if bit_offset.checked_add(bit_len)? > total_bits {
        return None;
    }

    let backing = match orig_hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let data_words = total_bytes.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            BitBacking::HeapBin { words, total_bytes }
        }
        HDR_REFC_BIN => {
            let bin_id = orig_tail.get(1)?.0 as u32;
            BitBacking::RefcBin(src.refc_slice(orig_word, bin_id, total_bytes)?)
        }
        _ => return None,
    };

    Some(BitSlice {
        backing,
        bit_offset,
        bit_len,
    })
}

fn collect_map_pairs<'a, S: TermSource<'a>>(src: S, map: RawWord) -> Vec<(RawWord, RawWord)> {
    let mut out = Vec::new();
    let Some(s) = src.object_tail(map, TAG_BOXED) else {
        return out;
    };
    let Some(&hdr) = s.first() else {
        return out;
    };
    match hdr.0 & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr.0);
            if arity == 0 {
                return out;
            }
            let Some(&kt_word) = s.get(1) else {
                return out;
            };
            let Some(ks_tail) = src.object_tail(kt_word, TAG_BOXED) else {
                return out;
            };
            let Some(&kt_hdr) = ks_tail.first() else {
                return out;
            };
            if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE {
                return out;
            }
            if let (Some(keys), Some(vals)) = (ks_tail.get(1..1 + arity), s.get(2..2 + arity)) {
                out.reserve(arity);
                for (&k, &v) in keys.iter().zip(vals.iter()) {
                    out.push((k, v));
                }
            }
        }
        HDR_HAMT_NODE => {
            let mut nodes = vec![map];
            while let Some(node) = nodes.pop() {
                let Some(ns) = src.object_tail(node, TAG_BOXED) else {
                    continue;
                };
                let Some(&nhdr) = ns.first() else {
                    continue;
                };
                if (nhdr.0 & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
                    continue;
                }
                let len = RawWord::hamt_child_len(nhdr.0);
                let Some(children) = ns.get(1..1 + len) else {
                    continue;
                };
                for &c in children {
                    if src.ptr_tag(c) == Some(TAG_CONS) {
                        if let Some((k, v)) = read_cons(src, c) {
                            out.push((k, v));
                        }
                    } else {
                        nodes.push(c);
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn map_lookup_exact<'a, 'b, SM: TermSource<'a>, SK: TermSource<'b>>(
    sm: SM,
    map: RawWord,
    sk: SK,
    key: RawWord,
) -> Option<RawWord> {
    let tail = sm.object_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP | HDR_HAMT_NODE => {
            for (k, v) in collect_map_pairs(sm, map) {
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

struct OrderedSetStore {
    entries: Vec<OrderedEntry, OriginAlloc<Ets>>,
}

impl OrderedSetStore {
    fn new() -> Self {
        Self {
            entries: Vec::new_in(OriginAlloc::new()),
        }
    }

    fn binary_search_key<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Result<usize, usize> {
        match atoms {
            Some(tbl) => tbl.with_read_slice(|slice| {
                let resolver = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
                self.entries.binary_search_by(|entry| {
                    term_cmp_cross(&entry.row, entry.key_word, src, key, false, Some(&resolver))
                })
            }),
            None => self.entries.binary_search_by(|entry| {
                term_cmp_cross(&entry.row, entry.key_word, src, key, false, None)
            }),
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
            storage,
        })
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
            EtsStorage::OrderedSet(store) => store.read().unwrap().entries.len(),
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
                guard.insert_row(hash, key_word, row);
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                match guard.binary_search_key(&row, key_word, self.atoms.as_deref()) {
                    Ok(idx) => {
                        guard.entries[idx] = OrderedEntry { key_word, row };
                    }
                    Err(ins_idx) => {
                        guard
                            .entries
                            .insert(ins_idx, OrderedEntry { key_word, row });
                    }
                }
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
                match guard.binary_search_key(&row, key_word, self.atoms.as_deref()) {
                    Ok(_) => Ok(false),
                    Err(ins_idx) => {
                        guard
                            .entries
                            .insert(ins_idx, OrderedEntry { key_word, row });
                        Ok(true)
                    }
                }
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
                guard
                    .binary_search_key(heap, key, self.atoms.as_deref())
                    .is_ok()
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
                let Ok(idx) = guard.binary_search_key(&*heap, key, self.atoms.as_deref()) else {
                    return RawWord::nil();
                };
                let row = &guard.entries[idx].row;
                let copied = row.copy_to_heap(heap, row.root);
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
                let idx = guard
                    .binary_search_key(&*heap, key, self.atoms.as_deref())
                    .map_err(|_| HeapErr::BadArg)?;
                let row = &guard.entries[idx].row;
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
                let Ok(idx) = guard.binary_search_key(&*heap, key, self.atoms.as_deref()) else {
                    return RawWord::nil();
                };
                let entry = guard.entries.remove(idx);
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
                if let Ok(idx) = guard.binary_search_key(heap, key, self.atoms.as_deref()) {
                    guard.entries.remove(idx);
                    true
                } else {
                    false
                }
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
                if let Ok(idx) = guard.binary_search_key(heap, key, self.atoms.as_deref())
                    && term_eq_exact_cross(
                        &guard.entries[idx].row,
                        guard.entries[idx].row.root,
                        heap,
                        tuple_root,
                    )
                {
                    guard.entries.remove(idx);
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
                store.write().unwrap().entries.clear();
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
                let Ok(idx) = guard.binary_search_key(&*heap, key, self.atoms.as_deref()) else {
                    return Ok(false);
                };
                let arity = guard.entries[idx]
                    .row
                    .root_tuple_arity()
                    .ok_or(HeapErr::BadArg)?;
                for &(pos, _) in updates {
                    if pos > arity {
                        return Err(HeapErr::BadArg);
                    }
                }
                if updates.is_empty() {
                    return Ok(true);
                }
                let updated = rebuild_row_with_updates(&guard.entries[idx].row, heap, updates)?;
                let new_key = updated
                    .root_tuple_element_1based(self.keypos_1based)
                    .ok_or(HeapErr::BadArg)?;
                guard.entries[idx] = OrderedEntry {
                    key_word: new_key,
                    row: updated,
                };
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
                let idx = guard
                    .binary_search_key(&*heap, key, self.atoms.as_deref())
                    .map_err(|_| HeapErr::BadArg)?;
                let entry = &mut guard.entries[idx];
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
                let first = guard.entries.first()?;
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

    pub fn last_in_heap(&self, heap: &mut HeapMut<'_>) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let last = guard.entries.last()?;
                Some(last.row.copy_to_heap(heap, last.key_word))
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter().rev() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter().rev() {
                        if let SetSlot::Occupied(e) = slot {
                            return Some(e.row.copy_to_heap(heap, e.key_word));
                        }
                    }
                }
                None
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter().rev() {
                    let guard = s.read().unwrap();
                    for slot in guard.slots.iter().rev() {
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

    pub fn next_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
    ) -> Result<Option<RawWord>, HeapErr> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let next_idx = match guard.binary_search_key(&*heap, key, self.atoms.as_deref()) {
                    Ok(i) => i + 1,
                    Err(ins) => ins,
                };
                Ok(guard
                    .entries
                    .get(next_idx)
                    .map(|e| e.row.copy_to_heap(heap, e.key_word)))
            }
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let start_shard = (hash as usize) & ETS_SHARD_MASK;
                let mut after_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    let slot_idx = guard
                        .find_slot_index(&*heap, key, hash)
                        .ok_or(HeapErr::BadArg)?;
                    slot_idx + 1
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
                    let slot_idx = guard
                        .find_slot_index(&*heap, key, hash)
                        .ok_or(HeapErr::BadArg)?;
                    slot_idx + 1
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

    pub fn prev_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
    ) -> Result<Option<RawWord>, HeapErr> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let pos = match guard.binary_search_key(&*heap, key, self.atoms.as_deref()) {
                    Ok(i) => i,
                    Err(ins) => ins,
                };
                if pos == 0 {
                    return Ok(None);
                }
                let e = &guard.entries[pos - 1];
                Ok(Some(e.row.copy_to_heap(heap, e.key_word)))
            }
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key);
                let start_shard = (hash as usize) & ETS_SHARD_MASK;
                let mut before_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    guard
                        .find_slot_index(&*heap, key, hash)
                        .ok_or(HeapErr::BadArg)?
                };
                for s_idx in (0..=start_shard).rev() {
                    let guard = shards[s_idx].read().unwrap();
                    let slice = if s_idx == start_shard {
                        guard.slots.get(..before_slot).unwrap_or(&[])
                    } else {
                        &guard.slots
                    };
                    for slot in slice.iter().rev() {
                        if let SetSlot::Occupied(e) = slot {
                            return Ok(Some(e.row.copy_to_heap(heap, e.key_word)));
                        }
                    }
                    before_slot = 0;
                }
                Ok(None)
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key);
                let start_shard = (hash as usize) & ETS_SHARD_MASK;
                let before_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    guard
                        .find_slot_index(&*heap, key, hash)
                        .ok_or(HeapErr::BadArg)?
                };
                for s_idx in (0..=start_shard).rev() {
                    let guard = shards[s_idx].read().unwrap();
                    let slice = if s_idx == start_shard {
                        guard.slots.get(..before_slot).unwrap_or(&[])
                    } else {
                        &guard.slots
                    };
                    for slot in slice.iter().rev() {
                        if let BagSlot::Occupied(e) = slot
                            && let Some(r) = e.rows.first()
                        {
                            return Ok(Some(r.copy_to_heap(heap, e.key_word)));
                        }
                    }
                }
                Ok(None)
            }
        }
    }

    pub fn slot_in_heap(&self, heap: &mut HeapMut<'_>, pos_0based: usize) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let e = guard.entries.get(pos_0based)?;
                let copied = e.row.copy_to_heap(heap, e.row.root);
                Some(heap.alloc_cons(copied, RawWord::nil()))
            }
            EtsStorage::Set(shards) => {
                let mut rem = pos_0based;
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    if rem < guard.len {
                        for slot in guard.slots.iter() {
                            if let SetSlot::Occupied(e) = slot {
                                if rem == 0 {
                                    let copied = e.row.copy_to_heap(heap, e.row.root);
                                    return Some(heap.alloc_cons(copied, RawWord::nil()));
                                }
                                rem -= 1;
                            }
                        }
                    } else {
                        rem -= guard.len;
                    }
                }
                None
            }
            EtsStorage::Bag { shards, .. } => {
                let mut rem = pos_0based;
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    if rem < guard.key_count {
                        for slot in guard.slots.iter() {
                            if let BagSlot::Occupied(e) = slot {
                                if rem == 0 {
                                    let mut acc = RawWord::nil();
                                    for r in e.rows.iter().rev() {
                                        let copied = r.copy_to_heap(heap, r.root);
                                        acc = heap.alloc_cons(copied, acc);
                                    }
                                    return Some(acc);
                                }
                                rem -= 1;
                            }
                        }
                    } else {
                        rem -= guard.key_count;
                    }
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
                rows.reserve(guard.entries.len());
                for e in &guard.entries {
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

    // --- DirectMatchSpec Select / Count / Delete / MatchObject ---

    pub fn select_in_heap(&self, heap: &mut HeapMut<'_>, ms: &CompiledMatchSpec) -> RawWord {
        let mut scratch = EvalScratch::default();
        let mut out_words: Vec<RawWord> = Vec::new();

        self.for_each_row_with_key_hint(ms, |row| {
            scratch.clear();
            if let Some((clause_idx, bindings)) =
                ms.match_row(row, &mut scratch, self.atoms.as_deref())
            {
                let val = ms.eval_body_to_heap(
                    clause_idx,
                    row,
                    &bindings,
                    &mut scratch,
                    heap,
                    self.atoms.as_deref(),
                );
                out_words.push(val);
            }
        });

        let mut acc = RawWord::nil();
        for w in out_words.into_iter().rev() {
            acc = heap.alloc_cons(w, acc);
        }
        acc
    }

    pub fn select_count(&self, ms: &CompiledMatchSpec) -> usize {
        let mut scratch = EvalScratch::default();
        let mut count = 0usize;
        self.for_each_row_with_key_hint(ms, |row| {
            scratch.clear();
            if let Some((clause_idx, bindings)) =
                ms.match_row(row, &mut scratch, self.atoms.as_deref())
                && ms.eval_body_is_true(
                    clause_idx,
                    row,
                    &bindings,
                    &mut scratch,
                    self.atoms.as_deref(),
                )
            {
                count += 1;
            }
        });
        count
    }

    pub fn select_delete(&self, ms: &CompiledMatchSpec) -> usize {
        let mut scratch = EvalScratch::default();
        let mut deleted = 0usize;
        let atoms = self.atoms.as_deref();

        match &self.storage {
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let mut guard = s.write().unwrap();
                    for idx in 0..guard.slots.len() {
                        let should_del = match &guard.slots[idx] {
                            SetSlot::Occupied(e) => {
                                scratch.clear();
                                matches!(
                                    ms.match_row(&e.row, &mut scratch, atoms),
                                    Some((ci, b)) if ms.eval_body_is_true(ci, &e.row, &b, &mut scratch, atoms)
                                )
                            }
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
                let before = guard.entries.len();
                guard.entries.retain(|e| {
                    scratch.clear();
                    !matches!(
                        ms.match_row(&e.row, &mut scratch, atoms),
                        Some((ci, b)) if ms.eval_body_is_true(ci, &e.row, &b, &mut scratch, atoms)
                    )
                });
                deleted = before - guard.entries.len();
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let mut guard = s.write().unwrap();
                    for idx in 0..guard.slots.len() {
                        let (d, empty_now) = if let BagSlot::Occupied(entry) = &mut guard.slots[idx]
                        {
                            let before = entry.rows.len();
                            entry.rows.retain(|r| {
                                scratch.clear();
                                !matches!(
                                    ms.match_row(r, &mut scratch, atoms),
                                    Some((ci, b)) if ms.eval_body_is_true(ci, r, &b, &mut scratch, atoms)
                                )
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
        Ok(self.select_in_heap(heap, &ms))
    }

    /// Bounded `ets:select(Tab, MS, Limit)` returning `SelectStep::Batch(list, Continuation)`
    /// or `SelectStep::EndOfTable`.
    pub fn select_limit_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        ms: Arc<CompiledMatchSpec>,
        limit: usize,
    ) -> Result<SelectStep, HeapErr> {
        if limit == 0 {
            return Err(HeapErr::BadArg);
        }
        let mut cont = SelectContinuation {
            ms,
            limit,
            cursor: match self.table_type {
                EtsTableType::OrderedSet => CursorPos::Ordered { next_idx: 0 },
                EtsTableType::Set => CursorPos::Set { shard: 0, slot: 0 },
                EtsTableType::Bag | EtsTableType::DuplicateBag => CursorPos::Bag {
                    shard: 0,
                    slot: 0,
                    row: 0,
                },
            },
            exhausted: false,
        };
        self.select_continue_in_heap(heap, &mut cont)
    }

    pub fn select_continue_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        cont: &mut SelectContinuation,
    ) -> Result<SelectStep, HeapErr> {
        if cont.exhausted {
            return Ok(SelectStep::EndOfTable);
        }
        let mut scratch = EvalScratch::default();
        let mut collected: Vec<RawWord> = Vec::new();
        let atoms = self.atoms.as_deref();
        let limit = cont.limit;

        match (&self.storage, &mut cont.cursor) {
            (EtsStorage::OrderedSet(store), CursorPos::Ordered { next_idx }) => {
                let guard = store.read().unwrap();
                while *next_idx < guard.entries.len() && collected.len() < limit {
                    let row = &guard.entries[*next_idx].row;
                    *next_idx += 1;
                    scratch.clear();
                    if let Some((ci, bindings)) = cont.ms.match_row(row, &mut scratch, atoms) {
                        let val = cont.ms.eval_body_to_heap(
                            ci,
                            row,
                            &bindings,
                            &mut scratch,
                            heap,
                            atoms,
                        );
                        collected.push(val);
                    }
                }
                if *next_idx >= guard.entries.len() {
                    cont.exhausted = true;
                }
            }
            (EtsStorage::Set(shards), CursorPos::Set { shard, slot }) => {
                while *shard < ETS_SHARDS && collected.len() < limit {
                    let guard = shards[*shard].read().unwrap();
                    while *slot < guard.slots.len() && collected.len() < limit {
                        let idx = *slot;
                        *slot += 1;
                        if let SetSlot::Occupied(e) = &guard.slots[idx] {
                            scratch.clear();
                            if let Some((ci, bindings)) =
                                cont.ms.match_row(&e.row, &mut scratch, atoms)
                            {
                                let val = cont.ms.eval_body_to_heap(
                                    ci,
                                    &e.row,
                                    &bindings,
                                    &mut scratch,
                                    heap,
                                    atoms,
                                );
                                collected.push(val);
                            }
                        }
                    }
                    if *slot >= guard.slots.len() {
                        *shard += 1;
                        *slot = 0;
                    }
                }
                if *shard >= ETS_SHARDS {
                    cont.exhausted = true;
                }
            }
            (EtsStorage::Bag { shards, .. }, CursorPos::Bag { shard, slot, row }) => {
                while *shard < ETS_SHARDS && collected.len() < limit {
                    let guard = shards[*shard].read().unwrap();
                    while *slot < guard.slots.len() && collected.len() < limit {
                        if let BagSlot::Occupied(e) = &guard.slots[*slot] {
                            while *row < e.rows.len() && collected.len() < limit {
                                let r = &e.rows[*row];
                                *row += 1;
                                scratch.clear();
                                if let Some((ci, bindings)) =
                                    cont.ms.match_row(r, &mut scratch, atoms)
                                {
                                    let val = cont.ms.eval_body_to_heap(
                                        ci,
                                        r,
                                        &bindings,
                                        &mut scratch,
                                        heap,
                                        atoms,
                                    );
                                    collected.push(val);
                                }
                            }
                            if *row >= e.rows.len() {
                                *slot += 1;
                                *row = 0;
                            }
                        } else {
                            *slot += 1;
                            *row = 0;
                        }
                    }
                    if *slot >= guard.slots.len() {
                        *shard += 1;
                        *slot = 0;
                        *row = 0;
                    }
                }
                if *shard >= ETS_SHARDS {
                    cont.exhausted = true;
                }
            }
            _ => return Err(HeapErr::BadArg),
        }

        if collected.is_empty() {
            cont.exhausted = true;
            return Ok(SelectStep::EndOfTable);
        }
        let mut acc = RawWord::nil();
        for w in collected.into_iter().rev() {
            acc = heap.alloc_cons(w, acc);
        }
        Ok(SelectStep::Batch(acc, cont.clone()))
    }

    fn for_each_row_with_key_hint(&self, ms: &CompiledMatchSpec, mut f: impl FnMut(&DetachedRow)) {
        // Fast single-key probe when a single-clause MatchSpec pins `keypos_1based` to a literal.
        if let Some(key_word) = ms.single_literal_key_at(self.keypos_1based) {
            let consts = &ms.consts;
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
                    if let Ok(idx) =
                        guard.binary_search_key(consts, key_word, self.atoms.as_deref())
                    {
                        f(&guard.entries[idx].row);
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
                for e in &guard.entries {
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

#[derive(Clone)]
enum CursorPos {
    Ordered {
        next_idx: usize,
    },
    Set {
        shard: usize,
        slot: usize,
    },
    Bag {
        shard: usize,
        slot: usize,
        row: usize,
    },
}

/// Cursor returned by `EtsTable::select_limit_in_heap` for incremental `select/1` continuation.
#[derive(Clone)]
pub struct SelectContinuation {
    ms: Arc<CompiledMatchSpec>,
    limit: usize,
    cursor: CursorPos,
    exhausted: bool,
}

impl SelectContinuation {
    #[inline(always)]
    pub fn is_exhausted(&self) -> bool {
        self.exhausted
    }
}

pub enum SelectStep {
    EndOfTable,
    Batch(RawWord, SelectContinuation),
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
    let mut row_memo: HashMap<u64, RawWord> = HashMap::new();
    let mut heap_memo: HashMap<u64, RawWord> = HashMap::new();

    for &(pos, new_val) in updates {
        let copied = copy_heap_to_slab_iter(
            heap,
            new_val,
            SPACE_DETACHED,
            &mut words,
            &mut shared_bins,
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
            *slot = copy_detached_subdag(row, *slot, &mut words, &mut shared_bins, &mut row_memo);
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
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, tuple_idx),
    })
}

fn copy_detached_subdag(
    src: &DetachedRow,
    root: RawWord,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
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
                    let dst_idx = words.len();
                    let obj = &src.words[s_idx..s_idx + layout.total_words];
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

#[derive(Clone, Debug)]
struct BigVal {
    neg: bool,
    limbs: Vec<u64>,
}

impl BigVal {
    fn zero() -> Self {
        Self {
            neg: false,
            limbs: Vec::new(),
        }
    }

    fn from_source<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<Self> {
        if let Some(v) = w.as_small() {
            return Some(if v == 0 {
                Self::zero()
            } else {
                Self {
                    neg: v < 0,
                    limbs: vec![v.unsigned_abs()],
                }
            });
        }
        let tail = src.object_tail(w, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return None;
        }
        let len = RawWord::header_payload(hdr);
        let limbs: Vec<u64> = tail.get(1..1 + len)?.iter().map(|rw| rw.0).collect();
        if limbs.is_empty() {
            return None;
        }
        Some(Self {
            neg: RawWord::big_int_is_negative(hdr),
            limbs,
        })
    }

    fn normalize(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            self.neg = false;
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn cmp_mag(&self, other: &Self) -> Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for i in (0..self.limbs.len()).rev() {
            if self.limbs[i] != other.limbs[i] {
                return self.limbs[i].cmp(&other.limbs[i]);
            }
        }
        Ordering::Equal
    }

    fn cmp_val(&self, other: &Self) -> Ordering {
        if self.neg != other.neg {
            return if self.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let mag = self.cmp_mag(other);
        if self.neg { mag.reverse() } else { mag }
    }

    fn add_signed(&self, other: &Self) -> Self {
        if self.neg == other.neg {
            let len = self.limbs.len().max(other.limbs.len());
            let mut out = Vec::with_capacity(len + 1);
            let mut carry = 0u64;
            for i in 0..len {
                let a = self.limbs.get(i).copied().unwrap_or(0);
                let b = other.limbs.get(i).copied().unwrap_or(0);
                let (s1, c1) = a.overflowing_add(b);
                let (s2, c2) = s1.overflowing_add(carry);
                out.push(s2);
                carry = u64::from(c1) + u64::from(c2);
            }
            if carry != 0 {
                out.push(carry);
            }
            let mut r = Self {
                neg: self.neg,
                limbs: out,
            };
            r.normalize();
            return r;
        }
        match self.cmp_mag(other) {
            Ordering::Equal => Self::zero(),
            Ordering::Greater => Self::sub_mag(self.neg, &self.limbs, &other.limbs),
            Ordering::Less => Self::sub_mag(other.neg, &other.limbs, &self.limbs),
        }
    }

    fn sub_mag(neg: bool, big: &[u64], small: &[u64]) -> Self {
        let mut out = Vec::with_capacity(big.len());
        let mut borrow = 0u64;
        for (i, &a) in big.iter().enumerate() {
            let b = small.get(i).copied().unwrap_or(0);
            let (d1, b1) = a.overflowing_sub(b);
            let (d2, b2) = d1.overflowing_sub(borrow);
            out.push(d2);
            borrow = u64::from(b1) + u64::from(b2);
        }
        let mut r = Self { neg, limbs: out };
        r.normalize();
        r
    }

    fn try_as_small(&self) -> Option<RawWord> {
        if self.limbs.is_empty() {
            return Some(RawWord::small(0));
        }
        if self.limbs.len() == 1 {
            let mag = self.limbs[0];
            if !self.neg && mag <= SMALL_MAX as u64 {
                return Some(RawWord::small(mag as i64));
            }
            if self.neg && mag <= (1u64 << 60) {
                return Some(RawWord::small((mag as i64).wrapping_neg()));
            }
        }
        None
    }

    fn alloc_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        if let Some(s) = self.try_as_small() {
            return s;
        }
        crate::bigint::from_sign_and_limbs(heap, self.neg, &self.limbs)
    }

    fn alloc_in_words(&self, words: &mut impl WordSink, space: usize) -> RawWord {
        if let Some(s) = self.try_as_small() {
            return s;
        }
        let idx = words.len();
        words.push_word(RawWord::big_int_header(self.neg, self.limbs.len()));
        for &l in &self.limbs {
            words.push_word(RawWord(l));
        }
        RawWord::direct(TAG_BOXED, space, idx)
    }
}

trait WordSink {
    fn len(&self) -> usize;
    fn push_word(&mut self, w: RawWord);
}

impl WordSink for EtsWordVec {
    fn len(&self) -> usize {
        self.len()
    }
    fn push_word(&mut self, w: RawWord) {
        self.push(w);
    }
}

impl WordSink for Vec<RawWord> {
    fn len(&self) -> usize {
        self.len()
    }
    fn push_word(&mut self, w: RawWord) {
        self.push(w);
    }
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
    let mut staged_vals: Vec<BigVal> = Vec::with_capacity(arity);
    for i in 1..=arity {
        let w = row.words[root_idx + i];
        staged_vals.push(BigVal::from_source(&*row, w).unwrap_or_else(BigVal::zero));
    }
    let mut is_int_slot = vec![false; arity];
    for (i, flag) in is_int_slot.iter_mut().enumerate() {
        let w = row.words[root_idx + 1 + i];
        *flag = BigVal::from_source(&*row, w).is_some();
    }

    let mut out_vals: Vec<BigVal> = Vec::with_capacity(ops.len());
    let mut touched = vec![false; arity];

    for op in ops {
        if op.pos_1based == 0 || op.pos_1based == keypos_1based || op.pos_1based > arity {
            return Err(HeapErr::BadArg);
        }
        let slot_idx = op.pos_1based - 1;
        if !is_int_slot[slot_idx] {
            return Err(HeapErr::BadArg);
        }
        let incr = BigVal::from_source(&*heap, op.incr).ok_or(HeapErr::BadArg)?;
        let mut next = staged_vals[slot_idx].add_signed(&incr);
        if let Some((thr_raw, set_raw)) = op.threshold {
            let thr = BigVal::from_source(&*heap, thr_raw).ok_or(HeapErr::BadArg)?;
            let set_val = BigVal::from_source(&*heap, set_raw).ok_or(HeapErr::BadArg)?;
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

// ============================================================================
// `DirectMatchSpec` AST, Compiler, & Zero-Copy-Nonmatch Bytecode Evaluator
// ============================================================================

pub const MAX_MATCH_VAR: usize = 99;

/// Constant value embedded inside a `CompiledMatchSpec` (stored in `SPACE_LITERAL`).
#[derive(Clone, Debug)]
pub enum ConstSpec {
    Raw(RawWord),
    HeapCopied(usize),
}

#[derive(Clone, Debug)]
pub enum MatchPattern {
    Wildcard,
    Var(u8),
    Nil,
    Tuple(Vec<MatchPattern>),
    Cons(Box<MatchPattern>, Box<MatchPattern>),
    Literal(ConstSpec),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    IsInteger,
    IsAtom,
    IsBinary,
    IsBitstring,
    IsTuple,
    IsList,
    IsMap,
    IsFloat,
    IsNumber,
    IsBoolean,
    Not,
    Neg,
    Plus,
    Size,
    TupleSize,
    ByteSize,
    Bnot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    EqArith,
    EqExact,
    NeqExact,
    NeqArith,
    Lt,
    Le,
    Gt,
    Ge,
    AndAlso,
    OrElse,
    And,
    Or,
    Xor,
    Add,
    Sub,
    Mul,
    IntDiv,
    Rem,
    Band,
    Bor,
    Bxor,
    Bsl,
    Bsr,
    Element,
    MapGet,
}

#[derive(Clone, Debug)]
pub enum MatchExpr {
    Var(u8),
    WholeRow,
    AllBindings,
    Const(ConstSpec),
    Nil,
    MakeTuple(Vec<MatchExpr>),
    MakeCons(Box<MatchExpr>, Box<MatchExpr>),
    Unary(UnaryOp, Box<MatchExpr>),
    Binary(BinaryOp, Box<MatchExpr>, Box<MatchExpr>),
}

#[derive(Clone, Debug)]
pub struct MatchClause {
    pub head: MatchPattern,
    pub guards: Vec<MatchExpr>,
    pub body: Vec<MatchExpr>,
}

#[derive(Clone)]
enum CompiledPat {
    Wildcard,
    Var(u8),
    Nil,
    Literal(RawWord),
    Tuple(Vec<CompiledPat>),
    Cons(Box<CompiledPat>, Box<CompiledPat>),
}

#[derive(Clone)]
enum CompiledExpr {
    Var(u8),
    WholeRow,
    AllBindings,
    Const(RawWord),
    Nil,
    MakeTuple(Vec<CompiledExpr>),
    MakeCons(Box<CompiledExpr>, Box<CompiledExpr>),
    Unary(UnaryOp, Box<CompiledExpr>),
    Binary(BinaryOp, Box<CompiledExpr>, Box<CompiledExpr>),
}

#[derive(Clone)]
struct CompiledClause {
    head: CompiledPat,
    guards: Vec<CompiledExpr>,
    body: Vec<CompiledExpr>,
}

/// Compiled ETS MatchSpec ready to evaluate directly against `SPACE_DETACHED` `DetachedRow`s.
pub struct CompiledMatchSpec {
    clauses: Vec<CompiledClause>,
    consts: DetachedRow,
}

impl CompiledMatchSpec {
    /// Compiles a Rust-constructed slice of `MatchClause`s using immediate `ConstSpec::Raw` literals.
    pub fn compile(clauses: &[MatchClause]) -> Result<Self, HeapErr> {
        if clauses.is_empty() {
            return Err(HeapErr::BadArg);
        }
        let consts = DetachedRow {
            words: {
                let mut v = Vec::with_capacity_in(1, OriginAlloc::new());
                v.push(RawWord::nil());
                v
            },
            shared_bins: Vec::new_in(OriginAlloc::new()),
            root: RawWord::nil(),
        };
        let mut compiled = Vec::with_capacity(clauses.len());
        for c in clauses {
            compiled.push(compile_clause_ast(c)?);
        }
        Ok(Self {
            clauses: compiled,
            consts,
        })
    }

    /// Compiles an OTP BEAM MatchSpec term `[ {HeadPattern, [Guard...], [Body...]} ]`
    /// directly from `HeapMut` (supporting `TAG_OVERFLOW`).
    pub fn compile_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        ms_word: RawWord,
    ) -> Result<Self, HeapErr> {
        let mut const_words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
        const_words.push(RawWord::nil());
        let mut const_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
        let mut const_memo: HashMap<u64, RawWord> = HashMap::new();

        let mut raw_clauses = Vec::new();
        let mut cur = ms_word;
        while cur.0 != NIL_RAW {
            let Some(pair) = heap.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
                return Err(HeapErr::BadArg);
            };
            let (head_w, tail_w) = (pair[0], pair[1]);
            raw_clauses.push(head_w);
            cur = tail_w;
        }
        if raw_clauses.is_empty() {
            return Err(HeapErr::BadArg);
        }

        let mut compiled = Vec::with_capacity(raw_clauses.len());
        for clause_w in raw_clauses {
            let (h_w, g_w, b_w) = {
                let tail = heap
                    .object_tail(clause_w, TAG_TUPLE)
                    .ok_or(HeapErr::BadArg)?;
                let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
                if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 3 {
                    return Err(HeapErr::BadArg);
                }
                (tail[1], tail[2], tail[3])
            };
            let mut bound_mask = [false; MAX_MATCH_VAR + 1];
            let head = compile_pat_from_heap(
                heap,
                atoms,
                h_w,
                &mut bound_mask,
                &mut const_words,
                &mut const_bins,
                &mut const_memo,
            )?;
            let bound_vars_sorted = bound_mask
                .iter()
                .enumerate()
                .filter_map(|(i, &b)| b.then_some(i as u8))
                .collect::<Vec<u8>>();
            let _ = bound_vars_sorted;

            let mut guards = Vec::new();
            let mut g_cur = g_w;
            while g_cur.0 != NIL_RAW {
                let pair = heap
                    .object_tail(g_cur, TAG_CONS)
                    .and_then(|s| s.get(..2))
                    .ok_or(HeapErr::BadArg)?;
                let (gw, gt) = (pair[0], pair[1]);
                guards.push(compile_expr_from_heap(
                    heap,
                    atoms,
                    gw,
                    &bound_mask,
                    false,
                    &mut const_words,
                    &mut const_bins,
                    &mut const_memo,
                )?);
                g_cur = gt;
            }

            let mut body = Vec::new();
            let mut b_cur = b_w;
            while b_cur.0 != NIL_RAW {
                let pair = heap
                    .object_tail(b_cur, TAG_CONS)
                    .and_then(|s| s.get(..2))
                    .ok_or(HeapErr::BadArg)?;
                let (bw, bt) = (pair[0], pair[1]);
                body.push(compile_expr_from_heap(
                    heap,
                    atoms,
                    bw,
                    &bound_mask,
                    true,
                    &mut const_words,
                    &mut const_bins,
                    &mut const_memo,
                )?);
                b_cur = bt;
            }
            if body.is_empty() {
                return Err(HeapErr::BadArg);
            }
            compiled.push(CompiledClause { head, guards, body });
        }

        const_words.shrink_to_fit();
        const_bins.shrink_to_fit();
        Ok(Self {
            clauses: compiled,
            consts: DetachedRow {
                words: const_words,
                shared_bins: const_bins,
                root: RawWord::nil(),
            },
        })
    }

    /// Compiles `ets:match_object(Tab, Pattern)` directly as `[{Pattern, [], ['$_']}]`.
    pub fn compile_match_object_from_heap(
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        pat_word: RawWord,
    ) -> Result<Self, HeapErr> {
        let mut const_words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
        const_words.push(RawWord::nil());
        let mut const_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
        let mut const_memo: HashMap<u64, RawWord> = HashMap::new();
        let mut bound_mask = [false; MAX_MATCH_VAR + 1];
        let head = compile_pat_from_heap(
            heap,
            atoms,
            pat_word,
            &mut bound_mask,
            &mut const_words,
            &mut const_bins,
            &mut const_memo,
        )?;
        Ok(Self {
            clauses: vec![CompiledClause {
                head,
                guards: Vec::new(),
                body: vec![CompiledExpr::WholeRow],
            }],
            consts: DetachedRow {
                words: const_words,
                shared_bins: const_bins,
                root: RawWord::nil(),
            },
        })
    }

    fn single_literal_key_at(&self, keypos_1based: usize) -> Option<RawWord> {
        if self.clauses.len() != 1 {
            return None;
        }
        match &self.clauses[0].head {
            CompiledPat::Tuple(elems) => match elems.get(keypos_1based - 1)? {
                CompiledPat::Literal(w) => Some(*w),
                CompiledPat::Nil => Some(RawWord::nil()),
                _ => None,
            },
            _ => None,
        }
    }

    fn match_row(
        &self,
        row: &DetachedRow,
        scratch: &mut EvalScratch,
        atoms: Option<&AtomTable>,
    ) -> Option<(usize, [RawWord; MAX_MATCH_VAR + 1])> {
        for (ci, clause) in self.clauses.iter().enumerate() {
            let mut bindings = [RawWord::NON_VALUE; MAX_MATCH_VAR + 1];
            if !match_pattern(&clause.head, row.root, row, &self.consts, &mut bindings) {
                continue;
            }
            let mut guards_ok = true;
            for g in &clause.guards {
                match eval_expr_to_eval_word(g, row, &self.consts, &bindings, scratch, atoms) {
                    Some(w) if !w.is_direct_ptr() && w == RawWord::atom(ATOM_TRUE) => {}
                    _ => {
                        guards_ok = false;
                        break;
                    }
                }
            }
            if guards_ok {
                return Some((ci, bindings));
            }
        }
        None
    }

    fn eval_body_is_true(
        &self,
        clause_idx: usize,
        row: &DetachedRow,
        bindings: &[RawWord; MAX_MATCH_VAR + 1],
        scratch: &mut EvalScratch,
        atoms: Option<&AtomTable>,
    ) -> bool {
        let clause = &self.clauses[clause_idx];
        let mut last = None;
        for expr in &clause.body {
            last = eval_expr_to_eval_word(expr, row, &self.consts, bindings, scratch, atoms);
            if last.is_none() {
                return false;
            }
        }
        last == Some(RawWord::atom(ATOM_TRUE))
    }

    fn eval_body_to_heap(
        &self,
        clause_idx: usize,
        row: &DetachedRow,
        bindings: &[RawWord; MAX_MATCH_VAR + 1],
        scratch: &mut EvalScratch,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
    ) -> RawWord {
        let clause = &self.clauses[clause_idx];
        let mut last = RawWord::NON_VALUE;
        for expr in &clause.body {
            last = eval_expr_to_eval_word(expr, row, &self.consts, bindings, scratch, atoms)
                .unwrap_or(RawWord::atom(ATOM_FALSE));
        }
        let esrc = EvalSource {
            row,
            consts: &self.consts,
            scratch_words: &scratch.words,
        };
        copy_term_source_to_heap(esrc, last, heap)
    }
}

fn compile_clause_ast(c: &MatchClause) -> Result<CompiledClause, HeapErr> {
    if c.body.is_empty() {
        return Err(HeapErr::BadArg);
    }
    let mut bound_mask = [false; MAX_MATCH_VAR + 1];
    let head = compile_pat_ast(&c.head, &mut bound_mask)?;
    let mut guards = Vec::with_capacity(c.guards.len());
    for g in &c.guards {
        guards.push(compile_expr_ast(g, &bound_mask)?);
    }
    let mut body = Vec::with_capacity(c.body.len());
    for b in &c.body {
        body.push(compile_expr_ast(b, &bound_mask)?);
    }
    Ok(CompiledClause { head, guards, body })
}

fn compile_pat_ast(
    p: &MatchPattern,
    bound: &mut [bool; MAX_MATCH_VAR + 1],
) -> Result<CompiledPat, HeapErr> {
    match p {
        MatchPattern::Wildcard => Ok(CompiledPat::Wildcard),
        MatchPattern::Var(v) => {
            if (*v as usize) > MAX_MATCH_VAR {
                return Err(HeapErr::BadArg);
            }
            bound[*v as usize] = true;
            Ok(CompiledPat::Var(*v))
        }
        MatchPattern::Nil => Ok(CompiledPat::Nil),
        MatchPattern::Literal(ConstSpec::Raw(w)) => Ok(CompiledPat::Literal(*w)),
        MatchPattern::Literal(ConstSpec::HeapCopied(_)) => Err(HeapErr::BadArg),
        MatchPattern::Tuple(elems) => {
            let mut out = Vec::with_capacity(elems.len());
            for e in elems {
                out.push(compile_pat_ast(e, bound)?);
            }
            Ok(CompiledPat::Tuple(out))
        }
        MatchPattern::Cons(h, t) => Ok(CompiledPat::Cons(
            Box::new(compile_pat_ast(h, bound)?),
            Box::new(compile_pat_ast(t, bound)?),
        )),
    }
}

fn compile_expr_ast(
    e: &MatchExpr,
    bound: &[bool; MAX_MATCH_VAR + 1],
) -> Result<CompiledExpr, HeapErr> {
    match e {
        MatchExpr::Var(v) => {
            if (*v as usize) > MAX_MATCH_VAR || !bound[*v as usize] {
                return Err(HeapErr::BadArg);
            }
            Ok(CompiledExpr::Var(*v))
        }
        MatchExpr::WholeRow => Ok(CompiledExpr::WholeRow),
        MatchExpr::AllBindings => Ok(CompiledExpr::AllBindings),
        MatchExpr::Const(ConstSpec::Raw(w)) => Ok(CompiledExpr::Const(*w)),
        MatchExpr::Const(ConstSpec::HeapCopied(_)) => Err(HeapErr::BadArg),
        MatchExpr::Nil => Ok(CompiledExpr::Nil),
        MatchExpr::MakeTuple(elems) => {
            let mut out = Vec::with_capacity(elems.len());
            for el in elems {
                out.push(compile_expr_ast(el, bound)?);
            }
            Ok(CompiledExpr::MakeTuple(out))
        }
        MatchExpr::MakeCons(h, t) => Ok(CompiledExpr::MakeCons(
            Box::new(compile_expr_ast(h, bound)?),
            Box::new(compile_expr_ast(t, bound)?),
        )),
        MatchExpr::Unary(op, a) => Ok(CompiledExpr::Unary(
            *op,
            Box::new(compile_expr_ast(a, bound)?),
        )),
        MatchExpr::Binary(op, a, b) => Ok(CompiledExpr::Binary(
            *op,
            Box::new(compile_expr_ast(a, bound)?),
            Box::new(compile_expr_ast(b, bound)?),
        )),
    }
}

fn parse_match_var_atom(name: &str) -> Option<u8> {
    let rest = name.strip_prefix('$')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: usize = rest.parse().ok()?;
    if val <= MAX_MATCH_VAR {
        Some(val as u8)
    } else {
        None
    }
}

fn compile_pat_from_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    word: RawWord,
    bound: &mut [bool; MAX_MATCH_VAR + 1],
    const_words: &mut EtsWordVec,
    const_bins: &mut EtsBinVec,
    const_memo: &mut HashMap<u64, RawWord>,
) -> Result<CompiledPat, HeapErr> {
    if word.0 == NIL_RAW {
        return Ok(CompiledPat::Nil);
    }
    if word.0 == EMPTY_TUPLE_RAW {
        return Ok(CompiledPat::Tuple(Vec::new()));
    }
    if let Some(atom_id) = word.as_atom()
        && let Some(name) = atoms.resolve(atom_id)
    {
        if name == "_" {
            return Ok(CompiledPat::Wildcard);
        }
        if let Some(var_idx) = parse_match_var_atom(&name) {
            bound[var_idx as usize] = true;
            return Ok(CompiledPat::Var(var_idx));
        }
    }
    if heap.ptr_tag(word) == Some(TAG_CONS) {
        let pair = heap
            .object_tail(word, TAG_CONS)
            .and_then(|s| s.get(..2))
            .map(|p| (p[0], p[1]))
            .ok_or(HeapErr::BadArg)?;
        let h = compile_pat_from_heap(
            heap,
            atoms,
            pair.0,
            bound,
            const_words,
            const_bins,
            const_memo,
        )?;
        let t = compile_pat_from_heap(
            heap,
            atoms,
            pair.1,
            bound,
            const_words,
            const_bins,
            const_memo,
        )?;
        return Ok(CompiledPat::Cons(Box::new(h), Box::new(t)));
    }
    if heap.ptr_tag(word) == Some(TAG_TUPLE) {
        let elems = {
            let tail = heap.object_tail(word, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
            let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return Err(HeapErr::BadArg);
            }
            let arity = RawWord::header_payload(hdr);
            tail.get(1..1 + arity).ok_or(HeapErr::BadArg)?.to_vec()
        };
        let mut out = Vec::with_capacity(elems.len());
        for e in elems {
            out.push(compile_pat_from_heap(
                heap,
                atoms,
                e,
                bound,
                const_words,
                const_bins,
                const_memo,
            )?);
        }
        return Ok(CompiledPat::Tuple(out));
    }
    let lit = copy_heap_to_slab_iter(
        heap,
        word,
        SPACE_LITERAL,
        const_words,
        const_bins,
        const_memo,
    )?;
    Ok(CompiledPat::Literal(lit))
}

#[allow(clippy::too_many_arguments)]
fn compile_expr_from_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    word: RawWord,
    bound: &[bool; MAX_MATCH_VAR + 1],
    is_body: bool,
    const_words: &mut EtsWordVec,
    const_bins: &mut EtsBinVec,
    const_memo: &mut HashMap<u64, RawWord>,
) -> Result<CompiledExpr, HeapErr> {
    if word.0 == NIL_RAW {
        return Ok(CompiledExpr::Nil);
    }
    if word.0 == EMPTY_TUPLE_RAW {
        return Err(HeapErr::BadArg);
    }
    if let Some(atom_id) = word.as_atom()
        && let Some(name) = atoms.resolve(atom_id)
    {
        if name == "$_" {
            return Ok(CompiledExpr::WholeRow);
        }
        if name == "$$" {
            return Ok(CompiledExpr::AllBindings);
        }
        if let Some(var_idx) = parse_match_var_atom(&name) {
            if !bound[var_idx as usize] {
                return Err(HeapErr::BadArg);
            }
            return Ok(CompiledExpr::Var(var_idx));
        }
        return Ok(CompiledExpr::Const(word));
    }
    if heap.ptr_tag(word) == Some(TAG_CONS) {
        let pair = heap
            .object_tail(word, TAG_CONS)
            .and_then(|s| s.get(..2))
            .map(|p| (p[0], p[1]))
            .ok_or(HeapErr::BadArg)?;
        let h = compile_expr_from_heap(
            heap,
            atoms,
            pair.0,
            bound,
            is_body,
            const_words,
            const_bins,
            const_memo,
        )?;
        let t = compile_expr_from_heap(
            heap,
            atoms,
            pair.1,
            bound,
            is_body,
            const_words,
            const_bins,
            const_memo,
        )?;
        return Ok(CompiledExpr::MakeCons(Box::new(h), Box::new(t)));
    }
    if heap.ptr_tag(word) == Some(TAG_TUPLE) {
        let elems = {
            let tail = heap.object_tail(word, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
            let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return Err(HeapErr::BadArg);
            }
            let arity = RawWord::header_payload(hdr);
            tail.get(1..1 + arity).ok_or(HeapErr::BadArg)?.to_vec()
        };
        if elems.len() == 1 && is_body {
            // Body escaped tuple `{{E1, E2, ...}}` or `{{}}`
            let inner = elems[0];
            if inner.0 == EMPTY_TUPLE_RAW {
                return Ok(CompiledExpr::MakeTuple(Vec::new()));
            }
            let inner_elems = {
                let tail = heap.object_tail(inner, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
                let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
                if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                    return Err(HeapErr::BadArg);
                }
                let arity = RawWord::header_payload(hdr);
                tail.get(1..1 + arity).ok_or(HeapErr::BadArg)?.to_vec()
            };
            let mut out = Vec::with_capacity(inner_elems.len());
            for e in inner_elems {
                out.push(compile_expr_from_heap(
                    heap,
                    atoms,
                    e,
                    bound,
                    is_body,
                    const_words,
                    const_bins,
                    const_memo,
                )?);
            }
            return Ok(CompiledExpr::MakeTuple(out));
        }
        let op_name = elems
            .first()
            .and_then(|w| w.as_atom())
            .and_then(|id| atoms.resolve(id))
            .ok_or(HeapErr::BadArg)?;
        if elems.len() == 2 && op_name == "const" {
            let lit = copy_heap_to_slab_iter(
                heap,
                elems[1],
                SPACE_LITERAL,
                const_words,
                const_bins,
                const_memo,
            )?;
            return Ok(CompiledExpr::Const(lit));
        }
        if elems.len() == 2 {
            let op = match op_name.as_str() {
                "is_integer" => UnaryOp::IsInteger,
                "is_atom" => UnaryOp::IsAtom,
                "is_binary" => UnaryOp::IsBinary,
                "is_bitstring" => UnaryOp::IsBitstring,
                "is_tuple" => UnaryOp::IsTuple,
                "is_list" => UnaryOp::IsList,
                "is_map" => UnaryOp::IsMap,
                "is_float" => UnaryOp::IsFloat,
                "is_number" => UnaryOp::IsNumber,
                "is_boolean" => UnaryOp::IsBoolean,
                "not" => UnaryOp::Not,
                "-" => UnaryOp::Neg,
                "+" => UnaryOp::Plus,
                "size" => UnaryOp::Size,
                "tuple_size" => UnaryOp::TupleSize,
                "byte_size" => UnaryOp::ByteSize,
                "bnot" => UnaryOp::Bnot,
                _ => return Err(HeapErr::BadArg),
            };
            let a = compile_expr_from_heap(
                heap,
                atoms,
                elems[1],
                bound,
                is_body,
                const_words,
                const_bins,
                const_memo,
            )?;
            return Ok(CompiledExpr::Unary(op, Box::new(a)));
        }
        if elems.len() == 3 {
            let op = match op_name.as_str() {
                "==" => BinaryOp::EqArith,
                "=:=" => BinaryOp::EqExact,
                "=/=" => BinaryOp::NeqExact,
                "/=" => BinaryOp::NeqArith,
                "<" => BinaryOp::Lt,
                "=<" => BinaryOp::Le,
                ">" => BinaryOp::Gt,
                ">=" => BinaryOp::Ge,
                "andalso" => BinaryOp::AndAlso,
                "orelse" => BinaryOp::OrElse,
                "and" => BinaryOp::And,
                "or" => BinaryOp::Or,
                "xor" => BinaryOp::Xor,
                "+" => BinaryOp::Add,
                "-" => BinaryOp::Sub,
                "*" => BinaryOp::Mul,
                "div" => BinaryOp::IntDiv,
                "rem" => BinaryOp::Rem,
                "band" => BinaryOp::Band,
                "bor" => BinaryOp::Bor,
                "bxor" => BinaryOp::Bxor,
                "bsl" => BinaryOp::Bsl,
                "bsr" => BinaryOp::Bsr,
                "element" => BinaryOp::Element,
                "map_get" => BinaryOp::MapGet,
                _ => return Err(HeapErr::BadArg),
            };
            let a = compile_expr_from_heap(
                heap,
                atoms,
                elems[1],
                bound,
                is_body,
                const_words,
                const_bins,
                const_memo,
            )?;
            let b = compile_expr_from_heap(
                heap,
                atoms,
                elems[2],
                bound,
                is_body,
                const_words,
                const_bins,
                const_memo,
            )?;
            return Ok(CompiledExpr::Binary(op, Box::new(a), Box::new(b)));
        }
        return Err(HeapErr::BadArg);
    }
    let lit = copy_heap_to_slab_iter(
        heap,
        word,
        SPACE_LITERAL,
        const_words,
        const_bins,
        const_memo,
    )?;
    Ok(CompiledExpr::Const(lit))
}

#[derive(Default)]
struct EvalScratch {
    words: Vec<RawWord>,
}

impl EvalScratch {
    #[inline(always)]
    fn clear(&mut self) {
        self.words.clear();
    }

    fn alloc_cons(&mut self, h: RawWord, t: RawWord) -> RawWord {
        let idx = self.words.len();
        self.words.push(h);
        self.words.push(t);
        RawWord::direct(TAG_CONS, SPACE_YOUNG, idx)
    }

    fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        let idx = self.words.len();
        self.words.push(RawWord::tuple_header(elems.len()));
        self.words.extend_from_slice(elems);
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    }

    fn alloc_float(&mut self, f: f64) -> RawWord {
        let idx = self.words.len();
        self.words.push(RawWord::float_header());
        self.words.push(RawWord(f.to_bits()));
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
    }
}

#[derive(Clone, Copy)]
struct EvalSource<'a> {
    row: &'a DetachedRow,
    consts: &'a DetachedRow,
    scratch_words: &'a [RawWord],
}

impl<'a> TermSource<'a> for EvalSource<'a> {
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
        let idx = raw.ptr_index();
        match raw.ptr_space() {
            SPACE_DETACHED => self.row.words.get(idx..),
            SPACE_LITERAL => self.consts.words.get(idx..),
            SPACE_YOUNG => self.scratch_words.get(idx..),
            _ => None,
        }
    }

    #[inline(always)]
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        match word.ptr_space() {
            SPACE_DETACHED => self.row.shared_bins.get(bin_id as usize)?.get(..byte_len),
            SPACE_LITERAL => self
                .consts
                .shared_bins
                .get(bin_id as usize)?
                .get(..byte_len),
            _ => None,
        }
    }

    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let arc = match word.ptr_space() {
            SPACE_DETACHED => self.row.shared_bins.get(bin_id as usize)?,
            SPACE_LITERAL => self.consts.shared_bins.get(bin_id as usize)?,
            _ => return None,
        };
        if byte_len == arc.len() {
            Some(Arc::clone(arc))
        } else {
            Some(Arc::new(alloc_tracked_bin_box(arc.get(..byte_len)?)))
        }
    }
}

fn match_pattern(
    pat: &CompiledPat,
    val: RawWord,
    row: &DetachedRow,
    consts: &DetachedRow,
    bindings: &mut [RawWord; MAX_MATCH_VAR + 1],
) -> bool {
    let mut stack: Vec<(&CompiledPat, RawWord)> = Vec::new();
    let mut cur_pat = pat;
    let mut cur_val = val;

    loop {
        let matched = match cur_pat {
            CompiledPat::Wildcard => true,
            CompiledPat::Nil => cur_val.0 == NIL_RAW,
            CompiledPat::Var(v) => {
                let slot = &mut bindings[*v as usize];
                if slot.is_non_value() {
                    *slot = cur_val;
                    true
                } else {
                    term_eq_exact_cross(row, *slot, row, cur_val)
                }
            }
            CompiledPat::Literal(lit) => term_eq_exact_cross(consts, *lit, row, cur_val),
            CompiledPat::Tuple(pats) => {
                if pats.is_empty() {
                    cur_val.0 == EMPTY_TUPLE_RAW
                } else if (cur_val.0 & TAG_MASK) != TAG_TUPLE {
                    false
                } else {
                    let idx = cur_val.ptr_index();
                    let Some(tail) = row.words.get(idx..) else {
                        return false;
                    };
                    let Some(&hdr) = tail.first() else {
                        return false;
                    };
                    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                        || RawWord::header_payload(hdr.0) != pats.len()
                    {
                        return false;
                    }
                    let Some(elems) = tail.get(1..1 + pats.len()) else {
                        return false;
                    };
                    for (p, &v) in pats.iter().zip(elems.iter()).rev() {
                        stack.push((p, v));
                    }
                    true
                }
            }
            CompiledPat::Cons(hp, tp) => {
                if (cur_val.0 & TAG_MASK) != TAG_CONS {
                    false
                } else {
                    let idx = cur_val.ptr_index();
                    let Some(pair) = row.words.get(idx..idx + 2) else {
                        return false;
                    };
                    stack.push((tp, pair[1]));
                    stack.push((hp, pair[0]));
                    true
                }
            }
        };
        if !matched {
            return false;
        }
        match stack.pop() {
            Some((np, nv)) => {
                cur_pat = np;
                cur_val = nv;
            }
            None => return true,
        }
    }
}

#[inline(always)]
fn eval_bool_atom(b: bool) -> RawWord {
    if b {
        RawWord::atom(ATOM_TRUE)
    } else {
        RawWord::atom(ATOM_FALSE)
    }
}

#[derive(Clone)]
enum EvalNum {
    Int(BigVal),
    Float(f64),
}

fn eval_as_num(src: EvalSource<'_>, w: RawWord) -> Option<EvalNum> {
    if let Some(bv) = BigVal::from_source(src, w) {
        return Some(EvalNum::Int(bv));
    }
    let tail = src.object_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) == HDR_FLOAT {
        Some(EvalNum::Float(f64::from_bits(tail.get(1)?.0)))
    } else {
        None
    }
}

fn bigval_to_f64(bv: &BigVal) -> Option<f64> {
    if bv.limbs.is_empty() {
        return Some(0.0);
    }
    if bv.limbs.len() == 1 {
        let f = bv.limbs[0] as f64;
        return Some(if bv.neg { -f } else { f });
    }
    // Convert top 2 limbs scaled if within f64 range.
    let top_bit = (bv.limbs.len() - 1) * 64 + (64 - bv.limbs.last()?.leading_zeros() as usize);
    if top_bit > 1024 {
        return None;
    }
    let mut acc = 0.0f64;
    for &limb in bv.limbs.iter().rev() {
        acc = acc * 18446744073709551616.0 + (limb as f64);
    }
    if !acc.is_finite() {
        return None;
    }
    Some(if bv.neg { -acc } else { acc })
}

fn eval_expr_to_eval_word(
    expr: &CompiledExpr,
    row: &DetachedRow,
    consts: &DetachedRow,
    bindings: &[RawWord; MAX_MATCH_VAR + 1],
    scratch: &mut EvalScratch,
    atoms: Option<&AtomTable>,
) -> Option<RawWord> {
    match expr {
        CompiledExpr::Var(v) => {
            let w = bindings[*v as usize];
            if w.is_non_value() { None } else { Some(w) }
        }
        CompiledExpr::WholeRow => Some(row.root),
        CompiledExpr::AllBindings => {
            // Collect bound vars in ascending order; caller guarantees bound_vars_sorted via clause,
            // and in `AllBindings` any non-NON_VALUE binding in 1..=99 (or 0..=99) is included.
            let mut list = RawWord::nil();
            for &w in bindings.iter().rev() {
                if !w.is_non_value() {
                    list = scratch.alloc_cons(w, list);
                }
            }
            Some(list)
        }
        CompiledExpr::Const(w) => Some(*w),
        CompiledExpr::Nil => Some(RawWord::nil()),
        CompiledExpr::MakeTuple(elems) => {
            let mut vals = Vec::with_capacity(elems.len());
            for e in elems {
                vals.push(eval_expr_to_eval_word(
                    e, row, consts, bindings, scratch, atoms,
                )?);
            }
            Some(scratch.alloc_tuple(&vals))
        }
        CompiledExpr::MakeCons(h, t) => {
            let hv = eval_expr_to_eval_word(h, row, consts, bindings, scratch, atoms)?;
            let tv = eval_expr_to_eval_word(t, row, consts, bindings, scratch, atoms)?;
            Some(scratch.alloc_cons(hv, tv))
        }
        CompiledExpr::Unary(op, a) => {
            let av = eval_expr_to_eval_word(a, row, consts, bindings, scratch, atoms)?;
            let src = EvalSource {
                row,
                consts,
                scratch_words: &scratch.words,
            };
            match op {
                UnaryOp::IsInteger => Some(eval_bool_atom(is_integer_src(src, av))),
                UnaryOp::IsAtom => Some(eval_bool_atom(av.is_atom())),
                UnaryOp::IsBinary => Some(eval_bool_atom(is_binary_src(src, av, true))),
                UnaryOp::IsBitstring => Some(eval_bool_atom(is_binary_src(src, av, false))),
                UnaryOp::IsTuple => Some(eval_bool_atom(
                    av.0 == EMPTY_TUPLE_RAW || src.ptr_tag(av) == Some(TAG_TUPLE),
                )),
                UnaryOp::IsList => Some(eval_bool_atom(
                    av.0 == NIL_RAW || src.ptr_tag(av) == Some(TAG_CONS),
                )),
                UnaryOp::IsMap => Some(eval_bool_atom(is_map_src(src, av))),
                UnaryOp::IsFloat => Some(eval_bool_atom(is_boxed_subtag(src, av, HDR_FLOAT))),
                UnaryOp::IsNumber => Some(eval_bool_atom(
                    is_integer_src(src, av) || is_boxed_subtag(src, av, HDR_FLOAT),
                )),
                UnaryOp::IsBoolean => Some(eval_bool_atom(
                    av == RawWord::atom(ATOM_TRUE) || av == RawWord::atom(ATOM_FALSE),
                )),
                UnaryOp::Not => {
                    if av == RawWord::atom(ATOM_TRUE) {
                        Some(RawWord::atom(ATOM_FALSE))
                    } else if av == RawWord::atom(ATOM_FALSE) {
                        Some(RawWord::atom(ATOM_TRUE))
                    } else {
                        None
                    }
                }
                UnaryOp::Plus => match eval_as_num(src, av)? {
                    EvalNum::Int(_) | EvalNum::Float(_) => Some(av),
                },
                UnaryOp::Neg => match eval_as_num(src, av)? {
                    EvalNum::Int(mut bv) => {
                        if !bv.is_zero() {
                            bv.neg = !bv.neg;
                        }
                        Some(bv.alloc_in_words(&mut scratch.words, SPACE_YOUNG))
                    }
                    EvalNum::Float(f) => Some(scratch.alloc_float(-f)),
                },
                UnaryOp::Size => {
                    if av.0 == EMPTY_TUPLE_RAW {
                        Some(RawWord::small(0))
                    } else if src.ptr_tag(av) == Some(TAG_TUPLE) {
                        let tail = src.object_tail(av, TAG_TUPLE)?;
                        let arity = RawWord::header_payload(tail.first()?.0);
                        Some(RawWord::small(arity as i64))
                    } else {
                        binary_byte_size_src(src, av).map(|bytes| RawWord::small(bytes as i64))
                    }
                }
                UnaryOp::TupleSize => {
                    if av.0 == EMPTY_TUPLE_RAW {
                        Some(RawWord::small(0))
                    } else if src.ptr_tag(av) == Some(TAG_TUPLE) {
                        let tail = src.object_tail(av, TAG_TUPLE)?;
                        let arity = RawWord::header_payload(tail.first()?.0);
                        Some(RawWord::small(arity as i64))
                    } else {
                        None
                    }
                }
                UnaryOp::ByteSize => {
                    binary_byte_size_src(src, av).map(|b| RawWord::small(b as i64))
                }
                UnaryOp::Bnot => {
                    let bv = BigVal::from_source(src, av)?;
                    let one = BigVal {
                        neg: false,
                        limbs: vec![1],
                    };
                    let mut res = bv.add_signed(&one);
                    if !res.is_zero() {
                        res.neg = !res.neg;
                    }
                    Some(res.alloc_in_words(&mut scratch.words, SPACE_YOUNG))
                }
            }
        }
        CompiledExpr::Binary(op, a, b) => {
            if *op == BinaryOp::AndAlso {
                let av = eval_expr_to_eval_word(a, row, consts, bindings, scratch, atoms)?;
                if av == RawWord::atom(ATOM_FALSE) {
                    return Some(av);
                }
                if av != RawWord::atom(ATOM_TRUE) {
                    return None;
                }
                return eval_expr_to_eval_word(b, row, consts, bindings, scratch, atoms);
            }
            if *op == BinaryOp::OrElse {
                let av = eval_expr_to_eval_word(a, row, consts, bindings, scratch, atoms)?;
                if av == RawWord::atom(ATOM_TRUE) {
                    return Some(av);
                }
                if av != RawWord::atom(ATOM_FALSE) {
                    return None;
                }
                return eval_expr_to_eval_word(b, row, consts, bindings, scratch, atoms);
            }
            let av = eval_expr_to_eval_word(a, row, consts, bindings, scratch, atoms)?;
            let bv = eval_expr_to_eval_word(b, row, consts, bindings, scratch, atoms)?;
            let src = EvalSource {
                row,
                consts,
                scratch_words: &scratch.words,
            };
            match op {
                BinaryOp::EqExact => Some(eval_bool_atom(term_eq_exact_cross(src, av, src, bv))),
                BinaryOp::NeqExact => Some(eval_bool_atom(!term_eq_exact_cross(src, av, src, bv))),
                BinaryOp::EqArith
                | BinaryOp::NeqArith
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    let ord = match atoms {
                        Some(tbl) => tbl.with_read_slice(|slice| {
                            let res =
                                |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
                            term_cmp_cross(src, av, src, bv, false, Some(&res))
                        }),
                        None => term_cmp_cross(src, av, src, bv, false, None),
                    };
                    let ok = match op {
                        BinaryOp::EqArith => ord == Ordering::Equal,
                        BinaryOp::NeqArith => ord != Ordering::Equal,
                        BinaryOp::Lt => ord == Ordering::Less,
                        BinaryOp::Le => ord != Ordering::Greater,
                        BinaryOp::Gt => ord == Ordering::Greater,
                        BinaryOp::Ge => ord != Ordering::Less,
                        _ => unreachable!(),
                    };
                    Some(eval_bool_atom(ok))
                }
                BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => {
                    let ba = match av {
                        w if w == RawWord::atom(ATOM_TRUE) => true,
                        w if w == RawWord::atom(ATOM_FALSE) => false,
                        _ => return None,
                    };
                    let bb = match bv {
                        w if w == RawWord::atom(ATOM_TRUE) => true,
                        w if w == RawWord::atom(ATOM_FALSE) => false,
                        _ => return None,
                    };
                    let out = match op {
                        BinaryOp::And => ba && bb,
                        BinaryOp::Or => ba || bb,
                        BinaryOp::Xor => ba ^ bb,
                        _ => unreachable!(),
                    };
                    Some(eval_bool_atom(out))
                }
                BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul => {
                    match (eval_as_num(src, av)?, eval_as_num(src, bv)?) {
                        (EvalNum::Int(ia), EvalNum::Int(ib)) => {
                            let res = match op {
                                BinaryOp::Add => ia.add_signed(&ib),
                                BinaryOp::Sub => {
                                    let mut neg_b = ib;
                                    if !neg_b.is_zero() {
                                        neg_b.neg = !neg_b.neg;
                                    }
                                    ia.add_signed(&neg_b)
                                }
                                BinaryOp::Mul => mul_bigval(&ia, &ib),
                                _ => unreachable!(),
                            };
                            Some(res.alloc_in_words(&mut scratch.words, SPACE_YOUNG))
                        }
                        (na, nb) => {
                            let fa = match na {
                                EvalNum::Float(f) => f,
                                EvalNum::Int(i) => bigval_to_f64(&i)?,
                            };
                            let fb = match nb {
                                EvalNum::Float(f) => f,
                                EvalNum::Int(i) => bigval_to_f64(&i)?,
                            };
                            let out = match op {
                                BinaryOp::Add => fa + fb,
                                BinaryOp::Sub => fa - fb,
                                BinaryOp::Mul => fa * fb,
                                _ => unreachable!(),
                            };
                            if !out.is_finite() {
                                return None;
                            }
                            Some(scratch.alloc_float(out))
                        }
                    }
                }
                BinaryOp::IntDiv | BinaryOp::Rem => {
                    let ia = bv_to_i128(&BigVal::from_source(src, av)?)?;
                    let ib = bv_to_i128(&BigVal::from_source(src, bv)?)?;
                    if ib == 0 {
                        return None;
                    }
                    let q = match op {
                        BinaryOp::IntDiv => ia.checked_div(ib)?,
                        BinaryOp::Rem => ia.checked_rem(ib)?,
                        _ => unreachable!(),
                    };
                    let res = i128_to_bigval(q);
                    Some(res.alloc_in_words(&mut scratch.words, SPACE_YOUNG))
                }
                BinaryOp::Band | BinaryOp::Bor | BinaryOp::Bxor => {
                    let ia = bv_to_i128(&BigVal::from_source(src, av)?)?;
                    let ib = bv_to_i128(&BigVal::from_source(src, bv)?)?;
                    let r = match op {
                        BinaryOp::Band => ia & ib,
                        BinaryOp::Bor => ia | ib,
                        BinaryOp::Bxor => ia ^ ib,
                        _ => unreachable!(),
                    };
                    Some(i128_to_bigval(r).alloc_in_words(&mut scratch.words, SPACE_YOUNG))
                }
                BinaryOp::Bsl | BinaryOp::Bsr => {
                    let ia = bv_to_i128(&BigVal::from_source(src, av)?)?;
                    let sh = bv_to_i128(&BigVal::from_source(src, bv)?)?;
                    let shift = i32::try_from(sh).ok()?;
                    let eff = if *op == BinaryOp::Bsl { shift } else { -shift };
                    let r = if eff >= 0 {
                        let s = eff as u32;
                        if s >= 127 {
                            return None;
                        }
                        ia.checked_shl(s)?
                    } else {
                        let s = (-eff) as u32;
                        if s >= 127 {
                            if ia < 0 { -1 } else { 0 }
                        } else {
                            ia >> s
                        }
                    };
                    Some(i128_to_bigval(r).alloc_in_words(&mut scratch.words, SPACE_YOUNG))
                }
                BinaryOp::Element => {
                    let pos = av.as_small()?;
                    if pos <= 0 || src.ptr_tag(bv) != Some(TAG_TUPLE) {
                        return None;
                    }
                    let tail = src.object_tail(bv, TAG_TUPLE)?;
                    let arity = RawWord::header_payload(tail.first()?.0);
                    let pos_u = pos as usize;
                    if pos_u > arity {
                        return None;
                    }
                    tail.get(pos_u).copied()
                }
                BinaryOp::MapGet => map_lookup_exact(src, bv, src, av),
                BinaryOp::AndAlso | BinaryOp::OrElse => unreachable!(),
            }
        }
    }
}

fn mul_bigval(a: &BigVal, b: &BigVal) -> BigVal {
    if a.is_zero() || b.is_zero() {
        return BigVal::zero();
    }
    let mut out = vec![0u64; a.limbs.len() + b.limbs.len()];
    for (i, &ai) in a.limbs.iter().enumerate() {
        let mut carry = 0u128;
        for (j, &bj) in b.limbs.iter().enumerate() {
            let acc = (ai as u128) * (bj as u128) + (out[i + j] as u128) + carry;
            out[i + j] = acc as u64;
            carry = acc >> 64;
        }
        out[i + b.limbs.len()] = carry as u64;
    }
    let mut res = BigVal {
        neg: a.neg ^ b.neg,
        limbs: out,
    };
    res.normalize();
    res
}

fn bv_to_i128(bv: &BigVal) -> Option<i128> {
    if bv.limbs.is_empty() {
        return Some(0);
    }
    if bv.limbs.len() > 2 {
        return None;
    }
    let lo = bv.limbs[0] as u128;
    let hi = bv.limbs.get(1).map_or(0u128, |&x| (x as u128) << 64);
    let mag = lo | hi;
    if bv.neg {
        if mag <= (i128::MAX as u128) + 1 {
            Some((mag as i128).wrapping_neg())
        } else {
            None
        }
    } else {
        i128::try_from(mag).ok()
    }
}

fn i128_to_bigval(v: i128) -> BigVal {
    if v == 0 {
        return BigVal::zero();
    }
    let mag = v.unsigned_abs();
    let lo = mag as u64;
    let hi = (mag >> 64) as u64;
    let limbs = if hi == 0 { vec![lo] } else { vec![lo, hi] };
    BigVal { neg: v < 0, limbs }
}

#[inline(always)]
fn is_boxed_subtag<'a, S: TermSource<'a>>(src: S, w: RawWord, subtag: u64) -> bool {
    let Some(tail) = src.object_tail(w, TAG_BOXED) else {
        return false;
    };
    tail.first()
        .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == subtag)
}

#[inline(always)]
fn is_integer_src<'a, S: TermSource<'a>>(src: S, w: RawWord) -> bool {
    w.as_small().is_some() || is_boxed_subtag(src, w, HDR_BIG_INT)
}

#[inline(always)]
fn is_map_src<'a, S: TermSource<'a>>(src: S, w: RawWord) -> bool {
    let Some(tail) = src.object_tail(w, TAG_BOXED) else {
        return false;
    };
    tail.first()
        .is_some_and(|h| matches!(h.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE))
}

#[inline(always)]
fn is_binary_src<'a, S: TermSource<'a>>(src: S, w: RawWord, require_byte_aligned: bool) -> bool {
    let Some(tail) = src.object_tail(w, TAG_BOXED) else {
        return false;
    };
    let Some(&hdr) = tail.first() else {
        return false;
    };
    match hdr.0 & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => true,
        HDR_SUB_BIN => {
            if !require_byte_aligned {
                return true;
            }
            let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr.0);
            bit_len_rem == 0
        }
        _ => false,
    }
}

#[inline(always)]
fn binary_byte_size_src<'a, S: TermSource<'a>>(src: S, w: RawWord) -> Option<usize> {
    let tail = src.object_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => Some(RawWord::header_payload(hdr)),
        HDR_SUB_BIN => {
            let len_word = tail.get(3)?.0 as usize;
            let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr);
            Some(len_word + usize::from(bit_len_rem != 0))
        }
        _ => None,
    }
}
