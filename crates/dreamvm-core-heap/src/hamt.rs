//! Large map (`HDR_HAMT_NODE`): a 32-way bitmap-compressed persistent hash trie keyed by
//! DREAM's zero-transcode 64-bit value hash (`dream_map_hash64`), consuming 5 hash bits per
//! level (`13` bitmap levels + collision leaf nodes).
//!
//! Layout:
//! - Head node (`2 + n` words): `[hamt_head_header(bitmap: u32), small(size), children...]`
//! - Inner node (`1 + n` words): `[hamt_inner_header(bitmap: u32), children...]`
//! - Collision node (`1 + n` words): `[hamt_collision_header(n), leaf_0..leaf_{n-1}]`
//! - Leaves are `[K | V]` cons cells.
//!
//! Maps of `<= 32` keys stay `FlatMap`; inserting a 33rd distinct key promotes directly to a
//! 32-way `HAMT`. Path-copying inserts and removals copy children through fixed `[RawWord; 33]`
//! stack buffers with zero heap `Vec` allocations.

use core::hint::cold_path;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use dreamvm_core_word::{
    BrandWord, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
    TAG_TUPLE,
};

use crate::ProcWordVec;
use crate::etf_wire::RawWordSource;
use crate::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
};
use crate::region::{HeapErr, HeapMut, TurnRead};

const HAMT_BITS: u32 = 5;
const HAMT_FANOUT: usize = 1 << HAMT_BITS; // 32
const HAMT_MASK: u64 = (HAMT_FANOUT as u64) - 1; // 31
/// 13 five-bit levels consume all 64 hash bits (`shift = 0, 5, ..., 60`; `shift >= 65` -> collision).
const HAMT_MAX_SHIFT: u32 = 65;
const HAMT_MAX_LEVEL: usize = 13;

/// The most child steps from a trie's head to a leaf: 13 bitmap levels plus a collision node.
pub const HAMT_MAX_PATH: usize = 14;

/// Work iterations per reduction for sliced structural `HAMT` merge.
pub const MAP_MERGE_ITERATIONS_PER_RED: u64 = 16;

// ============================================================================
// Zero-Transcode 64-bit Value Hash (`dream_map_hash64`)
// ============================================================================

const HASH_TAG_FLOAT: u64 = 0xF10A_7000_0000_0001;
const HASH_TAG_BINARY: u64 = 0xB1A7_0000_0000_0002;
const HASH_TAG_POS_BIG: u64 = 0xB160_0000_0000_0003;
const HASH_TAG_NEG_BIG: u64 = 0xB161_0000_0000_0004;
const HASH_TAG_TUPLE: u64 = 0x7091_E000_0000_0005;
const HASH_TAG_CONS: u64 = 0xC0A5_0000_0000_0006;
const HASH_TAG_CONS_TAIL: u64 = 0xC0A5_7A11_0000_0007;
const HASH_TAG_MAP: u64 = 0x3A90_0000_0000_0008;
const HASH_TAG_REF: u64 = 0xAEF0_0000_0000_0009;
const HASH_TAG_EXT_ID: u64 = 0xE1D0_0000_0000_000A;
const HASH_TAG_CLOSURE: u64 = 0xC105_0000_0000_000B;
const HASH_TAG_NATIVE_REC: u64 = 0xAECA_0000_0000_000C;
const HASH_TAG_OTHER: u64 = 0x07AE_0000_0000_000D;

/// 64-bit SplitMix finalizer: full avalanche across all 64 bits in 5 ALU ops.
#[inline(always)]
pub const fn splitmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline(always)]
const fn mix_step(state: u64, word: u64) -> u64 {
    (state ^ word)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .rotate_left(31)
}

/// Fast immediate-key hash (`0` heap reads). Returns `None` for boxed/tuple/cons/overflow keys.
#[inline(always)]
pub const fn immediate_key_hash(key: RawWord) -> Option<u64> {
    if (key.0 & 0b110) == 0 {
        Some(splitmix64(key.0))
    } else {
        None
    }
}

/// Hashes byte slice in LE 8-byte words matching `HDR_HEAP_BIN`'s packed word layout.
#[inline]
fn hash_bytes_state(bytes: &[u8], bit_len: usize) -> u64 {
    let mut h = mix_step(HASH_TAG_BINARY, bit_len as u64);
    let (chunks, rem) = bytes.as_chunks::<8>();
    for chunk in chunks {
        h = mix_step(h, u64::from_le_bytes(*chunk));
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = mix_step(h, u64::from_le_bytes(tail));
    }
    h
}

/// Hashes an inline `HDR_HEAP_BIN` directly from `&tail[1..1 + data_words]` with zero byte unpacking.
#[inline]
fn hash_heap_bin_state(tail: &[RawWord], byte_len: usize) -> u64 {
    let mut h = mix_step(HASH_TAG_BINARY, (byte_len as u64).wrapping_mul(8));
    let data_words = byte_len.div_ceil(8);
    if let Some(words) = tail.get(1..1 + data_words) {
        let rem = byte_len & 7;
        if rem == 0 {
            for &w in words {
                h = mix_step(h, w.0);
            }
        } else if let Some((&last, full)) = words.split_last() {
            for &w in full {
                h = mix_step(h, w.0);
            }
            let mask = (1u64 << (rem * 8)) - 1;
            h = mix_step(h, last.0 & mask);
        }
    }
    h
}

/// Hashes a `HDR_SUB_BIN` with zero heap allocations for byte-aligned slices (both `RefcBin` and
/// `HeapBin` parents) and exact bit-level hashing for unaligned bitstrings.
fn hash_sub_bin_state(src: &impl RawWordSource, tail: &[RawWord], hdr: u64) -> Option<u64> {
    let sub = tail.first_chunk::<4>()?;
    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
    let orig = sub[1];
    let byte_off = sub[2].0 as usize;
    let byte_len = sub[3].0 as usize;
    let orig_tail = src.read_tail(orig, TAG_BOXED)?;
    let orig_hdr = orig_tail.first()?.0;

    if bit_off_rem == 0 && bit_len_rem == 0 {
        let end_byte = byte_off.checked_add(byte_len)?;
        match orig_hdr & HDR_SUBTAG_MASK {
            HDR_REFC_BIN => {
                let total = RawWord::header_payload(orig_hdr);
                let slice = src.read_bin_slice(orig_tail.get(1)?.0 as u32, total)?;
                let sub_slice = slice.get(byte_off..end_byte)?;
                return Some(hash_bytes_state(sub_slice, byte_len.checked_mul(8)?));
            }
            HDR_HEAP_BIN => {
                let total = RawWord::header_payload(orig_hdr);
                if end_byte > total || total > crate::binary::ON_HEAP_BIN_LIMIT {
                    return None;
                }
                let mut stack_buf = [0u8; crate::binary::ON_HEAP_BIN_LIMIT];
                let data_words = total.div_ceil(8);
                let words = orig_tail.get(1..1 + data_words)?;
                for (i, &w) in words.iter().enumerate() {
                    let le = w.0.to_le_bytes();
                    let start = i * 8;
                    let take = (total - start).min(8);
                    stack_buf[start..start + take].copy_from_slice(&le[..take]);
                }
                return Some(hash_bytes_state(
                    &stack_buf[byte_off..end_byte],
                    byte_len.checked_mul(8)?,
                ));
            }
            _ => return None,
        }
    }

    // Cold path: unaligned or non-byte-multiple bitstring.
    let total_bits = byte_len.checked_mul(8)?.checked_add(bit_len_rem as usize)?;
    let out_bytes = total_bits.div_ceil(8);
    let mut stack_orig = [0u8; crate::binary::ON_HEAP_BIN_LIMIT];
    let orig_slice: &[u8] = match orig_hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(orig_hdr);
            src.read_bin_slice(orig_tail.get(1)?.0 as u32, total)?
        }
        HDR_HEAP_BIN => {
            let total = RawWord::header_payload(orig_hdr);
            if total > crate::binary::ON_HEAP_BIN_LIMIT {
                return None;
            }
            let data_words = total.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            for (i, &w) in words.iter().enumerate() {
                let le = w.0.to_le_bytes();
                let start = i * 8;
                let take = (total - start).min(8);
                stack_orig[start..start + take].copy_from_slice(&le[..take]);
            }
            &stack_orig[..total]
        }
        _ => return None,
    };

    let base_bit = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
    if base_bit.checked_add(total_bits)? > orig_slice.len().checked_mul(8)? {
        return None;
    }

    let mut h = mix_step(HASH_TAG_BINARY, total_bits as u64);
    let mut chunk = [0u8; 8];
    let mut cpos = 0usize;
    let rem_bits = total_bits & 7;
    for i in 0..out_bytes {
        let mut byte = if bit_off_rem == 0 {
            orig_slice.get(byte_off + i).copied().unwrap_or(0)
        } else {
            let b0 = orig_slice.get(byte_off + i).copied().unwrap_or(0);
            let b1 = orig_slice.get(byte_off + i + 1).copied().unwrap_or(0);
            (b0 << bit_off_rem) | (b1 >> (8 - bit_off_rem))
        };
        if i + 1 == out_bytes && rem_bits != 0 {
            byte &= 0xFFu8 << (8 - rem_bits);
        }
        chunk[cpos] = byte;
        cpos += 1;
        if cpos == 8 {
            h = mix_step(h, u64::from_le_bytes(chunk));
            chunk = [0u8; 8];
            cpos = 0;
        }
    }
    if cpos != 0 {
        h = mix_step(h, u64::from_le_bytes(chunk));
    }
    Some(h)
}

/// DREAM map hash of a byte-aligned binary key with these bytes (matches `dream_map_hash64` for
/// `HeapBin`, `RefcBin`, and byte-aligned `SubBin` with identical bytes).
#[inline]
pub fn binary_key_hash(bytes: &[u8]) -> u64 {
    splitmix64(hash_bytes_state(bytes, bytes.len().wrapping_mul(8)))
}

/// Zero-transcode 64-bit value hash for DREAM's 32-way `HAMT`.
///
/// Properties:
/// - Immediates (`(key.0 & 0b110) == 0`): 5-op `splitmix64(key.0)` with zero heap reads.
/// - Floats: hashes IEEE-754 `to_bits()` (`-0.0` != `+0.0`, matching `=:=`).
/// - Byte-aligned `HeapBin` / `RefcBin` / `SubBin`: hashes identical words with zero `Vec<u8>` allocs.
/// - Equal values in different arenas (`Young`/`Old`/`Literal`/`Overflow`) always hash identically.
/// - Compound keys use a 16-entry inline stack worklist (heap spill only past depth 16) and hash
///   nested maps order-independently in `O(1)` Rust call stack.
#[inline]
pub fn dream_map_hash64(src: &impl RawWordSource, key: RawWord) -> u64 {
    if (key.0 & 0b110) == 0 {
        return splitmix64(key.0);
    }
    // Fast leaf path for top-level binaries and floats (zero worklist setup).
    if let Some(tail) = src.read_tail(key, TAG_BOXED)
        && let Some(&hdr_w) = tail.first()
    {
        let hdr = hdr_w.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let byte_len = RawWord::header_payload(hdr);
                return splitmix64(hash_heap_bin_state(tail, byte_len));
            }
            HDR_REFC_BIN => {
                let byte_len = RawWord::header_payload(hdr);
                if let Some(bin_id) = tail.get(1).map(|w| w.0 as u32)
                    && let Some(slice) = src.read_bin_slice(bin_id, byte_len)
                {
                    return splitmix64(hash_bytes_state(slice, byte_len.wrapping_mul(8)));
                }
            }
            HDR_SUB_BIN => {
                if let Some(h) = hash_sub_bin_state(src, tail, hdr) {
                    return splitmix64(h);
                }
            }
            HDR_FLOAT => {
                if let Some(&bits) = tail.get(1) {
                    return splitmix64(mix_step(HASH_TAG_FLOAT, bits.0));
                }
            }
            HDR_BIG_INT => {
                let len = RawWord::header_payload(hdr);
                let tag = if RawWord::big_int_is_negative(hdr) {
                    HASH_TAG_NEG_BIG
                } else {
                    HASH_TAG_POS_BIG
                };
                let mut h = mix_step(tag, len as u64);
                if let Some(limbs) = tail.get(1..1 + len) {
                    for &w in limbs {
                        h = mix_step(h, w.0);
                    }
                }
                return splitmix64(h);
            }
            _ => {}
        }
    }
    dream_map_hash64_compound(src, key)
}

#[derive(Clone, Copy)]
enum HashWork {
    Term(RawWord),
    MapPairKeyDone,
    MapPairEnd,
    MapEnd,
}

struct HashStack {
    inline: [HashWork; 16],
    inline_len: usize,
    spill: Vec<HashWork>,
}

impl HashStack {
    #[inline(always)]
    fn new() -> Self {
        Self {
            inline: [HashWork::MapEnd; 16],
            inline_len: 0,
            spill: Vec::new(),
        }
    }

    #[inline(always)]
    fn push(&mut self, item: HashWork) {
        if self.spill.is_empty() && self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = item;
            self.inline_len += 1;
        } else {
            self.spill.push(item);
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<HashWork> {
        if let Some(item) = self.spill.pop() {
            Some(item)
        } else if self.inline_len > 0 {
            self.inline_len -= 1;
            Some(self.inline[self.inline_len])
        } else {
            None
        }
    }
}

struct MapHashFrame {
    parent_state: u64,
    size: u64,
    entry_sum: u64,
    cur_key_hash: u64,
}

#[inline(never)]
#[cold]
fn dream_map_hash64_compound(src: &impl RawWordSource, root: RawWord) -> u64 {
    let mut stack = HashStack::new();
    let mut map_frames: Vec<MapHashFrame> = Vec::new();
    let mut state = 0x517C_C1B7_2722_0A95u64;
    let mut current = Some(HashWork::Term(root));

    while let Some(work) = current {
        match work {
            HashWork::MapPairKeyDone => {
                if let Some(frame) = map_frames.last_mut() {
                    frame.cur_key_hash = splitmix64(state);
                }
                state = 0x517C_C1B7_2722_0A95u64;
            }
            HashWork::MapPairEnd => {
                if let Some(frame) = map_frames.last_mut() {
                    let val_hash = splitmix64(state);
                    let pair_hash = splitmix64(frame.cur_key_hash ^ splitmix64(val_hash));
                    frame.entry_sum = frame.entry_sum.wrapping_add(pair_hash);
                }
                state = 0x517C_C1B7_2722_0A95u64;
            }
            HashWork::MapEnd => {
                if let Some(frame) = map_frames.pop() {
                    let mut mh = mix_step(HASH_TAG_MAP, frame.size);
                    mh = mix_step(mh, frame.entry_sum);
                    state = mix_step(frame.parent_state, splitmix64(mh));
                }
            }
            HashWork::Term(mut term) => loop {
                if (term.0 & 0b110) == 0 {
                    state = mix_step(state, splitmix64(term.0));
                    break;
                }
                let tag = match term.as_overflow_ref() {
                    Some((t, _)) => t,
                    None => term.tag(),
                };
                match tag {
                    TAG_CONS => {
                        state = mix_step(state, HASH_TAG_CONS);
                        let mut cur = term;
                        let mut continue_with_head = false;
                        while let Some(cell) = src.read_tail(cur, TAG_CONS).and_then(|s| s.get(..2))
                        {
                            let head = cell[0];
                            let tail = cell[1];
                            if (head.0 & 0b110) == 0 {
                                state = mix_step(state, splitmix64(head.0));
                                let tail_tag = match tail.as_overflow_ref() {
                                    Some((t, _)) => t,
                                    None => tail.tag(),
                                };
                                if tail_tag == TAG_CONS {
                                    cur = tail;
                                    continue;
                                }
                                state = mix_step(state, HASH_TAG_CONS_TAIL);
                                if (tail.0 & 0b110) == 0 {
                                    state = mix_step(state, splitmix64(tail.0));
                                } else {
                                    stack.push(HashWork::Term(tail));
                                }
                                break;
                            }
                            let tail_tag = match tail.as_overflow_ref() {
                                Some((t, _)) => t,
                                None => tail.tag(),
                            };
                            if tail_tag == TAG_CONS {
                                stack.push(HashWork::Term(tail));
                            } else {
                                state = mix_step(state, HASH_TAG_CONS_TAIL);
                                if (tail.0 & 0b110) == 0 {
                                    state = mix_step(state, splitmix64(tail.0));
                                } else {
                                    stack.push(HashWork::Term(tail));
                                }
                            }
                            term = head;
                            continue_with_head = true;
                            break;
                        }
                        if continue_with_head {
                            continue;
                        }
                        break;
                    }
                    TAG_TUPLE => {
                        let Some(tail) = src.read_tail(term, TAG_TUPLE) else {
                            state = mix_step(state, HASH_TAG_OTHER);
                            break;
                        };
                        let arity = tail.first().map_or(0, |h| RawWord::header_payload(h.0));
                        state = mix_step(state, HASH_TAG_TUPLE);
                        state = mix_step(state, arity as u64);
                        if let Some(elems) = tail.get(1..1 + arity)
                            && let Some((&first, rest)) = elems.split_first()
                        {
                            for &e in rest.iter().rev() {
                                stack.push(HashWork::Term(e));
                            }
                            term = first;
                            continue;
                        }
                        break;
                    }
                    TAG_BOXED => {
                        let Some(tail) = src.read_tail(term, TAG_BOXED) else {
                            state = mix_step(state, HASH_TAG_OTHER);
                            break;
                        };
                        let Some(&hdr_w) = tail.first() else {
                            state = mix_step(state, HASH_TAG_OTHER);
                            break;
                        };
                        let hdr = hdr_w.0;
                        match hdr & HDR_SUBTAG_MASK {
                            HDR_HEAP_BIN => {
                                let byte_len = RawWord::header_payload(hdr);
                                state = mix_step(
                                    state,
                                    splitmix64(hash_heap_bin_state(tail, byte_len)),
                                );
                            }
                            HDR_REFC_BIN => {
                                let byte_len = RawWord::header_payload(hdr);
                                if let Some(bin_id) = tail.get(1).map(|w| w.0 as u32)
                                    && let Some(slice) = src.read_bin_slice(bin_id, byte_len)
                                {
                                    state = mix_step(
                                        state,
                                        splitmix64(hash_bytes_state(
                                            slice,
                                            byte_len.wrapping_mul(8),
                                        )),
                                    );
                                }
                            }
                            HDR_SUB_BIN => {
                                if let Some(h) = hash_sub_bin_state(src, tail, hdr) {
                                    state = mix_step(state, splitmix64(h));
                                }
                            }
                            HDR_FLOAT => {
                                let bits = tail.get(1).map_or(0, |w| w.0);
                                state = mix_step(state, splitmix64(mix_step(HASH_TAG_FLOAT, bits)));
                            }
                            HDR_BIG_INT => {
                                let len = RawWord::header_payload(hdr);
                                let btag = if RawWord::big_int_is_negative(hdr) {
                                    HASH_TAG_NEG_BIG
                                } else {
                                    HASH_TAG_POS_BIG
                                };
                                let mut bh = mix_step(btag, len as u64);
                                if let Some(limbs) = tail.get(1..1 + len) {
                                    for &w in limbs {
                                        bh = mix_step(bh, w.0);
                                    }
                                }
                                state = mix_step(state, splitmix64(bh));
                            }
                            HDR_FLATMAP => {
                                let size = RawWord::header_payload(hdr);
                                if size == 0 {
                                    let mh = mix_step(HASH_TAG_MAP, 0);
                                    state = mix_step(state, splitmix64(mh));
                                    break;
                                }
                                if let Some(&kt_word) = tail.get(1)
                                    && let Some(keys) = src
                                        .read_tail(kt_word, TAG_TUPLE)
                                        .and_then(|kt| kt.get(1..1 + size))
                                    && let Some(vals) = tail.get(2..2 + size)
                                {
                                    map_frames.push(MapHashFrame {
                                        parent_state: state,
                                        size: size as u64,
                                        entry_sum: 0,
                                        cur_key_hash: 0,
                                    });
                                    state = 0x517C_C1B7_2722_0A95u64;
                                    stack.push(HashWork::MapEnd);
                                    for (&k, &v) in keys.iter().zip(vals.iter()) {
                                        stack.push(HashWork::MapPairEnd);
                                        stack.push(HashWork::Term(v));
                                        stack.push(HashWork::MapPairKeyDone);
                                        stack.push(HashWork::Term(k));
                                    }
                                }
                            }
                            HDR_HAMT_NODE => {
                                let size = hamt_head_size(tail).unwrap_or(0);
                                if size == 0 {
                                    let mh = mix_step(HASH_TAG_MAP, 0);
                                    state = mix_step(state, splitmix64(mh));
                                    break;
                                }
                                map_frames.push(MapHashFrame {
                                    parent_state: state,
                                    size: size as u64,
                                    entry_sum: 0,
                                    cur_key_hash: 0,
                                });
                                state = 0x517C_C1B7_2722_0A95u64;
                                stack.push(HashWork::MapEnd);
                                let mut nodes = [RawWord::nil(); HAMT_MAX_PATH + 1];
                                let mut nlen = 1usize;
                                nodes[0] = term;
                                let mut spill_nodes: Vec<RawWord> = Vec::new();
                                while nlen > 0 || !spill_nodes.is_empty() {
                                    let node = if let Some(n) = spill_nodes.pop() {
                                        n
                                    } else {
                                        nlen -= 1;
                                        nodes[nlen]
                                    };
                                    let Some(ntail) = src.read_tail(node, TAG_BOXED) else {
                                        continue;
                                    };
                                    let Some(&nhdr) = ntail.first() else {
                                        continue;
                                    };
                                    if (nhdr.0 & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
                                        continue;
                                    }
                                    let Some(children) = ntail.get(
                                        RawWord::hamt_children_offset(nhdr.0)
                                            ..RawWord::hamt_node_words(nhdr.0),
                                    ) else {
                                        continue;
                                    };
                                    for &c in children {
                                        if is_leaf(c) {
                                            if let Some(kv) =
                                                src.read_tail(c, TAG_CONS).and_then(|s| s.get(..2))
                                            {
                                                stack.push(HashWork::MapPairEnd);
                                                stack.push(HashWork::Term(kv[1]));
                                                stack.push(HashWork::MapPairKeyDone);
                                                stack.push(HashWork::Term(kv[0]));
                                            }
                                        } else if spill_nodes.is_empty() && nlen < nodes.len() {
                                            nodes[nlen] = c;
                                            nlen += 1;
                                        } else {
                                            spill_nodes.push(c);
                                        }
                                    }
                                }
                            }
                            HDR_CLOSURE => {
                                let env_len = RawWord::header_payload(hdr);
                                state = mix_step(state, HASH_TAG_CLOSURE);
                                state = mix_step(state, hdr);
                                state = mix_step(state, tail.get(1).map_or(0, |w| w.0));
                                if let Some(env_words) = tail.get(2..2 + env_len) {
                                    for &e in env_words.iter().rev() {
                                        stack.push(HashWork::Term(e));
                                    }
                                }
                            }
                            HDR_NATIVE_REC => {
                                let arity = RawWord::header_payload(hdr);
                                state = mix_step(state, HASH_TAG_NATIVE_REC);
                                state = mix_step(state, hdr);
                                state = mix_step(state, tail.get(1).map_or(0, |w| w.0));
                                if arity > 0
                                    && let Some(&kw) = tail.get(2)
                                    && let Some(ks) = src
                                        .read_tail(kw, TAG_TUPLE)
                                        .and_then(|t| t.get(1..1 + arity))
                                {
                                    for &k in ks {
                                        state = mix_step(state, k.0);
                                    }
                                }
                                if let Some(vals) = tail.get(3..3 + arity) {
                                    for &v in vals.iter().rev() {
                                        stack.push(HashWork::Term(v));
                                    }
                                }
                            }
                            HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                                state = mix_step(state, HASH_TAG_REF);
                                state = mix_step(state, hdr);
                                state = mix_step(state, tail.get(1).map_or(0, |w| w.0));
                            }
                            HDR_EXTERNAL_ID => {
                                let total = crate::region::decode_header_layout(hdr)
                                    .map_or(1, |l| l.total_words);
                                state = mix_step(state, HASH_TAG_EXT_ID);
                                state = mix_step(state, hdr);
                                if let Some(words) = tail.get(1..total) {
                                    for &w in words {
                                        state = mix_step(state, w.0);
                                    }
                                }
                            }
                            _ => {
                                state = mix_step(state, HASH_TAG_OTHER);
                                state = mix_step(state, hdr);
                                state = mix_step(state, tail.get(1).map_or(0, |w| w.0));
                            }
                        }
                        break;
                    }
                    _ => {
                        state = mix_step(state, splitmix64(term.0));
                        break;
                    }
                }
            },
        }
        current = stack.pop();
    }

    splitmix64(state)
}

// ============================================================================
// 32-Way `popcnt` `HAMT` Lookup
// ============================================================================

/// Inline lookup in a large map, resolving a key in the head node without a call.
#[inline(always)]
pub fn hamt_get<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    map: BrandWord<'turn>,
    key: BrandWord<'turn>,
) -> Option<BrandWord<'turn>> {
    let w = map.raw().0;
    if (w & TAG_MASK) != TAG_BOXED {
        return None;
    }
    let tail = read.space_slice(w).get((w >> 5) as usize..)?;
    let hdr = tail.first()?.0;
    // Verifies `TAG_HEADER`, the `HDR_HAMT_NODE` subtag and a non-collision node at once.
    if (hdr & 0xFF) != HDR_HAMT_NODE {
        return None;
    }
    let offset = RawWord::hamt_children_offset(hdr);
    let hash = dream_map_hash64(read, key.raw());
    let bit = 1u32 << (hash & HAMT_MASK);
    let bitmap = RawWord::hamt_bitmap(hdr);
    if (bitmap & bit) == 0 {
        return None;
    }
    let slot = (bitmap & (bit - 1)).count_ones() as usize;
    let entry = *tail.get(offset + slot)?;
    if (entry.0 & TAG_MASK) == TAG_CONS {
        let pair = read
            .space_slice(entry.0)
            .get((entry.0 >> 5) as usize..)?
            .get(..2)?;
        return if hamt_keys_eq(read, pair[0], key.raw()) {
            Some(BrandWord::from_raw_unchecked_brand(pair[1]))
        } else {
            None
        };
    }
    hamt_get_deeper(read, entry, key.raw(), hash, HAMT_BITS)
        .map(BrandWord::from_raw_unchecked_brand)
}

/// Exact key equality: identity for two immediates, `=:=` once either is boxed.
#[inline(always)]
fn hamt_keys_eq(read: &TurnRead<'_, '_>, a: RawWord, b: RawWord) -> bool {
    a == b || (((a.0 | b.0) & 0b110) != 0 && crate::term_cmp::term_eq_exact(read, a, b))
}

#[inline(never)]
fn hamt_get_deeper(
    read: &TurnRead<'_, '_>,
    mut node: RawWord,
    target_key: RawWord,
    hash: u64,
    mut shift: u32,
) -> Option<RawWord> {
    loop {
        if (node.0 & TAG_MASK) != TAG_BOXED {
            return None;
        }
        let tail = read.space_slice(node.0).get((node.0 >> 5) as usize..)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return None;
        }
        if RawWord::is_hamt_collision(hdr) {
            let len = RawWord::hamt_child_len(hdr);
            let pairs = tail.get(1..1 + len)?;
            for &leaf in pairs {
                if (leaf.0 & TAG_MASK) != TAG_CONS {
                    continue;
                }
                let kv = read
                    .space_slice(leaf.0)
                    .get((leaf.0 >> 5) as usize..)?
                    .get(..2)?;
                if hamt_keys_eq(read, kv[0], target_key) {
                    return Some(kv[1]);
                }
            }
            return None;
        }
        let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
        let bitmap = RawWord::hamt_bitmap(hdr);
        if (bitmap & bit) == 0 {
            return None;
        }
        let slot = (bitmap & (bit - 1)).count_ones() as usize;
        let entry = *tail.get(RawWord::hamt_children_offset(hdr) + slot)?;
        if (entry.0 & TAG_MASK) == TAG_CONS {
            let kv = read
                .space_slice(entry.0)
                .get((entry.0 >> 5) as usize..)?
                .get(..2)?;
            return if hamt_keys_eq(read, kv[0], target_key) {
                Some(kv[1])
            } else {
                None
            };
        }
        node = entry;
        shift += HAMT_BITS;
        if shift > HAMT_MAX_SHIFT {
            return None;
        }
    }
}

/// The size of a large map from its head node's words (header first).
#[inline]
pub fn hamt_head_size(head: &[RawWord]) -> Option<usize> {
    let hdr = head.first()?.0;
    if !RawWord::is_hamt_head(hdr) {
        return None;
    }
    usize::try_from(head.get(1)?.as_small()?).ok()
}

/// HAMT lookup inside a `HeapMut` (supports `Young`, `Old`, `Literal`, and `OverflowScratch`).
pub fn hamt_get_in_heap(
    heap: &HeapMut<'_>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = dream_map_hash64(heap, target_key);
    hamt_get_in_heap_with_hash(heap, map_raw, target_key, hash)
}

#[inline(always)]
pub(crate) fn hamt_keys_eq_in_heap(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
    if ((a.0 | b.0) & 0b110) == 0 {
        a == b
    } else {
        crate::compare::beam_eq_exact_in_heap(heap, a, b)
    }
}

pub fn hamt_get_in_heap_with_hash(
    heap: &HeapMut<'_>,
    mut node: RawWord,
    target_key: RawWord,
    hash: u64,
) -> Result<RawWord, HeapErr> {
    let mut shift = 0u32;
    loop {
        let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
            return Err(HeapErr::BadMap);
        };
        let Some(&hdr_w) = tail.first() else {
            return Err(HeapErr::BadMap);
        };
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return Err(HeapErr::BadMap);
        }
        if RawWord::is_hamt_collision(hdr) {
            let len = RawWord::hamt_child_len(hdr);
            let Some(pairs) = tail.get(1..1 + len) else {
                return Err(HeapErr::BadMap);
            };
            for &leaf in pairs {
                let Some(kv) = heap.object_tail(leaf, TAG_CONS).and_then(|s| s.get(..2)) else {
                    return Err(HeapErr::BadMap);
                };
                if hamt_keys_eq_in_heap(heap, kv[0], target_key) {
                    return Ok(kv[1]);
                }
            }
            return Err(HeapErr::BadKey);
        }
        let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
        let bitmap = RawWord::hamt_bitmap(hdr);
        if (bitmap & bit) == 0 {
            return Err(HeapErr::BadKey);
        }
        let slot = (bitmap & (bit - 1)).count_ones() as usize;
        let Some(&entry) = tail.get(RawWord::hamt_children_offset(hdr) + slot) else {
            return Err(HeapErr::BadMap);
        };
        if is_leaf(entry) {
            let Some(kv) = heap.object_tail(entry, TAG_CONS).and_then(|s| s.get(..2)) else {
                return Err(HeapErr::BadMap);
            };
            return if hamt_keys_eq_in_heap(heap, kv[0], target_key) {
                Ok(kv[1])
            } else {
                Err(HeapErr::BadKey)
            };
        }
        node = entry;
        shift += HAMT_BITS;
        if shift > HAMT_MAX_SHIFT {
            return Err(HeapErr::BadKey);
        }
    }
}

// ============================================================================
// 32-Way `HamtWalk` (`erts_internal:map_next/3` & `maps:keys`/`maps:values`)
// ============================================================================

/// A hash trie walked a few leaves at a time across slices: depth first, each node's children in
/// slot order (or last-first when `backward`).
///
/// The walk stores only the 5-bit slot steps from the trie's head to its next leaf (at most 14
/// levels = 70 bits, fitting in `u128`). The trie stays rooted by its caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HamtWalk {
    steps: [u8; HAMT_MAX_PATH + 1],
    depth: u8,
    backward: bool,
    done: bool,
}

const PATH_ELEM_BITS: u32 = 5;
const PATH_ELEM_MASK: u128 = (1u128 << PATH_ELEM_BITS) - 1;

impl HamtWalk {
    /// A walk from the trie's first leaf.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A walk from the trie's last leaf towards its first.
    #[must_use]
    pub fn backward() -> Self {
        Self {
            backward: true,
            ..Self::default()
        }
    }

    /// Whether every leaf has been visited.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done
    }

    fn slot(&self, len: usize, step: u8) -> Option<usize> {
        let step = usize::from(step);
        (step < len).then(|| if self.backward { len - 1 - step } else { step })
    }

    /// Resumes a walk at the 5-bit-per-level encoded path `path` in `root`.
    pub fn at_path(
        heap: &HeapMut<'_>,
        root: RawWord,
        mut path: u128,
        backward: bool,
    ) -> Result<Self, HeapErr> {
        let mut walk = Self {
            backward,
            ..Self::default()
        };
        let mut node = root;
        loop {
            let d = usize::from(walk.depth);
            let step = (path & PATH_ELEM_MASK) as u8;
            path >>= PATH_ELEM_BITS;
            let children = hamt_children(heap, node)?;
            let idx = walk.slot(children.len(), step).ok_or(HeapErr::BadMap)?;
            walk.steps[d] = step;
            let child = children[idx];
            if is_leaf(child) {
                return Ok(walk);
            }
            if d >= HAMT_MAX_PATH {
                return Err(HeapErr::BadMap);
            }
            node = child;
            walk.depth += 1;
        }
    }

    /// Encodes the walk's settled position as a compact 5-bit-per-level `u128` path.
    #[must_use]
    pub fn path(&self) -> Option<u128> {
        let mut path = 0u128;
        for (d, &step) in self.steps[..=usize::from(self.depth)].iter().enumerate() {
            if u128::from(step) > PATH_ELEM_MASK {
                return None;
            }
            path |= u128::from(step) << (PATH_ELEM_BITS * d as u32);
        }
        Some(path)
    }

    /// Visits up to `max` leaves of `root` in order.
    pub fn next_leaves(
        &mut self,
        heap: &HeapMut<'_>,
        root: RawWord,
        max: usize,
        leaf: impl FnMut(RawWord, RawWord),
    ) -> Result<usize, HeapErr> {
        self.run(heap, root, max, false, leaf)
    }

    /// Advances onto the next leaf without visiting it so [`Self::path`] names that leaf.
    pub fn settle(&mut self, heap: &HeapMut<'_>, root: RawWord) -> Result<(), HeapErr> {
        self.run(heap, root, usize::MAX, true, |_, _| {})
            .map(|_| ())
    }

    fn run(
        &mut self,
        heap: &HeapMut<'_>,
        root: RawWord,
        max: usize,
        stop_at_leaf: bool,
        mut leaf: impl FnMut(RawWord, RawWord),
    ) -> Result<usize, HeapErr> {
        if self.done {
            return Ok(0);
        }
        let mut nodes = [RawWord::nil(); HAMT_MAX_PATH + 1];
        nodes[0] = root;
        for d in 0..usize::from(self.depth) {
            let children = hamt_children(heap, nodes[d])?;
            let idx = self
                .slot(children.len(), self.steps[d])
                .ok_or(HeapErr::BadMap)?;
            nodes[d + 1] = children[idx];
        }
        let mut visited = 0;
        while visited < max {
            let d = usize::from(self.depth);
            let children = hamt_children(heap, nodes[d])?;
            let Some(idx) = self.slot(children.len(), self.steps[d]) else {
                if d == 0 {
                    self.done = true;
                    break;
                }
                self.depth -= 1;
                self.steps[d - 1] += 1;
                continue;
            };
            let child = children[idx];
            if let Some(&[k, v]) = heap.object_tail(child, TAG_CONS).and_then(|c| c.get(..2)) {
                if stop_at_leaf {
                    break;
                }
                leaf(k, v);
                visited += 1;
                self.steps[d] += 1;
            } else {
                if d >= HAMT_MAX_PATH {
                    return Err(HeapErr::BadMap);
                }
                nodes[d + 1] = child;
                self.steps[d + 1] = 0;
                self.depth += 1;
            }
        }
        Ok(visited)
    }
}

#[inline(always)]
pub(crate) fn is_leaf(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_CONS || w.as_overflow_ref().map(|(t, _)| t) == Some(TAG_CONS)
}

/// The children of `node`: slots after a head's size word, or after an inner/collision header.
pub fn hamt_children<'h>(heap: &'h HeapMut<'_>, node: RawWord) -> Result<&'h [RawWord], HeapErr> {
    let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
    let hdr = tail.first().ok_or(HeapErr::BadMap)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
        return Err(HeapErr::BadMap);
    }
    tail.get(RawWord::hamt_children_offset(hdr)..RawWord::hamt_node_words(hdr))
        .ok_or(HeapErr::BadMap)
}

/// Allocates an empty trie head (`size = 0`, no children).
pub fn alloc_empty_hamt_raw(heap: &mut HeapMut<'_>) -> RawWord {
    alloc_hamt_node(heap, RawWord::hamt_head_header(0), &[RawWord::small(0)])
}

/// Builds a 32-way trie from unique `(key, val)` pairs.
pub fn alloc_hamt_from_pairs(heap: &mut HeapMut<'_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
    crate::etf_wire::build_hamt_in_heap(heap, pairs)
}

// ============================================================================
// Zero-`Vec` Path-Copying Insert & Remove (`O(log_32 N)`)
// ============================================================================

/// Path-copying persistent insert into a 32-way trie (`O(log_32 N)` copied nodes, `0` `Vec` allocs).
pub fn hamt_insert_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = dream_map_hash64(heap, key);
    Ok(
        hamt_insert_rec(heap, root, key, val, hash, 0, None)?
            .map_or(root, |(new_root, _)| new_root),
    )
}

/// Insert entry allowing explicit `custom_hash` for deterministic collision-bucket testing.
pub fn hamt_insert_with_custom_hash_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
    custom_hash: u64,
) -> Result<RawWord, HeapErr> {
    let inserted = hamt_insert_rec(heap, root, key, val, custom_hash, 0, Some(custom_hash))?;
    Ok(inserted.map_or(root, |(new_root, _)| new_root))
}

/// Unified functional `maps:put(Key, Val, Map)`:
/// - Updates or grows `FlatMap` up to `32` keys using stack buffers (`0` `Vec` allocs).
/// - Automatically promotes **`FlatMap(32) -> HAMT(33)`** when inserting a 33rd distinct key.
/// - Path-copies 32-way `HAMT` for all maps of size `>= 33`.
pub fn map_put_raw(
    heap: &mut HeapMut<'_>,
    map: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    let Some(tail) = heap.object_tail(map, TAG_BOXED) else {
        return Err(HeapErr::BadMap);
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(HeapErr::BadMap);
    };
    let hdr = hdr_w.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HAMT_NODE => hamt_insert_raw(heap, map, key, val),
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_FLATMAP_ARITY {
                return Err(HeapErr::BadMap);
            }
            let flags = ((hdr >> 7) & 0xFF) as u8;
            let Some(map_words) = tail.get(..2 + arity) else {
                return Err(HeapErr::BadMap);
            };
            let keys_word = map_words[1];
            let mut vals_buf = [RawWord::nil(); MAX_FLATMAP_ARITY];
            vals_buf[..arity].copy_from_slice(&map_words[2..2 + arity]);

            let mut keys_buf = [RawWord::nil(); MAX_FLATMAP_ARITY];
            if arity > 0 {
                let Some(kt_tail) = heap.object_tail(keys_word, TAG_TUPLE) else {
                    return Err(HeapErr::BadMap);
                };
                let Some(&kt_hdr) = kt_tail.first() else {
                    return Err(HeapErr::BadMap);
                };
                if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                    || RawWord::header_payload(kt_hdr.0) != arity
                {
                    return Err(HeapErr::BadMap);
                }
                let Some(ks) = kt_tail.get(1..1 + arity) else {
                    return Err(HeapErr::BadMap);
                };
                keys_buf[..arity].copy_from_slice(ks);
            }

            let keys = &keys_buf[..arity];
            let existing_idx = if key.is_atom() {
                crate::flatmap::find_atom_key_fast(keys, key)
            } else if (key.0 & 0b110) == 0 {
                keys.iter().position(|&probe| probe == key)
            } else {
                keys.iter()
                    .position(|&probe| hamt_keys_eq_in_heap(heap, probe, key))
            };
            if let Some(idx) = existing_idx {
                if vals_buf[idx] == val {
                    return Ok(map);
                }
                vals_buf[idx] = val;
                return alloc_flatmap_with_descriptor_raw(
                    heap,
                    flags,
                    keys_word,
                    &vals_buf[..arity],
                );
            }

            let mut pairs = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY + 1];
            for i in 0..arity {
                pairs[i] = (keys_buf[i], vals_buf[i]);
            }
            pairs[arity] = (key, val);
            let new_len = arity + 1;
            if new_len <= MAX_FLATMAP_ARITY {
                alloc_flatmap_pairs_raw(heap, &pairs[..new_len])
            } else {
                cold_path();
                Ok(alloc_hamt_from_pairs(heap, &pairs[..new_len]))
            }
        }
        _ => Err(HeapErr::BadMap),
    }
}

/// Inserts `(key, val)` into a 32-way HAMT node with zero `Vec` allocations for bitmap nodes.
fn hamt_insert_rec(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    hash: u64,
    shift: u32,
    forced_leaf_hash: Option<u64>,
) -> Result<Option<(RawWord, bool)>, HeapErr> {
    let (hdr, size, is_collision, child_len) = {
        let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
            return Err(HeapErr::BadMap);
        };
        let Some(&hdr_w) = tail.first() else {
            return Err(HeapErr::BadMap);
        };
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return Err(HeapErr::BadMap);
        }
        let size = if RawWord::is_hamt_head(hdr) {
            let Some(size) = tail.get(1).and_then(|w| w.as_small()) else {
                return Err(HeapErr::BadMap);
            };
            Some(size)
        } else {
            None
        };
        let offset = RawWord::hamt_children_offset(hdr);
        let words = RawWord::hamt_node_words(hdr);
        if tail.len() < words || words < offset {
            return Err(HeapErr::BadMap);
        }
        (hdr, size, RawWord::is_hamt_collision(hdr), words - offset)
    };

    if is_collision {
        return hamt_insert_collision(heap, node, key, val, child_len);
    }

    // Bitmap node: copy at most 32 children onto a fixed stack buffer (`0` heap `Vec` allocs).
    let offset = usize::from(size.is_some());
    let mut buf = [RawWord::nil(); HAMT_FANOUT + 1];
    {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        let c_off = RawWord::hamt_children_offset(hdr);
        let slice = tail.get(c_off..c_off + child_len).ok_or(HeapErr::BadMap)?;
        if child_len > HAMT_FANOUT {
            return Err(HeapErr::BadMap);
        }
        buf[offset..offset + child_len].copy_from_slice(slice);
    }

    let bitmap = RawWord::hamt_bitmap(hdr);
    let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
    let slot = (bitmap & (bit - 1)).count_ones() as usize;

    let (next_bitmap, new_len, inserted) = if (bitmap & bit) == 0 {
        let leaf = heap.alloc_cons(key, val);
        buf.copy_within(offset + slot..offset + child_len, offset + slot + 1);
        buf[offset + slot] = leaf;
        (bitmap | bit, child_len + 1, true)
    } else {
        let existing = buf[offset + slot];
        let (child, inserted) = if is_leaf(existing) {
            let (old_k, old_v) = read_leaf_kv(heap, existing)?;
            if hamt_keys_eq_in_heap(heap, old_k, key) {
                if old_v == val {
                    return Ok(None);
                }
                (heap.alloc_cons(key, val), false)
            } else {
                let old_hash = forced_leaf_hash.unwrap_or_else(|| dream_map_hash64(heap, old_k));
                let sub = merge_two_leaves(
                    heap,
                    old_k,
                    old_v,
                    old_hash,
                    key,
                    val,
                    hash,
                    shift + HAMT_BITS,
                );
                (sub, true)
            }
        } else {
            let Some(changed) = hamt_insert_rec(
                heap,
                existing,
                key,
                val,
                hash,
                shift + HAMT_BITS,
                forced_leaf_hash,
            )?
            else {
                return Ok(None);
            };
            changed
        };
        buf[offset + slot] = child;
        (bitmap, child_len, inserted)
    };

    let new_node = match size {
        Some(sz) => {
            buf[0] = RawWord::small(sz + i64::from(inserted));
            alloc_hamt_node(
                heap,
                RawWord::hamt_head_header(next_bitmap),
                &buf[..1 + new_len],
            )
        }
        None => alloc_hamt_node(
            heap,
            RawWord::hamt_inner_header(next_bitmap),
            &buf[..new_len],
        ),
    };
    Ok(Some((new_node, inserted)))
}

#[cold]
#[inline(never)]
fn hamt_insert_collision(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    child_len: usize,
) -> Result<Option<(RawWord, bool)>, HeapErr> {
    let mut updated = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        tail.get(1..1 + child_len).ok_or(HeapErr::BadMap)?.to_vec()
    };
    let mut at = updated.len();
    for (i, slot) in updated.iter_mut().enumerate() {
        let (leaf_key, leaf_val) = read_leaf_kv(heap, *slot)?;
        match crate::compare::beam_cmp_in_heap(heap, key, leaf_key, true) {
            core::cmp::Ordering::Equal if leaf_val == val => return Ok(None),
            core::cmp::Ordering::Equal => {
                *slot = heap.alloc_cons(key, val);
                let hdr = RawWord::hamt_collision_header(updated.len());
                return Ok(Some((alloc_hamt_node(heap, hdr, &updated), false)));
            }
            core::cmp::Ordering::Less => {
                at = i;
                break;
            }
            core::cmp::Ordering::Greater => {}
        }
    }
    updated.insert(at, heap.alloc_cons(key, val));
    let hdr = RawWord::hamt_collision_header(updated.len());
    Ok(Some((alloc_hamt_node(heap, hdr, &updated), true)))
}

/// Path-copying persistent update of an existing key in a 32-way trie (`O(log_32 N)` copied
/// nodes, `0` `Vec` allocs on bitmap nodes):
/// - Returns `Ok(None)` with zero allocations when `key` is absent.
/// - Returns `Ok(Some(root))` with zero allocations when the existing value word already equals
///   `val` (preserving OTP's identical-value map sharing while keeping `0` vs `0.0` distinct).
/// - Otherwise path-copies only the `O(log_32 N)` spine keeping the head `size` unchanged.
pub fn hamt_update_existing_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = dream_map_hash64(heap, key);
    match hamt_update_existing_rec(heap, root, key, val, hash, 0)? {
        UpdateExisting::Absent => Ok(None),
        UpdateExisting::Unchanged => Ok(Some(root)),
        UpdateExisting::Replaced(new_root) => Ok(Some(new_root)),
    }
}

enum UpdateExisting {
    Absent,
    Unchanged,
    Replaced(RawWord),
}

fn hamt_update_existing_rec(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    hash: u64,
    shift: u32,
) -> Result<UpdateExisting, HeapErr> {
    let (hdr, size, is_collision, child_len) = {
        let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
            return Err(HeapErr::BadMap);
        };
        let Some(&hdr_w) = tail.first() else {
            return Err(HeapErr::BadMap);
        };
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return Err(HeapErr::BadMap);
        }
        let size = if RawWord::is_hamt_head(hdr) {
            let Some(size) = tail.get(1).and_then(|w| w.as_small()) else {
                return Err(HeapErr::BadMap);
            };
            Some(size)
        } else {
            None
        };
        let offset = RawWord::hamt_children_offset(hdr);
        let words = RawWord::hamt_node_words(hdr);
        if tail.len() < words || words < offset {
            return Err(HeapErr::BadMap);
        }
        (hdr, size, RawWord::is_hamt_collision(hdr), words - offset)
    };

    if is_collision {
        return hamt_update_existing_collision(heap, node, key, val, child_len);
    }

    let bitmap = RawWord::hamt_bitmap(hdr);
    let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
    if (bitmap & bit) == 0 {
        return Ok(UpdateExisting::Absent);
    }
    let slot = (bitmap & (bit - 1)).count_ones() as usize;
    if child_len > HAMT_FANOUT || slot >= child_len {
        return Err(HeapErr::BadMap);
    }

    let c_off = RawWord::hamt_children_offset(hdr);
    let existing = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        *tail.get(c_off + slot).ok_or(HeapErr::BadMap)?
    };

    let new_child = if is_leaf(existing) {
        let (old_k, old_v) = read_leaf_kv(heap, existing)?;
        if !hamt_keys_eq_in_heap(heap, old_k, key) {
            return Ok(UpdateExisting::Absent);
        }
        if old_v == val {
            return Ok(UpdateExisting::Unchanged);
        }
        heap.alloc_cons(key, val)
    } else {
        match hamt_update_existing_rec(heap, existing, key, val, hash, shift + HAMT_BITS)? {
            UpdateExisting::Absent => return Ok(UpdateExisting::Absent),
            UpdateExisting::Unchanged => return Ok(UpdateExisting::Unchanged),
            UpdateExisting::Replaced(child) => child,
        }
    };

    let offset = usize::from(size.is_some());
    let mut buf = [RawWord::nil(); HAMT_FANOUT + 1];
    {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        let slice = tail.get(c_off..c_off + child_len).ok_or(HeapErr::BadMap)?;
        buf[offset..offset + child_len].copy_from_slice(slice);
    }
    buf[offset + slot] = new_child;

    let new_node = match size {
        Some(sz) => {
            buf[0] = RawWord::small(sz);
            alloc_hamt_node(
                heap,
                RawWord::hamt_head_header(bitmap),
                &buf[..1 + child_len],
            )
        }
        None => alloc_hamt_node(heap, RawWord::hamt_inner_header(bitmap), &buf[..child_len]),
    };
    Ok(UpdateExisting::Replaced(new_node))
}

#[cold]
#[inline(never)]
fn hamt_update_existing_collision(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    child_len: usize,
) -> Result<UpdateExisting, HeapErr> {
    let mut found = None;
    for i in 0..child_len {
        let leaf = {
            let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
            *tail.get(1 + i).ok_or(HeapErr::BadMap)?
        };
        let (leaf_key, leaf_val) = read_leaf_kv(heap, leaf)?;
        if hamt_keys_eq_in_heap(heap, leaf_key, key) {
            if leaf_val == val {
                return Ok(UpdateExisting::Unchanged);
            }
            found = Some(i);
            break;
        }
    }
    let Some(at) = found else {
        return Ok(UpdateExisting::Absent);
    };
    let mut updated = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        tail.get(1..1 + child_len).ok_or(HeapErr::BadMap)?.to_vec()
    };
    updated[at] = heap.alloc_cons(key, val);
    let hdr = RawWord::hamt_collision_header(updated.len());
    Ok(UpdateExisting::Replaced(alloc_hamt_node(
        heap, hdr, &updated,
    )))
}

/// Path-copying persistent removal from a 32-way trie whose size stays above 32 (`O(log_32 N)`
/// copied nodes, `0` `Vec` allocs on bitmap nodes); `None` when `key` is absent.
pub fn hamt_remove_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = dream_map_hash64(heap, key);
    Ok(match hamt_remove_rec(heap, root, key, hash, 0)? {
        Removal::Absent => None,
        Removal::Replaced(_, node) => Some(node),
        Removal::Emptied(_) => return Err(HeapErr::BadMap),
    })
}

/// Path-copying persistent `maps:take/2` on a 32-way trie returning `(removed_val, new_map)`, or
/// `None` when `key` is absent:
/// - When `size > 33`, removes in a single `O(log_32 N)` path-copying pass (`0` `Vec` allocs).
/// - When `size <= 33` (shrinking `33 -> 32`), demotes directly into a sorted `FlatMap` using a
///   stack `[(RawWord, RawWord); 32]` buffer (`0` `Vec` allocs).
pub fn hamt_take_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<(RawWord, RawWord)>, HeapErr> {
    hamt_take_with_atoms_raw(heap, None, root, key)
}

/// [`hamt_take_raw`] with an optional [`dreamvm_core_word::AtomTable`] for canonical mixed-key
/// `FlatMap` ordering when a `33`-entry trie demotes to `32` keys.
pub fn hamt_take_with_atoms_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&dreamvm_core_word::AtomTable>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<(RawWord, RawWord)>, HeapErr> {
    let size = {
        let tail = heap.object_tail(root, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        hamt_head_size(tail).ok_or(HeapErr::BadMap)?
    };
    let hash = dream_map_hash64(heap, key);
    if size > MAX_FLATMAP_ARITY + 1 {
        return Ok(match hamt_remove_rec(heap, root, key, hash, 0)? {
            Removal::Absent => None,
            Removal::Replaced(val, new_root) => Some((val, new_root)),
            Removal::Emptied(_) => return Err(HeapErr::BadMap),
        });
    }
    let removed_val = match hamt_get_in_heap_with_hash(heap, root, key, hash) {
        Ok(v) => v,
        Err(HeapErr::BadKey) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut walk = HamtWalk::new();
    let mut pairs = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
    let mut n = 0usize;
    let mut overflow = false;
    walk.next_leaves(heap, root, usize::MAX, |k, v| {
        if !hamt_keys_eq_in_heap(heap, k, key) {
            if n < MAX_FLATMAP_ARITY {
                pairs[n] = (k, v);
                n += 1;
            } else {
                overflow = true;
            }
        }
    })?;
    if overflow {
        return Err(HeapErr::BadMap);
    }
    let flat = crate::flatmap::alloc_flatmap_pairs_with_atoms_raw(heap, atoms, &pairs[..n])?;
    Ok(Some((removed_val, flat)))
}

enum Removal {
    Absent,
    Emptied(RawWord),
    Replaced(RawWord, RawWord),
}

fn hamt_remove_rec(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    hash: u64,
    shift: u32,
) -> Result<Removal, HeapErr> {
    let (hdr, size, is_collision, child_len) = {
        let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
            return Err(HeapErr::BadMap);
        };
        let Some(&hdr_w) = tail.first() else {
            return Err(HeapErr::BadMap);
        };
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return Err(HeapErr::BadMap);
        }
        let size = if RawWord::is_hamt_head(hdr) {
            let Some(size) = tail.get(1).and_then(|w| w.as_small()) else {
                return Err(HeapErr::BadMap);
            };
            Some(size)
        } else {
            None
        };
        let offset = RawWord::hamt_children_offset(hdr);
        let words = RawWord::hamt_node_words(hdr);
        if tail.len() < words || words < offset {
            return Err(HeapErr::BadMap);
        }
        (hdr, size, RawWord::is_hamt_collision(hdr), words - offset)
    };

    if is_collision {
        let mut children = {
            let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
            tail.get(1..1 + child_len).ok_or(HeapErr::BadMap)?.to_vec()
        };
        let mut found = None;
        for (i, &leaf) in children.iter().enumerate() {
            let (leaf_k, leaf_v) = read_leaf_kv(heap, leaf)?;
            if hamt_keys_eq_in_heap(heap, leaf_k, key) {
                found = Some((i, leaf_v));
                break;
            }
        }
        let Some((at, removed_val)) = found else {
            return Ok(Removal::Absent);
        };
        children.remove(at);
        return Ok(Removal::Replaced(
            removed_val,
            if let [leaf] = children[..] {
                leaf
            } else {
                alloc_hamt_node(
                    heap,
                    RawWord::hamt_collision_header(children.len()),
                    &children,
                )
            },
        ));
    }

    let mut bitmap = RawWord::hamt_bitmap(hdr);
    let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
    if (bitmap & bit) == 0 {
        return Ok(Removal::Absent);
    }
    let slot = (bitmap & (bit - 1)).count_ones() as usize;

    let offset = usize::from(size.is_some());
    let mut buf = [RawWord::nil(); HAMT_FANOUT + 1];
    {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        let c_off = RawWord::hamt_children_offset(hdr);
        let slice = tail.get(c_off..c_off + child_len).ok_or(HeapErr::BadMap)?;
        if child_len > HAMT_FANOUT || slot >= child_len {
            return Err(HeapErr::BadMap);
        }
        buf[offset..offset + child_len].copy_from_slice(slice);
    }

    let existing = buf[offset + slot];
    let child = if is_leaf(existing) {
        let (old_k, old_v) = read_leaf_kv(heap, existing)?;
        if !hamt_keys_eq_in_heap(heap, old_k, key) {
            return Ok(Removal::Absent);
        }
        Removal::Emptied(old_v)
    } else {
        hamt_remove_rec(heap, existing, key, hash, shift + HAMT_BITS)?
    };

    let mut new_len = child_len;
    let removed_val = match child {
        Removal::Absent => return Ok(Removal::Absent),
        Removal::Emptied(v) => {
            buf.copy_within(offset + slot + 1..offset + child_len, offset + slot);
            new_len -= 1;
            bitmap &= !bit;
            v
        }
        Removal::Replaced(v, c) => {
            buf[offset + slot] = c;
            v
        }
    };

    Ok(match size {
        Some(sz) => {
            buf[0] = RawWord::small(sz - 1);
            Removal::Replaced(
                removed_val,
                alloc_hamt_node(heap, RawWord::hamt_head_header(bitmap), &buf[..1 + new_len]),
            )
        }
        None => match new_len {
            0 => Removal::Emptied(removed_val),
            1 if is_leaf(buf[0]) => Removal::Replaced(removed_val, buf[0]),
            _ => Removal::Replaced(
                removed_val,
                alloc_hamt_node(heap, RawWord::hamt_inner_header(bitmap), &buf[..new_len]),
            ),
        },
    })
}

/// The subtrie holding two leaves whose hashes agree below `shift`, using a fixed stack chain
/// buffer (`0` `Vec` allocs).
#[allow(clippy::too_many_arguments)]
fn merge_two_leaves(
    heap: &mut HeapMut<'_>,
    k1: RawWord,
    v1: RawWord,
    h1: u64,
    k2: RawWord,
    v2: RawWord,
    h2: u64,
    mut shift: u32,
) -> RawWord {
    let mut chain = [0u32; HAMT_MAX_LEVEL];
    let mut chain_len = 0usize;
    while shift < HAMT_MAX_SHIFT
        && (h1.unbounded_shr(shift) & HAMT_MASK) == (h2.unbounded_shr(shift) & HAMT_MASK)
    {
        chain[chain_len] = 1u32 << (h1.unbounded_shr(shift) & HAMT_MASK);
        chain_len += 1;
        shift += HAMT_BITS;
    }
    let l1 = heap.alloc_cons(k1, v1);
    let l2 = heap.alloc_cons(k2, v2);
    let mut node = if shift >= HAMT_MAX_SHIFT {
        let pair = if crate::compare::beam_cmp_in_heap(heap, k2, k1, true).is_lt() {
            [l2, l1]
        } else {
            [l1, l2]
        };
        alloc_hamt_node(heap, RawWord::hamt_collision_header(2), &pair)
    } else {
        let idx1 = h1.unbounded_shr(shift) & HAMT_MASK;
        let idx2 = h2.unbounded_shr(shift) & HAMT_MASK;
        let bitmap = (1u32 << idx1) | (1u32 << idx2);
        let pair = if idx1 < idx2 { [l1, l2] } else { [l2, l1] };
        alloc_hamt_node(heap, RawWord::hamt_inner_header(bitmap), &pair)
    };
    for &bit in chain[..chain_len].iter().rev() {
        node = alloc_hamt_node(heap, RawWord::hamt_inner_header(bit), &[node]);
    }
    node
}

pub(crate) fn read_leaf_kv(
    heap: &HeapMut<'_>,
    leaf: RawWord,
) -> Result<(RawWord, RawWord), HeapErr> {
    let Some(pair) = heap.object_tail(leaf, TAG_CONS).and_then(|s| s.get(..2)) else {
        return Err(HeapErr::BadMap);
    };
    Ok((pair[0], pair[1]))
}

/// Allocates a trie node: its header, then its words (a head's size word, then children).
pub(crate) fn alloc_hamt_node(heap: &mut HeapMut<'_>, hdr: RawWord, words: &[RawWord]) -> RawWord {
    let any_overflow = words.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 1 + words.len();
    let top = heap.young_top;
    if !any_overflow && let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..total)) {
        dst[0] = hdr;
        dst[1..].copy_from_slice(words);
        heap.young_top = top + total;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_hamt_node(hdr, words)
}

// ============================================================================
// Sliced 32-Way Bulk Builder (`HamtBulk`) & Structural Merge (`HamtMerge`)
// ============================================================================

#[derive(Clone, Copy)]
struct BulkEntry {
    hash: u64,
    pair: u32,
}

enum BulkTask {
    Build {
        shift: u32,
        start: usize,
        end: usize,
    },
    Assemble {
        head_size: Option<usize>,
        bitmap: u32,
        children: usize,
    },
}

#[derive(Default)]
struct HashIsKey(u64);

impl Hasher for HashIsKey {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 << 8) | u64::from(b);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

const NO_ENTRY: u32 = u32::MAX;

/// Resumable 32-way bulk HAMT builder for sliced `maps:from_list/1` and `maps:from_keys/2`.
#[derive(Default)]
pub struct HamtBulk {
    entries: Vec<BulkEntry>,
    by_hash: HashMap<u64, u32, BuildHasherDefault<HashIsKey>>,
    same_hash: Vec<u32>,
    tasks: Vec<BulkTask>,
    started: bool,
    leaves: u64,
}

impl HamtBulk {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn leaves_built(&self) -> u64 {
        self.leaves
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds `k => v` to the rooted pair vector at `roots[base..]`, deduplicating equal keys.
    pub fn add(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut ProcWordVec,
        base: usize,
        k: RawWord,
        v: RawWord,
    ) -> Result<(), HeapErr> {
        let hash = dream_map_hash64(heap, k);
        let mut at = self.by_hash.get(&hash).copied().unwrap_or(NO_ENTRY);
        let first = at;
        while at != NO_ENTRY {
            let pair = base + 2 * self.entries[at as usize].pair as usize;
            if hamt_keys_eq_in_heap(heap, roots[pair], k) {
                roots[pair + 1] = v;
                return Ok(());
            }
            at = self.same_hash[at as usize];
        }
        let index = u32::try_from(self.entries.len()).map_err(|_| HeapErr::BadMap)?;
        let pair = u32::try_from((roots.len() - base) / 2).map_err(|_| HeapErr::BadMap)?;
        roots.push(k);
        roots.push(v);
        self.entries.push(BulkEntry { hash, pair });
        self.same_hash.push(first);
        self.by_hash.insert(hash, index);
        Ok(())
    }

    /// The distinct pairs collected, in first-seen order.
    pub fn pairs<'r>(
        &self,
        roots: &'r [RawWord],
        base: usize,
    ) -> impl Iterator<Item = (RawWord, RawWord)> + 'r {
        let pairs: Vec<usize> = self.entries.iter().map(|e| e.pair as usize).collect();
        pairs
            .into_iter()
            .map(move |p| (roots[base + 2 * p], roots[base + 2 * p + 1]))
    }

    /// Builds the 32-way trie bottom-up in bounded slices of `units` work.
    pub fn build(
        &mut self,
        heap: &mut HeapMut<'_>,
        roots: &mut ProcWordVec,
        base: usize,
        units: u64,
    ) -> Result<Option<RawWord>, HeapErr> {
        if !self.started {
            self.started = true;
            self.by_hash = HashMap::default();
            self.same_hash = Vec::new();
            self.tasks.push(BulkTask::Build {
                shift: 0,
                start: 0,
                end: self.entries.len(),
            });
        }
        let results = base + 2 * self.entries.len();
        let mut spent = 0u64;
        let mut node_buf = [RawWord::nil(); HAMT_FANOUT + 1];
        while let Some(task) = self.tasks.pop() {
            if spent >= units {
                self.tasks.push(task);
                return Ok(None);
            }
            match task {
                BulkTask::Assemble {
                    head_size,
                    bitmap,
                    children,
                } => {
                    let split = roots.len() - children;
                    let (hdr, len) = match head_size {
                        Some(size) => {
                            node_buf[0] = RawWord::small(size as i64);
                            node_buf[1..1 + children].copy_from_slice(&roots[split..]);
                            (RawWord::hamt_head_header(bitmap), 1 + children)
                        }
                        None => {
                            node_buf[..children].copy_from_slice(&roots[split..]);
                            (RawWord::hamt_inner_header(bitmap), children)
                        }
                    };
                    roots.truncate(split);
                    roots.push(alloc_hamt_node(heap, hdr, &node_buf[..len]));
                    spent += 1;
                }
                BulkTask::Build { shift, start, end } => {
                    spent += (end - start) as u64;
                    if shift > 0 && start + 1 == end {
                        let leaf = self.leaf(heap, roots, base, start);
                        roots.push(leaf);
                    } else if shift >= HAMT_MAX_SHIFT {
                        let mut leaves = Vec::with_capacity(end - start);
                        for i in start..end {
                            leaves.push(self.leaf(heap, roots, base, i));
                        }
                        leaves.sort_by(|&a, &b| {
                            let ka = heap.object_tail(a, TAG_CONS).map(|c| c[0]);
                            let kb = heap.object_tail(b, TAG_CONS).map(|c| c[0]);
                            match (ka, kb) {
                                (Some(ka), Some(kb)) => {
                                    crate::compare::beam_cmp_in_heap(heap, ka, kb, true)
                                }
                                _ => core::cmp::Ordering::Equal,
                            }
                        });
                        let hdr = RawWord::hamt_collision_header(leaves.len());
                        roots.push(alloc_hamt_node(heap, hdr, &leaves));
                    } else {
                        self.split(shift, start, end);
                    }
                }
            }
        }
        debug_assert_eq!(roots.len(), results + 1);
        Ok(roots.pop())
    }

    fn split(&mut self, shift: u32, start: usize, end: usize) {
        let bucket = |e: &BulkEntry| (e.hash.unbounded_shr(shift) & HAMT_MASK) as usize;
        let mut counts = [0usize; HAMT_FANOUT];
        for e in &self.entries[start..end] {
            counts[bucket(e)] += 1;
        }
        let mut offsets = [0usize; HAMT_FANOUT];
        let mut acc = 0usize;
        for (o, &c) in offsets.iter_mut().zip(counts.iter()) {
            *o = acc;
            acc += c;
        }
        let mut sorted = vec![BulkEntry { hash: 0, pair: 0 }; end - start];
        let mut next = offsets;
        for e in &self.entries[start..end] {
            let b = bucket(e);
            sorted[next[b]] = *e;
            next[b] += 1;
        }
        self.entries[start..end].copy_from_slice(&sorted);
        let mut bitmap = 0u32;
        let mut runs = [(0usize, 0usize); HAMT_FANOUT];
        let mut run_len = 0usize;
        for b in 0..HAMT_FANOUT {
            if counts[b] > 0 {
                bitmap |= 1u32 << b;
                runs[run_len] = (start + offsets[b], start + offsets[b] + counts[b]);
                run_len += 1;
            }
        }
        self.tasks.push(BulkTask::Assemble {
            head_size: (shift == 0).then_some(end - start),
            bitmap,
            children: run_len,
        });
        for &(rs, re) in runs[..run_len].iter().rev() {
            self.tasks.push(BulkTask::Build {
                shift: shift + HAMT_BITS,
                start: rs,
                end: re,
            });
        }
    }

    fn leaf(
        &mut self,
        heap: &mut HeapMut<'_>,
        roots: &ProcWordVec,
        base: usize,
        i: usize,
    ) -> RawWord {
        self.leaves += 1;
        let p = base + 2 * self.entries[i].pair as usize;
        heap.alloc_cons(roots[p], roots[p + 1])
    }
}

#[derive(Clone, Copy)]
struct MergeSide {
    word: RawWord,
    leaf: bool,
    pos: usize,
    coll: usize,
}

impl MergeSide {
    fn new(word: RawWord) -> Self {
        Self {
            word,
            leaf: false,
            pos: 0,
            coll: 0,
        }
    }

    fn next(&self, heap: &HeapMut<'_>) -> Result<RawWord, HeapErr> {
        if self.leaf {
            return Ok(self.word);
        }
        hamt_children(heap, self.word)?
            .get(self.pos)
            .copied()
            .ok_or(HeapErr::BadMap)
    }

    fn collision_leaves(&self, heap: &HeapMut<'_>) -> Result<Vec<RawWord>, HeapErr> {
        if self.leaf {
            Ok(vec![self.word])
        } else {
            Ok(hamt_children(heap, self.word)?.to_vec())
        }
    }
}

struct MergeFrame {
    a: MergeSide,
    b: MergeSide,
    abm: u32,
    bbm: u32,
    rbm: u32,
    mix: u8,
    built: Vec<RawWord>,
}

impl MergeFrame {
    fn new(a: RawWord, b: RawWord) -> Self {
        Self {
            a: MergeSide::new(a),
            b: MergeSide::new(b),
            abm: 0,
            bbm: 0,
            rbm: 0,
            mix: 0,
            built: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MergePhase {
    Recurse,
    Resume,
}

/// Outcome of one sliced structural merge step.
pub enum MergeSlice {
    Done(RawWord),
    Paused,
}

/// Resumable structural 32-way HAMT merge (`maps:merge(A, B)` where `B` wins on shared keys).
pub struct HamtMerge {
    frames: Vec<MergeFrame>,
    phase: MergePhase,
    size: i64,
}

impl HamtMerge {
    #[must_use]
    pub fn new(a: RawWord, b: RawWord, size_a: usize, size_b: usize) -> Self {
        Self {
            frames: vec![MergeFrame::new(a, b)],
            phase: MergePhase::Recurse,
            size: (size_a + size_b) as i64,
        }
    }

    /// Heap words held across slices so GC relocates them cleanly.
    pub fn words(&self) -> impl Iterator<Item = RawWord> + '_ {
        self.frames.iter().flat_map(|f| {
            [f.a.word, f.b.word]
                .into_iter()
                .chain(f.built.iter().copied())
        })
    }

    /// Writes back relocated words in [`Self::words`] order.
    pub fn set_words(&mut self, mut words: &[RawWord]) {
        for f in &mut self.frames {
            let (head, rest) = words.split_at(2 + f.built.len());
            f.a.word = head[0];
            f.b.word = head[1];
            f.built.copy_from_slice(&head[2..]);
            words = rest;
        }
    }

    /// Runs up to `iterations` structural merge steps.
    pub fn run(
        &mut self,
        heap: &mut HeapMut<'_>,
        iterations: u64,
    ) -> Result<(MergeSlice, u64), HeapErr> {
        let mut left = iterations;
        let mut res: Option<RawWord> = None;
        if self.phase == MergePhase::Recurse {
            res = self.classify(heap)?;
        }
        let mut resume = self.phase == MergePhase::Resume;
        loop {
            if !resume {
                let lvl = self.frames.len() - 1;
                if let Some(r) = res.take() {
                    if lvl == 0 {
                        return Ok((MergeSlice::Done(r), iterations - left));
                    }
                    let child = self.frames.pop().ok_or(HeapErr::BadMap)?;
                    let parent = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
                    parent.built.push(r);
                    parent.mix |= child.mix;
                    if parent.rbm != 0 {
                        parent.a.pos += 1;
                        parent.b.pos += 1;
                    }
                } else if lvl < HAMT_MAX_LEVEL {
                    let top = self.top()?;
                    top.built.clear();
                    top.rbm = top.abm | top.bbm;
                } else {
                    res = Some(self.merge_collision(heap)?);
                    self.top()?.mix = 3;
                    continue;
                }
                if left <= 1 {
                    self.phase = MergePhase::Resume;
                    return Ok((MergeSlice::Paused, iterations));
                }
                left -= 1;
            }
            resume = false;
            let top = self.top()?;
            let mut clash = None;
            while top.rbm != 0 {
                let bit = top.rbm & top.rbm.wrapping_neg();
                top.rbm ^= bit;
                if top.abm & bit != 0 {
                    if top.bbm & bit != 0 {
                        clash = Some(MergeFrame::new(top.a.next(heap)?, top.b.next(heap)?));
                        break;
                    }
                    top.built.push(top.a.next(heap)?);
                    top.a.pos += 1;
                    top.mix |= 1;
                } else {
                    top.built.push(top.b.next(heap)?);
                    top.b.pos += 1;
                    top.mix |= 2;
                }
            }
            if let Some(frame) = clash {
                self.frames.push(frame);
                res = self.classify(heap)?;
                continue;
            }
            res = Some(self.finish_node(heap)?);
        }
    }

    fn top(&mut self) -> Result<&mut MergeFrame, HeapErr> {
        self.frames.last_mut().ok_or(HeapErr::BadMap)
    }

    fn classify(&mut self, heap: &HeapMut<'_>) -> Result<Option<RawWord>, HeapErr> {
        let lvl = self.frames.len() - 1;
        let mut size = self.size;
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        let (a, b) = (top.a.word, top.b.word);
        let res = if a == b {
            size -= if is_leaf(b) {
                1
            } else {
                subtree_size(heap, b)? as i64
            };
            Some(a)
        } else {
            let a_leaf = is_leaf(a);
            if a_leaf && is_leaf(b) {
                let (ka, _) = read_leaf_kv(heap, a)?;
                let (kb, _) = read_leaf_kv(heap, b)?;
                if hamt_keys_eq_in_heap(heap, ka, kb) {
                    size -= 1;
                    top.mix = 2;
                    self.size = size;
                    return Ok(Some(b));
                }
            }
            classify_side(heap, &mut top.a, &mut top.abm, lvl)?;
            classify_side(heap, &mut top.b, &mut top.bbm, lvl)?;
            None
        };
        self.size = size;
        Ok(res)
    }

    fn merge_collision(&mut self, heap: &mut HeapMut<'_>) -> Result<RawWord, HeapErr> {
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        let la = top.a.collision_leaves(heap)?;
        let lb = top.b.collision_leaves(heap)?;
        let (mut ia, mut ib) = (0, 0);
        let mut merged = Vec::with_capacity(la.len() + lb.len());
        while ia < la.len() && ib < lb.len() {
            let (ka, _) = read_leaf_kv(heap, la[ia])?;
            let (kb, _) = read_leaf_kv(heap, lb[ib])?;
            let cmp = crate::compare::beam_cmp_in_heap(heap, ka, kb, true);
            if cmp.is_lt() {
                merged.push(la[ia]);
                ia += 1;
            } else {
                merged.push(lb[ib]);
                ib += 1;
                if cmp.is_eq() {
                    ia += 1;
                    self.size -= 1;
                }
            }
        }
        merged.extend_from_slice(&la[ia..]);
        merged.extend_from_slice(&lb[ib..]);
        top.a.coll = 0;
        top.b.coll = 0;
        let hdr = RawWord::hamt_collision_header(merged.len());
        Ok(alloc_hamt_node(heap, hdr, &merged))
    }

    fn finish_node(&mut self, heap: &mut HeapMut<'_>) -> Result<RawWord, HeapErr> {
        let lvl = self.frames.len() - 1;
        let size = self.size;
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        Ok(match top.mix {
            0 | 1 => top.a.word,
            2 => top.b.word,
            _ => {
                let bitmap = top.abm | top.bbm;
                if lvl == 0 {
                    let mut buf = [RawWord::nil(); HAMT_FANOUT + 1];
                    let n = top.built.len();
                    buf[0] = RawWord::small(size);
                    buf[1..1 + n].copy_from_slice(&top.built);
                    alloc_hamt_node(heap, RawWord::hamt_head_header(bitmap), &buf[..1 + n])
                } else {
                    alloc_hamt_node(heap, RawWord::hamt_inner_header(bitmap), &top.built)
                }
            }
        })
    }
}

fn classify_side(
    heap: &HeapMut<'_>,
    side: &mut MergeSide,
    bitmap: &mut u32,
    lvl: usize,
) -> Result<(), HeapErr> {
    if is_leaf(side.word) {
        side.leaf = true;
        if lvl < HAMT_MAX_LEVEL {
            let (key, _) = read_leaf_kv(heap, side.word)?;
            let hash = dream_map_hash64(heap, key);
            *bitmap = 1u32 << ((hash.unbounded_shr((HAMT_BITS as usize * lvl) as u32)) & HAMT_MASK);
        } else {
            side.coll = 1;
        }
        return Ok(());
    }
    let tail = heap
        .object_tail(side.word, TAG_BOXED)
        .ok_or(HeapErr::BadMap)?;
    let hdr = tail.first().ok_or(HeapErr::BadMap)?.0;
    side.pos = 0;
    if RawWord::is_hamt_collision(hdr) {
        side.coll = RawWord::hamt_child_len(hdr);
    } else {
        *bitmap = RawWord::hamt_bitmap(hdr);
    }
    Ok(())
}

fn subtree_size(heap: &HeapMut<'_>, node: RawWord) -> Result<usize, HeapErr> {
    let mut size = 0;
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        for &child in hamt_children(heap, cur)? {
            if is_leaf(child) {
                size += 1;
            } else {
                stack.push(child);
            }
        }
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{alloc_binary_raw, alloc_sub_bin_raw};
    use crate::flatmap::flatmap_or_hamt_get_in_heap;
    use crate::region::RegionOwner;

    fn same_trie(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
        if is_leaf(a) || is_leaf(b) {
            return is_leaf(a)
                && is_leaf(b)
                && read_leaf_kv(heap, a).ok() == read_leaf_kv(heap, b).ok();
        }
        let (Some(ta), Some(tb)) = (
            heap.object_tail(a, TAG_BOXED),
            heap.object_tail(b, TAG_BOXED),
        ) else {
            return false;
        };
        let hdr = ta[0].0;
        if hdr != tb[0].0 {
            return false;
        }
        let offset = RawWord::hamt_children_offset(hdr);
        let words = RawWord::hamt_node_words(hdr);
        let (ca, cb) = (ta[offset..words].to_vec(), tb[offset..words].to_vec());
        ta[1..offset] == tb[1..offset] && ca.iter().zip(&cb).all(|(&x, &y)| same_trie(heap, x, y))
    }

    fn trie_of(heap: &mut HeapMut<'_>, keys: impl Iterator<Item = i64>) -> RawWord {
        let mut trie = alloc_empty_hamt_raw(heap);
        for k in keys {
            trie = hamt_insert_raw(heap, trie, RawWord::small(k), RawWord::small(-k)).unwrap();
        }
        trie
    }

    #[test]
    fn binary_hashes_match_across_heap_bin_refc_bin_and_sub_bin() {
        let mut owner = RegionOwner::with_capacity(4096, 512);
        owner
            .with_heap_mut(|heap| {
                // Create a >64B RefcBin and slice a 13-byte window out of it; must match a 13-byte
                // HeapBin and `binary_key_hash(&[..])` bit-for-bit!
                let mut big = Vec::with_capacity(120);
                for i in 0..120u8 {
                    big.push(i.wrapping_mul(7).wrapping_add(3));
                }
                let refc = alloc_binary_raw(heap, &big);
                let sub = alloc_sub_bin_raw(heap, 0, 0, refc, 17, 13).unwrap();
                let slice = &big[17..30];
                let hbin = alloc_binary_raw(heap, slice);

                let h_slice = binary_key_hash(slice);
                let h_heap = dream_map_hash64(heap, hbin);
                let h_sub = dream_map_hash64(heap, sub);
                assert_eq!(h_slice, h_heap);
                assert_eq!(h_slice, h_sub);

                // Also verify `-0.0` vs `+0.0` hash distinctly.
                let pos0 = heap.alloc_float(0.0);
                let neg0 = heap.alloc_float(-0.0);
                assert_ne!(dream_map_hash64(heap, pos0), dream_map_hash64(heap, neg0));
            })
            .unwrap();
    }

    #[test]
    fn removal_leaves_the_trie_built_without_the_key() {
        let mut owner = RegionOwner::with_capacity(1 << 20, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                let keys = 1..=300i64;
                let full = trie_of(heap, keys.clone());
                assert_eq!(
                    hamt_remove_raw(heap, full, RawWord::small(301)).unwrap(),
                    None
                );
                for gone in [1, 2, 17, 64, 150, 299, 300] {
                    let removed = hamt_remove_raw(heap, full, RawWord::small(gone))
                        .unwrap()
                        .expect("present key");
                    let rebuilt = trie_of(heap, keys.clone().filter(|&k| k != gone));
                    assert!(same_trie(heap, removed, rebuilt), "removing {gone}");
                }
                let mut trie = full;
                for k in 34..=300 {
                    trie = hamt_remove_raw(heap, trie, RawWord::small(k))
                        .unwrap()
                        .unwrap();
                }
                let rebuilt = trie_of(heap, 1..=33);
                assert!(same_trie(heap, trie, rebuilt));
            })
            .unwrap();
    }

    #[test]
    fn flatmap_32_promotes_seamlessly_to_hamt_33_and_survives_minor_gc() {
        let mut owner = RegionOwner::with_capacity(256, 512);
        let (mut map_root, ov0) = owner
            .with_heap_mut(|heap| alloc_flatmap_pairs_raw(heap, &[]).unwrap())
            .unwrap();
        if let Some(ov) = ov0 {
            owner.collect_minor(core::slice::from_mut(&mut map_root), Some(&ov));
        }

        for i in 1..=200i64 {
            let (next, ov) = owner
                .with_heap_mut(|heap| {
                    map_put_raw(
                        heap,
                        map_root,
                        RawWord::atom(i as u32),
                        RawWord::small(i * 10),
                    )
                    .unwrap()
                })
                .unwrap();
            map_root = next;
            if ov.is_some() || i == 32 || i == 33 || i % 40 == 0 {
                owner.collect_minor(core::slice::from_mut(&mut map_root), ov.as_ref());
            }
            if i == 32 {
                owner
                    .with_turn_read(map_root, |read, m| {
                        let hdr = read.space_slice(m.raw().0)[m.raw().ptr_index()].0;
                        assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_FLATMAP);
                    })
                    .unwrap();
            } else if i == 33 {
                owner
                    .with_turn_read(map_root, |read, m| {
                        let hdr = read.space_slice(m.raw().0)[m.raw().ptr_index()].0;
                        assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_HAMT_NODE);
                    })
                    .unwrap();
            }
        }

        owner
            .with_heap_mut(|heap| {
                for i in 1..=200i64 {
                    assert_eq!(
                        flatmap_or_hamt_get_in_heap(heap, map_root, RawWord::atom(i as u32))
                            .unwrap(),
                        RawWord::small(i * 10)
                    );
                }
            })
            .unwrap();

        let (coll_root, ov_c) = owner
            .with_heap_mut(|heap| {
                let mut h = alloc_empty_hamt_raw(heap);
                for k in 1..=4i64 {
                    h = hamt_insert_with_custom_hash_raw(
                        heap,
                        h,
                        RawWord::small(k),
                        RawWord::small(k * 100),
                        0xCAFE_BABE,
                    )
                    .unwrap();
                }
                for k in 1..=4i64 {
                    assert_eq!(
                        hamt_get_in_heap_with_hash(heap, h, RawWord::small(k), 0xCAFE_BABE)
                            .unwrap(),
                        RawWord::small(k * 100)
                    );
                }
                h
            })
            .unwrap();
        let mut r = [coll_root];
        owner.collect_minor(&mut r, ov_c.as_ref());

        // Regression test: multi-element lists of immediates (such as charlists / ebin paths)
        // and nested compound lists hash deterministically in O(len) and round-trip in HAMTs.
        owner
            .with_heap_mut(|heap| {
                let mut h = alloc_empty_hamt_raw(heap);
                for idx in 0..40i64 {
                    let s = format!("/usr/lib/erlang/lib/app_{idx}/ebin");
                    let mut list = RawWord::nil();
                    for b in s.bytes().rev() {
                        list = heap.alloc_cons(RawWord::small(i64::from(b)), list);
                    }
                    h = hamt_insert_raw(heap, h, list, RawWord::small(idx)).unwrap();
                }
                for idx in 0..40i64 {
                    let s = format!("/usr/lib/erlang/lib/app_{idx}/ebin");
                    let mut list = RawWord::nil();
                    for b in s.bytes().rev() {
                        list = heap.alloc_cons(RawWord::small(i64::from(b)), list);
                    }
                    assert_eq!(hamt_get_in_heap(heap, h, list), Ok(RawWord::small(idx)));
                }
            })
            .unwrap();
    }

    #[test]
    fn hamt_update_existing_and_take_preserve_sharing_exact_types_and_demote_at_33() {
        let mut owner = RegionOwner::with_capacity(1 << 18, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                // Build a 40-key HAMT with key 0 mapped to integer 0.
                let mut h = alloc_empty_hamt_raw(heap);
                for k in 0..40i64 {
                    h = hamt_insert_raw(heap, h, RawWord::small(k), RawWord::small(k)).unwrap();
                }

                // Absent key returns Ok(None) with zero allocations.
                let before_absent = heap.young_top;
                assert_eq!(
                    hamt_update_existing_raw(heap, h, RawWord::small(999), RawWord::small(1))
                        .unwrap(),
                    None
                );
                assert_eq!(heap.young_top, before_absent);

                // Identical immediate value returns the original root with zero allocations.
                let before_same = heap.young_top;
                assert_eq!(
                    hamt_update_existing_raw(heap, h, RawWord::small(0), RawWord::small(0))
                        .unwrap(),
                    Some(h)
                );
                assert_eq!(heap.young_top, before_same);

                // Updating integer 0 with float 0.0 MUST write 0.0 (exact equality `=:=`).
                let float_zero = heap.alloc_float(0.0);
                let updated = hamt_update_existing_raw(heap, h, RawWord::small(0), float_zero)
                    .unwrap()
                    .expect("present key");
                assert_ne!(updated, h);
                assert_eq!(
                    hamt_get_in_heap(heap, updated, RawWord::small(0)).unwrap(),
                    float_zero
                );
                assert_eq!(
                    hamt_get_in_heap(heap, h, RawWord::small(0)).unwrap(),
                    RawWord::small(0)
                );

                // Taking an absent key returns None with zero allocations.
                let before_miss = heap.young_top;
                assert_eq!(
                    hamt_take_raw(heap, updated, RawWord::small(999)).unwrap(),
                    None
                );
                assert_eq!(heap.young_top, before_miss);

                // Taking keys 39..=32 shrinks 40 -> 33 as HAMT, then 33 -> 32 demotes to FlatMap!
                let mut cur = updated;
                for k in (32..=39i64).rev() {
                    let (val, next) = hamt_take_raw(heap, cur, RawWord::small(k))
                        .unwrap()
                        .expect("present key");
                    assert_eq!(val, RawWord::small(k));
                    let hdr = heap.object_tail(next, TAG_BOXED).unwrap()[0].0;
                    if k > 32 {
                        assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_HAMT_NODE);
                    } else {
                        assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_FLATMAP);
                        assert_eq!(RawWord::header_payload(hdr), MAX_FLATMAP_ARITY);
                    }
                    cur = next;
                }
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(heap, cur, RawWord::small(0)).unwrap(),
                    float_zero
                );
                for k in 1..32i64 {
                    assert_eq!(
                        flatmap_or_hamt_get_in_heap(heap, cur, RawWord::small(k)).unwrap(),
                        RawWord::small(k)
                    );
                }
            })
            .unwrap();
    }
}
