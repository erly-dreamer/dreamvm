//! Large map (`HDR_HAMT_NODE`): a 32-way dual-bitmap **CHAMP** (Compressed Hash-Array Mapped
//! Prefix-tree) keyed by DREAM's zero-transcode 64-bit value hash (`dream_map_hash64`), consuming
//! 5 hash bits per level (`13` CHAMP levels + inline collision nodes).
//!
//! Layout (`100%` Cheney-GC, `OverflowScratch`, literal-loader, and JIT `map_size` compatible;
//! **zero `TAG_CONS` leaf allocations**):
//! - **Head CHAMP node** (`3 + 2 * data_cnt + node_cnt` words):
//!   `[champ_header(true, datamap, nodemap), small(size), champ_meta_word(nodemap), k_0, v_0, .., sub_0, ..]`
//! - **Inner CHAMP node** (`2 + 2 * data_cnt + node_cnt` words):
//!   `[champ_header(false, datamap, nodemap), champ_meta_word(nodemap), k_0, v_0, .., sub_0, ..]`
//! - **Inline Collision node** (`2 + 2 * pair_cnt` words, `shift >= 65`):
//!   `[champ_collision_header(pair_cnt), champ_collision_meta_word(pair_cnt), k_0, v_0, ..]`
//!
//! Maps of `<= 32` keys stay `FlatMap`; inserting a 33rd distinct key promotes directly to a
//! 32-way CHAMP trie. Path-copying inserts, updates, and removals copy node bodies through fixed
//! `[RawWord; 66]` stack buffers with zero heap `Vec` allocations on CHAMP nodes, and single-entry
//! inner/collision subtries compact upward into their parent's `datamap` so trie shape is canonical.

use core::hint::cold_path;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use dreamvm_core_word::{
    AtomTable, BrandWord, FunIdentityTable, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE,
    HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF,
    HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::ProcWordVec;
use crate::compare::{ClosureHashParts, closure_hash_parts};
use crate::etf_wire::RawWordSource;
use crate::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_with_atoms_raw, alloc_flatmap_with_descriptor_raw,
};
use crate::region::{HeapErr, HeapMut, TurnRead};

const HAMT_BITS: u32 = 5;
const HAMT_FANOUT: usize = 1 << HAMT_BITS; // 32
const HAMT_MASK: u64 = (HAMT_FANOUT as u64) - 1; // 31
/// 13 five-bit levels consume all 64 hash bits (`shift = 0, 5, ..., 60`; `shift >= 65` -> collision).
const HAMT_MAX_SHIFT: u32 = 65;
const HAMT_MAX_LEVEL: usize = 13;

/// Max words after `hdr` in any CHAMP bitmap node: `[size?, meta, 32 * (k, v)]` = `66` words.
const CHAMP_MAX_BODY_WORDS: usize = 2 + 2 * HAMT_FANOUT;

/// The most child steps from a trie's head to a leaf: 13 bitmap levels plus a collision node.
pub const HAMT_MAX_PATH: usize = 14;

/// Work iterations per reduction for sliced structural `HAMT` merge.
pub const MAP_MERGE_ITERATIONS_PER_RED: u64 = 16;

const HAMT_COLLISION_FLAG: u64 = 1 << 7;
const HAMT_HEAD_FLAG: u64 = 1 << 8;
const CHAMP_HEAD_LOW9: u64 = HAMT_HEAD_FLAG | HAMT_COLLISION_FLAG | HDR_HAMT_NODE;
const CHAMP_META_KIND: i64 = 1;
const COLLISION_META_KIND: i64 = 2;
const CHAMP_META_TAG: i64 = CHAMP_META_KIND << 32;
const COLLISION_META_TAG: i64 = COLLISION_META_KIND << 32;

// ============================================================================
// Dual-Bitmap CHAMP Node Encoding & Canonical Decoder
// ============================================================================

/// Encodes a CHAMP head or inner `HDR_HAMT_NODE` header word.
///
/// Pure-data nodes (`nodemap == 0`, >85% of inner nodes) omit the `meta` word completely
/// (`payload_len = 2 * popcnt(datamap)`). Branch nodes (`nodemap != 0`) store `champ_meta_word`
/// at `payload[0]` (`payload_len = 1 + 2 * popcnt(datamap) + popcnt(nodemap)`).
#[inline(always)]
pub const fn champ_header(is_head: bool, datamap: u32, nodemap: u32) -> RawWord {
    debug_assert!((datamap & nodemap) == 0);
    let meta_words = if nodemap == 0 { 0 } else { 1 };
    let payload_len =
        meta_words + 2 * (datamap.count_ones() as u64) + (nodemap.count_ones() as u64);
    let head_bit = if is_head { HAMT_HEAD_FLAG } else { 0 };
    RawWord(
        ((datamap as u64) << 32)
            | (payload_len << 9)
            | head_bit
            | HAMT_COLLISION_FLAG
            | HDR_HAMT_NODE,
    )
}

/// Immediate `TAG_SMALL` metadata word stored at `tail[children_offset]` in a CHAMP bitmap node.
#[inline(always)]
pub const fn champ_meta_word(nodemap: u32) -> RawWord {
    RawWord::small(CHAMP_META_TAG | (nodemap as i64))
}

/// Encodes an inline-pair `HDR_HAMT_NODE` collision bucket header (`1 + 2 * pair_cnt` payload words).
#[inline(always)]
pub const fn champ_collision_header(pair_cnt: usize) -> RawWord {
    let payload_len = (1 + 2 * pair_cnt) as u64;
    RawWord((payload_len << 9) | HAMT_COLLISION_FLAG | HDR_HAMT_NODE)
}

/// Immediate `TAG_SMALL` metadata word stored at `tail[1]` in an inline-pair collision node.
#[inline(always)]
pub const fn champ_collision_meta_word(pair_cnt: usize) -> RawWord {
    RawWord::small(COLLISION_META_TAG | (pair_cnt as i64))
}

/// Borrowed structural view of a CHAMP or Collision `HDR_HAMT_NODE`.
#[derive(Clone, Copy, Debug)]
pub enum HamtNodeView<'a> {
    Champ {
        is_head: bool,
        datamap: u32,
        nodemap: u32,
        /// `2 * datamap.count_ones()` words: `[k_0, v_0, k_1, v_1, ...]`.
        inline_kvs: &'a [RawWord],
        /// `nodemap.count_ones()` child `HDR_HAMT_NODE` pointers.
        subnodes: &'a [RawWord],
    },
    Collision {
        pair_cnt: usize,
        /// `2 * pair_cnt` words: `[k_0, v_0, k_1, v_1, ...]` sorted by `beam_cmp_in_heap`.
        inline_kvs: &'a [RawWord],
    },
}

/// Decodes a CHAMP or inline-collision `HDR_HAMT_NODE` from its boxed slice (`tail[0] == hdr`).
#[inline(always)]
pub fn decode_hamt_node(tail: &[RawWord]) -> Option<HamtNodeView<'_>> {
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE || !RawWord::is_hamt_collision(hdr) {
        return None;
    }
    let is_head = RawWord::is_hamt_head(hdr);
    let c_off: usize = if is_head { 2 } else { 1 };
    let payload_len = RawWord::hamt_child_len(hdr);
    let payload = tail.get(c_off..c_off.checked_add(payload_len)?)?;
    let datamap = (hdr >> 32) as u32;
    let kv_words = 2 * (datamap.count_ones() as usize);
    if payload_len == kv_words {
        return Some(HamtNodeView::Champ {
            is_head,
            datamap,
            nodemap: 0,
            inline_kvs: payload,
            subnodes: &[],
        });
    }
    let meta = payload.first()?.as_small()?;
    let kind = meta >> 32;
    if kind == CHAMP_META_KIND {
        let nodemap = (meta & 0xFFFF_FFFF) as u32;
        if nodemap == 0 || (datamap & nodemap) != 0 {
            return None;
        }
        let node_cnt = nodemap.count_ones() as usize;
        if payload.len() != 1 + kv_words + node_cnt {
            return None;
        }
        Some(HamtNodeView::Champ {
            is_head,
            datamap,
            nodemap,
            inline_kvs: &payload[1..1 + kv_words],
            subnodes: &payload[1 + kv_words..],
        })
    } else if kind == COLLISION_META_KIND && !is_head && datamap == 0 {
        let pair_cnt = usize::try_from(meta & 0xFFFF_FFFF).ok()?;
        let coll_words = pair_cnt.checked_mul(2)?;
        if payload.len() != 1 + coll_words {
            return None;
        }
        Some(HamtNodeView::Collision {
            pair_cnt,
            inline_kvs: &payload[1..],
        })
    } else {
        None
    }
}

/// Visits every `(key, val)` pair in `root` in deterministic CHAMP depth-first order
/// (`inline_kvs` `0..data_cnt`, then `subnodes` `0..node_cnt`), returning `None` if `root` or any
/// reachable subnode is malformed.
pub fn for_each_hamt_pair_raw(
    src: &impl RawWordSource,
    root: RawWord,
    mut visit: impl FnMut(RawWord, RawWord),
) -> Option<()> {
    let mut stack_buf = [RawWord::nil(); (HAMT_MAX_PATH + 1) * 4];
    let mut stack_len = 1usize;
    stack_buf[0] = root;
    let mut spill: Vec<RawWord> = Vec::new();

    while stack_len > 0 || !spill.is_empty() {
        let cur = if let Some(w) = spill.pop() {
            w
        } else {
            stack_len -= 1;
            stack_buf[stack_len]
        };
        let ntail = src.read_tail(cur, TAG_BOXED)?;
        match decode_hamt_node(ntail)? {
            HamtNodeView::Champ {
                inline_kvs,
                subnodes,
                ..
            } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k, v] in pairs {
                    visit(k, v);
                }
                for &sub in subnodes.iter().rev() {
                    if spill.is_empty() && stack_len < stack_buf.len() {
                        stack_buf[stack_len] = sub;
                        stack_len += 1;
                    } else {
                        spill.push(sub);
                    }
                }
            }
            HamtNodeView::Collision { inline_kvs, .. } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k, v] in pairs {
                    visit(k, v);
                }
            }
        }
    }
    Some(())
}

#[inline(always)]
fn pack_champ_node(
    heap: &mut HeapMut<'_>,
    head_size: Option<i64>,
    datamap: u32,
    nodemap: u32,
    inline_kvs: &[RawWord],
    subnodes: &[RawWord],
) -> RawWord {
    debug_assert_eq!(inline_kvs.len(), 2 * (datamap.count_ones() as usize));
    debug_assert_eq!(subnodes.len(), nodemap.count_ones() as usize);
    let mut buf = [RawWord::nil(); CHAMP_MAX_BODY_WORDS];
    let mut pos = 0usize;
    if let Some(sz) = head_size {
        buf[0] = RawWord::small(sz);
        pos = 1;
    }
    if nodemap != 0 {
        buf[pos] = champ_meta_word(nodemap);
        pos += 1;
    }
    buf[pos..pos + inline_kvs.len()].copy_from_slice(inline_kvs);
    pos += inline_kvs.len();
    buf[pos..pos + subnodes.len()].copy_from_slice(subnodes);
    pos += subnodes.len();
    alloc_hamt_node(
        heap,
        champ_header(head_size.is_some(), datamap, nodemap),
        &buf[..pos],
    )
}

fn pack_collision_node(heap: &mut HeapMut<'_>, inline_kvs: &[RawWord]) -> RawWord {
    debug_assert_eq!(inline_kvs.len() % 2, 0);
    let pair_cnt = inline_kvs.len() / 2;
    if inline_kvs.len() < CHAMP_MAX_BODY_WORDS {
        let mut buf = [RawWord::nil(); CHAMP_MAX_BODY_WORDS];
        buf[0] = champ_collision_meta_word(pair_cnt);
        buf[1..1 + inline_kvs.len()].copy_from_slice(inline_kvs);
        alloc_hamt_node(
            heap,
            champ_collision_header(pair_cnt),
            &buf[..1 + inline_kvs.len()],
        )
    } else {
        let mut words = Vec::with_capacity(1 + inline_kvs.len());
        words.push(champ_collision_meta_word(pair_cnt));
        words.extend_from_slice(inline_kvs);
        alloc_hamt_node(heap, champ_collision_header(pair_cnt), &words)
    }
}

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

/// Hashes the `total_bits`-bit window that starts at `base_bit` inside a
/// parent's bytes, reading window byte `i` through `byte_at` (the parent's
/// byte at `base_bit / 8 + i`). Aligned and shifted windows, `RefcBin` slices
/// and packed `HDR_HEAP_BIN` words of any size all feed this one loop, which
/// produces the same digest as [`hash_bytes_state`] over the equivalent
/// logical bytes, with the final partial byte masked to its leading bits.
fn hash_bit_window(
    base_bit: usize,
    total_bits: usize,
    byte_at: &mut impl FnMut(usize) -> Option<u8>,
) -> Option<u64> {
    let bit_off = (base_bit & 7) as u32;
    let base_byte = base_bit >> 3;
    let out_bytes = total_bits.div_ceil(8);
    let rem_bits = (total_bits & 7) as u32;
    let mut h = mix_step(HASH_TAG_BINARY, total_bits as u64);
    let mut chunk = [0u8; 8];
    let mut cpos = 0usize;
    for i in 0..out_bytes {
        let lo = byte_at(base_byte + i)?;
        let mut byte = if bit_off == 0 {
            lo
        } else {
            let hi = byte_at(base_byte + i + 1).unwrap_or(0);
            (lo << bit_off) | (hi >> (8 - bit_off))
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

/// Hashes a `HDR_SUB_BIN` with zero heap allocations for byte-aligned slices
/// (both `RefcBin` and `HeapBin` parents) and exact bit-level hashing for
/// unaligned bitstrings, over parents of any size.
fn hash_sub_bin_state(src: &impl RawWordSource, tail: &[RawWord], hdr: u64) -> Option<u64> {
    let sub = tail.first_chunk::<4>()?;
    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
    let orig = sub[1];
    let byte_off = sub[2].0 as usize;
    let byte_len = sub[3].0 as usize;
    let orig_tail = src.read_tail(orig, TAG_BOXED)?;
    let orig_hdr = orig_tail.first()?.0;
    let total_bytes = RawWord::header_payload(orig_hdr);
    let base_bit = byte_off.checked_mul(8)?.checked_add(bit_off_rem as usize)?;
    let total_bits = byte_len.checked_mul(8)?.checked_add(bit_len_rem as usize)?;
    if base_bit.checked_add(total_bits)? > total_bytes.checked_mul(8)? {
        return None;
    }
    match orig_hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let slice = src.read_bin_slice(orig_tail.get(1)?.0 as u32, total_bytes)?;
            hash_bit_window(base_bit, total_bits, &mut |i| slice.get(i).copied())
        }
        HDR_HEAP_BIN => {
            let data_words = total_bytes.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            hash_bit_window(base_bit, total_bits, &mut |i| {
                let bytes = words.get(i / 8)?.0.to_le_bytes();
                Some(bytes[i % 8])
            })
        }
        _ => None,
    }
}

/// DREAM map hash of a byte-aligned binary key with these bytes (matches `dream_map_hash64` for
/// `HeapBin`, `RefcBin`, and byte-aligned `SubBin` with identical bytes).
#[inline]
pub fn binary_key_hash(bytes: &[u8]) -> u64 {
    splitmix64(hash_bytes_state(bytes, bytes.len().wrapping_mul(8)))
}

/// Zero-transcode 64-bit value hash for DREAM's 32-way CHAMP `HAMT`.
#[inline]
pub fn dream_map_hash64(src: &impl RawWordSource, key: RawWord) -> u64 {
    dream_map_hash64_with_funs(src, key, None)
}

/// Zero-transcode 64-bit value hash for DREAM's 32-way CHAMP `HAMT`, resolving local
/// closures through `funs` when present.
#[inline]
pub fn dream_map_hash64_with_funs(
    src: &impl RawWordSource,
    key: RawWord,
    funs: Option<&FunIdentityTable>,
) -> u64 {
    if (key.0 & 0b110) == 0 {
        return splitmix64(key.0);
    }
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
    dream_map_hash64_compound(src, key, funs)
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
fn dream_map_hash64_compound(
    src: &impl RawWordSource,
    root: RawWord,
    funs: Option<&FunIdentityTable>,
) -> u64 {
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
                                let _ = for_each_hamt_pair_raw(src, term, |k, v| {
                                    stack.push(HashWork::MapPairEnd);
                                    stack.push(HashWork::Term(v));
                                    stack.push(HashWork::MapPairKeyDone);
                                    stack.push(HashWork::Term(k));
                                });
                            }
                            HDR_CLOSURE => {
                                state = mix_step(state, HASH_TAG_CLOSURE);
                                match closure_hash_parts(tail, funs) {
                                    ClosureHashParts::Ext { packed, arity } => {
                                        state = mix_step(state, 1);
                                        state = mix_step(state, packed);
                                        state = mix_step(state, arity);
                                    }
                                    ClosureHashParts::Local {
                                        module_atom,
                                        index,
                                        old_uniq,
                                        env,
                                    } => {
                                        state = mix_step(state, 2);
                                        state = mix_step(state, u64::from(module_atom));
                                        state = mix_step(state, index as u64);
                                        state = mix_step(state, old_uniq as u64);
                                        state = mix_step(state, env.len() as u64);
                                        for &e in env.iter().rev() {
                                            stack.push(HashWork::Term(e));
                                        }
                                    }
                                    ClosureHashParts::Raw { hdr, packed, env } => {
                                        state = mix_step(state, 3);
                                        state = mix_step(state, hdr);
                                        state = mix_step(state, packed);
                                        for &e in env.iter().rev() {
                                            stack.push(HashWork::Term(e));
                                        }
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
// 32-Way Dual-Bitmap CHAMP Lookup (`0` Leaf Pointer Chases)
// ============================================================================

/// Inline CHAMP lookup in a large map, resolving head inline `(K, V)` pairs in the same cache line
/// without chasing a `TAG_CONS` leaf pointer.
#[inline(always)]
pub fn hamt_get<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    map: BrandWord<'turn>,
    key: BrandWord<'turn>,
) -> Option<BrandWord<'turn>> {
    hamt_get_with_atoms(read, None, map, key)
}

/// [`hamt_get`] resolving local closure keys via `AtomTable::fun_table()`.
#[inline(always)]
pub fn hamt_get_with_atoms<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    map: BrandWord<'turn>,
    key: BrandWord<'turn>,
) -> Option<BrandWord<'turn>> {
    let w = map.raw().0;
    if (w & TAG_MASK) != TAG_BOXED {
        return None;
    }
    let tail = read.space_slice(w).get((w >> 5) as usize..)?;
    let hdr = tail.first()?.0;
    if (hdr & 0x1FF) != CHAMP_HEAD_LOW9 {
        return None;
    }
    let hash = dream_map_hash64_with_funs(read, key.raw(), atoms.and_then(AtomTable::fun_table));
    let bit = 1u32 << (hash & HAMT_MASK);
    let datamap = (hdr >> 32) as u32;
    let kv_words = 2 * (datamap.count_ones() as usize);
    let has_meta = usize::from(RawWord::hamt_child_len(hdr) != kv_words);
    if (datamap & bit) != 0 {
        let slot = (datamap & (bit - 1)).count_ones() as usize;
        let kv_idx = 2 + has_meta + 2 * slot;
        let pair = tail.get(kv_idx..kv_idx + 2)?;
        return if hamt_keys_eq_with_atoms(read, atoms, pair[0], key.raw()) {
            Some(BrandWord::from_raw_unchecked_brand(pair[1]))
        } else {
            None
        };
    }
    if has_meta == 0 {
        return None;
    }
    let meta = tail.get(2)?.as_small()?;
    let nodemap = (meta & 0xFFFF_FFFF) as u32;
    if (nodemap & bit) == 0 {
        return None;
    }
    let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
    let sub_idx = 3 + kv_words + node_slot;
    let subnode = *tail.get(sub_idx)?;
    hamt_get_deeper(read, atoms, subnode, key.raw(), hash, HAMT_BITS)
        .map(BrandWord::from_raw_unchecked_brand)
}

/// Exact key equality: identity for two immediates, `=:=` once either is boxed.
#[inline(always)]
fn hamt_keys_eq_with_atoms(
    read: &TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    a == b
        || (((a.0 | b.0) & 0b110) != 0
            && crate::term_cmp::term_eq_exact_with_atoms(read, atoms, a, b))
}

#[inline(never)]
fn hamt_get_deeper(
    read: &TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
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
        match decode_hamt_node(tail)? {
            HamtNodeView::Collision { inline_kvs, .. } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k, v] in pairs {
                    if hamt_keys_eq_with_atoms(read, atoms, k, target_key) {
                        return Some(v);
                    }
                }
                return None;
            }
            HamtNodeView::Champ {
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
                ..
            } => {
                let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
                if (datamap & bit) != 0 {
                    let slot = (datamap & (bit - 1)).count_ones() as usize;
                    let pair = inline_kvs.get(2 * slot..2 * slot + 2)?;
                    return hamt_keys_eq_with_atoms(read, atoms, pair[0], target_key)
                        .then_some(pair[1]);
                }
                if (nodemap & bit) == 0 {
                    return None;
                }
                let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
                node = *subnodes.get(node_slot)?;
                shift += HAMT_BITS;
                if shift > HAMT_MAX_SHIFT {
                    return None;
                }
            }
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

/// CHAMP lookup inside a `HeapMut` (supports `Young`, `Old`, `Literal`, and `OverflowScratch`).
pub fn hamt_get_in_heap(
    heap: &HeapMut<'_>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    hamt_get_in_heap_with_atoms(heap, None, map_raw, target_key)
}

/// [`hamt_get_in_heap`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn hamt_get_in_heap_with_atoms(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = dream_map_hash64_with_funs(heap, target_key, atoms.and_then(AtomTable::fun_table));
    hamt_get_in_heap_with_hash_and_atoms(heap, atoms, map_raw, target_key, hash)
}

#[cfg(test)]
#[inline(always)]
pub(crate) fn hamt_keys_eq_in_heap(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
    hamt_keys_eq_in_heap_with_atoms(heap, None, a, b)
}

#[inline(always)]
pub(crate) fn hamt_keys_eq_in_heap_with_atoms(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if ((a.0 | b.0) & 0b110) == 0 {
        a == b
    } else {
        crate::compare::beam_eq_exact_in_heap_with_atom_table(heap, atoms, a, b)
    }
}

pub fn hamt_get_in_heap_with_hash(
    heap: &HeapMut<'_>,
    node: RawWord,
    target_key: RawWord,
    hash: u64,
) -> Result<RawWord, HeapErr> {
    hamt_get_in_heap_with_hash_and_atoms(heap, None, node, target_key, hash)
}

pub fn hamt_get_in_heap_with_hash_and_atoms(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    mut node: RawWord,
    target_key: RawWord,
    hash: u64,
) -> Result<RawWord, HeapErr> {
    let mut shift = 0u32;
    loop {
        let Some(tail) = heap.object_tail(node, TAG_BOXED) else {
            return Err(HeapErr::BadMap);
        };
        let Some(view) = decode_hamt_node(tail) else {
            return Err(HeapErr::BadMap);
        };
        match view {
            HamtNodeView::Collision { inline_kvs, .. } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k, v] in pairs {
                    if hamt_keys_eq_in_heap_with_atoms(heap, atoms, k, target_key) {
                        return Ok(v);
                    }
                }
                return Err(HeapErr::BadKey);
            }
            HamtNodeView::Champ {
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
                ..
            } => {
                let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
                if (datamap & bit) != 0 {
                    let slot = (datamap & (bit - 1)).count_ones() as usize;
                    let Some(pair) = inline_kvs.get(2 * slot..2 * slot + 2) else {
                        return Err(HeapErr::BadMap);
                    };
                    return if hamt_keys_eq_in_heap_with_atoms(heap, atoms, pair[0], target_key) {
                        Ok(pair[1])
                    } else {
                        Err(HeapErr::BadKey)
                    };
                }
                if (nodemap & bit) == 0 {
                    return Err(HeapErr::BadKey);
                }
                let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
                let Some(&sub) = subnodes.get(node_slot) else {
                    return Err(HeapErr::BadMap);
                };
                node = sub;
                shift += HAMT_BITS;
                if shift > HAMT_MAX_SHIFT {
                    return Err(HeapErr::BadKey);
                }
            }
        }
    }
}

// ============================================================================
// 32-Way CHAMP `HamtWalk` (`erts_internal:map_next/3` & `maps:keys`/`maps:values`)
// ============================================================================

/// A CHAMP trie walked a few entries at a time across slices: depth first, each node's inline
/// `(K, V)` pairs (`0..data_cnt`) followed by its child `subnodes` (`0..node_cnt`), or last-first
/// when `backward`.
///
/// Stores the 5-bit slot index at each of the `<= 13` CHAMP levels plus up to `63` bits for a
/// level-13 collision bucket index inside a compact `u128` path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HamtWalk {
    steps: [u32; HAMT_MAX_PATH + 1],
    depth: u8,
    backward: bool,
    done: bool,
}

const PATH_ELEM_BITS: u32 = 5;
const PATH_ELEM_MASK: u128 = (1u128 << PATH_ELEM_BITS) - 1;
const COLLISION_PATH_SHIFT: u32 = PATH_ELEM_BITS * (HAMT_MAX_LEVEL as u32); // 65

enum WalkSlot {
    Pair(RawWord, RawWord),
    Subnode(RawWord),
}

fn champ_slot_count_and_get(
    heap: &HeapMut<'_>,
    node: RawWord,
    idx: Option<usize>,
) -> Result<(usize, Option<WalkSlot>), HeapErr> {
    let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
    match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
        HamtNodeView::Champ {
            inline_kvs,
            subnodes,
            ..
        } => {
            let data_cnt = inline_kvs.len() / 2;
            let total = data_cnt + subnodes.len();
            let slot = match idx {
                Some(i) if i < data_cnt => {
                    Some(WalkSlot::Pair(inline_kvs[2 * i], inline_kvs[2 * i + 1]))
                }
                Some(i) if i < total => Some(WalkSlot::Subnode(subnodes[i - data_cnt])),
                _ => None,
            };
            Ok((total, slot))
        }
        HamtNodeView::Collision {
            pair_cnt,
            inline_kvs,
        } => {
            let slot = match idx {
                Some(i) if i < pair_cnt => {
                    Some(WalkSlot::Pair(inline_kvs[2 * i], inline_kvs[2 * i + 1]))
                }
                _ => None,
            };
            Ok((pair_cnt, slot))
        }
    }
}

impl HamtWalk {
    /// A walk from the trie's first entry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A walk from the trie's last entry towards its first.
    #[must_use]
    pub fn backward() -> Self {
        Self {
            backward: true,
            ..Self::default()
        }
    }

    /// Whether every entry has been visited.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done
    }

    fn slot(&self, len: usize, step: u32) -> Option<usize> {
        let step = step as usize;
        (step < len).then(|| if self.backward { len - 1 - step } else { step })
    }

    /// Resumes a walk at the encoded `u128` `path` in `root`.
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
            let step = if d < HAMT_MAX_LEVEL {
                let s = (path & PATH_ELEM_MASK) as u32;
                path >>= PATH_ELEM_BITS;
                s
            } else {
                let s = u32::try_from(path).map_err(|_| HeapErr::BadMap)?;
                path = 0;
                s
            };
            let (total, _) = champ_slot_count_and_get(heap, node, None)?;
            let idx = walk.slot(total, step).ok_or(HeapErr::BadMap)?;
            let (_, resolved) = champ_slot_count_and_get(heap, node, Some(idx))?;
            walk.steps[d] = step;
            match resolved.ok_or(HeapErr::BadMap)? {
                WalkSlot::Pair(_, _) => return Ok(walk),
                WalkSlot::Subnode(child) => {
                    if d >= HAMT_MAX_PATH {
                        return Err(HeapErr::BadMap);
                    }
                    node = child;
                    walk.depth += 1;
                }
            }
        }
    }

    /// Encodes the walk's settled position as a compact `u128` path.
    #[must_use]
    pub fn path(&self) -> Option<u128> {
        let mut path = 0u128;
        for (d, &step) in self.steps[..=usize::from(self.depth)].iter().enumerate() {
            if d < HAMT_MAX_LEVEL {
                if u128::from(step) > PATH_ELEM_MASK {
                    return None;
                }
                path |= u128::from(step) << (PATH_ELEM_BITS * d as u32);
            } else if d == HAMT_MAX_LEVEL {
                path |= u128::from(step) << COLLISION_PATH_SHIFT;
            } else {
                return None;
            }
        }
        Some(path)
    }

    /// Visits up to `max` `(key, val)` entries of `root` in order.
    pub fn next_leaves(
        &mut self,
        heap: &HeapMut<'_>,
        root: RawWord,
        max: usize,
        leaf: impl FnMut(RawWord, RawWord),
    ) -> Result<usize, HeapErr> {
        self.run(heap, root, max, false, leaf)
    }

    /// Advances onto the next entry without visiting it so [`Self::path`] names that entry.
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
            let (total, _) = champ_slot_count_and_get(heap, nodes[d], None)?;
            let idx = self.slot(total, self.steps[d]).ok_or(HeapErr::BadMap)?;
            let (_, resolved) = champ_slot_count_and_get(heap, nodes[d], Some(idx))?;
            match resolved {
                Some(WalkSlot::Subnode(sub)) => nodes[d + 1] = sub,
                _ => return Err(HeapErr::BadMap),
            }
        }
        let mut visited = 0;
        while visited < max {
            let d = usize::from(self.depth);
            let (total, _) = champ_slot_count_and_get(heap, nodes[d], None)?;
            let Some(idx) = self.slot(total, self.steps[d]) else {
                if d == 0 {
                    self.done = true;
                    break;
                }
                self.depth -= 1;
                self.steps[d - 1] += 1;
                continue;
            };
            let (_, resolved) = champ_slot_count_and_get(heap, nodes[d], Some(idx))?;
            match resolved.ok_or(HeapErr::BadMap)? {
                WalkSlot::Pair(k, v) => {
                    if stop_at_leaf {
                        break;
                    }
                    leaf(k, v);
                    visited += 1;
                    self.steps[d] += 1;
                }
                WalkSlot::Subnode(child) => {
                    if d >= HAMT_MAX_PATH {
                        return Err(HeapErr::BadMap);
                    }
                    nodes[d + 1] = child;
                    self.steps[d + 1] = 0;
                    self.depth += 1;
                }
            }
        }
        Ok(visited)
    }
}

/// Child `HDR_HAMT_NODE` subnodes of a CHAMP bitmap node (empty for collision nodes).
pub fn hamt_children<'h>(heap: &'h HeapMut<'_>, node: RawWord) -> Result<&'h [RawWord], HeapErr> {
    let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
    match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
        HamtNodeView::Champ { subnodes, .. } => Ok(subnodes),
        HamtNodeView::Collision { .. } => Ok(&[]),
    }
}

/// Allocates an empty CHAMP trie head (`size = 0`, `datamap = 0`, `nodemap = 0`).
pub fn alloc_empty_hamt_raw(heap: &mut HeapMut<'_>) -> RawWord {
    alloc_hamt_node(heap, champ_header(true, 0, 0), &[RawWord::small(0)])
}

/// Builds a 32-way CHAMP trie from unique `(key, val)` pairs.
pub fn alloc_hamt_from_pairs(heap: &mut HeapMut<'_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
    alloc_hamt_from_pairs_with_atoms(heap, None, pairs)
}

/// [`alloc_hamt_from_pairs`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn alloc_hamt_from_pairs_with_atoms(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    pairs: &[(RawWord, RawWord)],
) -> RawWord {
    crate::etf_wire::build_hamt_in_heap_with_funs(heap, pairs, atoms.and_then(AtomTable::fun_table))
}

// ============================================================================
// Zero-`Vec` Path-Copying CHAMP Insert, Update, & Canonical Remove (`O(log_32 N)`)
// ============================================================================

/// Path-copying persistent insert into a 32-way CHAMP trie (`0` `Vec` allocs on CHAMP nodes,
/// `0` `TAG_CONS` leaf allocations).
pub fn hamt_insert_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    hamt_insert_raw_with_atoms(heap, None, root, key, val)
}

/// [`hamt_insert_raw`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn hamt_insert_raw_with_atoms(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = dream_map_hash64_with_funs(heap, key, atoms.and_then(AtomTable::fun_table));
    Ok(hamt_insert_rec(heap, atoms, root, key, val, hash, 0, None)?
        .map_or(root, |(new_root, _)| new_root))
}

/// Insert entry allowing explicit `custom_hash` for deterministic collision-bucket testing.
pub fn hamt_insert_with_custom_hash_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
    custom_hash: u64,
) -> Result<RawWord, HeapErr> {
    let inserted = hamt_insert_rec(
        heap,
        None,
        root,
        key,
        val,
        custom_hash,
        0,
        Some(custom_hash),
    )?;
    Ok(inserted.map_or(root, |(new_root, _)| new_root))
}

/// Unified functional `maps:put(Key, Val, Map)`:
/// - Updates or grows `FlatMap` up to `32` keys using stack buffers (`0` `Vec` allocs).
/// - Automatically promotes **`FlatMap(32) -> CHAMP HAMT(33)`** when inserting a 33rd distinct key.
/// - Path-copies 32-way CHAMP `HAMT` for all maps of size `>= 33`.
pub fn map_put_raw(
    heap: &mut HeapMut<'_>,
    map: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    map_put_raw_with_atoms(heap, None, map, key, val)
}

/// [`map_put_raw`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn map_put_raw_with_atoms(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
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
        HDR_HAMT_NODE => hamt_insert_raw_with_atoms(heap, atoms, map, key, val),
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
                    .position(|&probe| hamt_keys_eq_in_heap_with_atoms(heap, atoms, probe, key))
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
                alloc_flatmap_pairs_with_atoms_raw(heap, atoms, &pairs[..new_len])
            } else {
                cold_path();
                Ok(alloc_hamt_from_pairs_with_atoms(
                    heap,
                    atoms,
                    &pairs[..new_len],
                ))
            }
        }
        _ => Err(HeapErr::BadMap),
    }
}

#[allow(clippy::too_many_arguments)]
fn hamt_insert_rec(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    hash: u64,
    shift: u32,
    forced_leaf_hash: Option<u64>,
) -> Result<Option<(RawWord, bool)>, HeapErr> {
    let mut kvs_buf = [RawWord::nil(); 2 * HAMT_FANOUT];
    let mut subs_buf = [RawWord::nil(); HAMT_FANOUT];
    let (head_size, mut datamap, mut nodemap, mut kv_len, mut sub_len) = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
            HamtNodeView::Collision { pair_cnt, .. } => {
                return hamt_insert_collision(heap, atoms, node, key, val, pair_cnt);
            }
            HamtNodeView::Champ {
                is_head,
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
            } => {
                let sz = if is_head {
                    Some(
                        tail.get(1)
                            .and_then(|w| w.as_small())
                            .ok_or(HeapErr::BadMap)?,
                    )
                } else {
                    None
                };
                kvs_buf[..inline_kvs.len()].copy_from_slice(inline_kvs);
                subs_buf[..subnodes.len()].copy_from_slice(subnodes);
                (sz, datamap, nodemap, inline_kvs.len(), subnodes.len())
            }
        }
    };

    let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
    let inserted = if (datamap & bit) != 0 {
        let data_slot = (datamap & (bit - 1)).count_ones() as usize;
        let kv_off = 2 * data_slot;
        let old_k = kvs_buf[kv_off];
        let old_v = kvs_buf[kv_off + 1];
        if hamt_keys_eq_in_heap_with_atoms(heap, atoms, old_k, key) {
            if old_v == val {
                return Ok(None);
            }
            // Note: preserve `key` (`#{0 => 1}#{0.0 => 2}` is distinct because `hamt_keys_eq_in_heap`
            // uses exact `=:=`).
            kvs_buf[kv_off] = key;
            kvs_buf[kv_off + 1] = val;
            false
        } else {
            // Migrate inline `(old_k, old_v)` + `(key, val)` into a child subnode (`datamap -> nodemap`)!
            let old_hash = forced_leaf_hash.unwrap_or_else(|| {
                dream_map_hash64_with_funs(heap, old_k, atoms.and_then(AtomTable::fun_table))
            });
            let sub = merge_two_leaves(
                heap,
                atoms,
                old_k,
                old_v,
                old_hash,
                key,
                val,
                hash,
                shift + HAMT_BITS,
            );
            kvs_buf.copy_within(kv_off + 2..kv_len, kv_off);
            kv_len -= 2;
            datamap &= !bit;

            let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
            subs_buf.copy_within(node_slot..sub_len, node_slot + 1);
            subs_buf[node_slot] = sub;
            sub_len += 1;
            nodemap |= bit;
            true
        }
    } else if (nodemap & bit) != 0 {
        let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
        let existing_sub = subs_buf[node_slot];
        let Some((new_sub, ins)) = hamt_insert_rec(
            heap,
            atoms,
            existing_sub,
            key,
            val,
            hash,
            shift + HAMT_BITS,
            forced_leaf_hash,
        )?
        else {
            return Ok(None);
        };
        subs_buf[node_slot] = new_sub;
        ins
    } else {
        // Empty slot in both `datamap` and `nodemap` -> insert `(key, val)` inline!
        let data_slot = (datamap & (bit - 1)).count_ones() as usize;
        let kv_off = 2 * data_slot;
        kvs_buf.copy_within(kv_off..kv_len, kv_off + 2);
        kvs_buf[kv_off] = key;
        kvs_buf[kv_off + 1] = val;
        kv_len += 2;
        datamap |= bit;
        true
    };

    let new_head_size = head_size.map(|sz| sz + i64::from(inserted));
    let new_node = pack_champ_node(
        heap,
        new_head_size,
        datamap,
        nodemap,
        &kvs_buf[..kv_len],
        &subs_buf[..sub_len],
    );
    Ok(Some((new_node, inserted)))
}

#[cold]
#[inline(never)]
fn hamt_insert_collision(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    pair_cnt: usize,
) -> Result<Option<(RawWord, bool)>, HeapErr> {
    let mut kvs = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        tail.get(2..2 + 2 * pair_cnt)
            .ok_or(HeapErr::BadMap)?
            .to_vec()
    };
    let mut at_pair = pair_cnt;
    for i in 0..pair_cnt {
        let leaf_key = kvs[2 * i];
        let leaf_val = kvs[2 * i + 1];
        match crate::compare::beam_cmp_in_heap_with_atom_table(heap, atoms, key, leaf_key, true) {
            core::cmp::Ordering::Equal if leaf_val == val => return Ok(None),
            core::cmp::Ordering::Equal => {
                kvs[2 * i] = key;
                kvs[2 * i + 1] = val;
                return Ok(Some((pack_collision_node(heap, &kvs), false)));
            }
            core::cmp::Ordering::Less => {
                at_pair = i;
                break;
            }
            core::cmp::Ordering::Greater => {}
        }
    }
    kvs.splice(2 * at_pair..2 * at_pair, [key, val]);
    Ok(Some((pack_collision_node(heap, &kvs), true)))
}

/// Path-copying persistent update of an existing key in a 32-way CHAMP trie (`0` `Vec` allocs on
/// CHAMP nodes, `0` `TAG_CONS` leaf allocations).
pub fn hamt_update_existing_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    hamt_update_existing_raw_with_atoms(heap, None, root, key, val)
}

/// [`hamt_update_existing_raw`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn hamt_update_existing_raw_with_atoms(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = dream_map_hash64_with_funs(heap, key, atoms.and_then(AtomTable::fun_table));
    match hamt_update_existing_rec(heap, atoms, root, key, val, hash, 0)? {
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
    atoms: Option<&AtomTable>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    hash: u64,
    shift: u32,
) -> Result<UpdateExisting, HeapErr> {
    let mut kvs_buf = [RawWord::nil(); 2 * HAMT_FANOUT];
    let mut subs_buf = [RawWord::nil(); HAMT_FANOUT];
    let (head_size, datamap, nodemap, kv_len, sub_len) = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
            HamtNodeView::Collision { pair_cnt, .. } => {
                return hamt_update_existing_collision(heap, atoms, node, key, val, pair_cnt);
            }
            HamtNodeView::Champ {
                is_head,
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
            } => {
                let sz = if is_head {
                    Some(
                        tail.get(1)
                            .and_then(|w| w.as_small())
                            .ok_or(HeapErr::BadMap)?,
                    )
                } else {
                    None
                };
                kvs_buf[..inline_kvs.len()].copy_from_slice(inline_kvs);
                subs_buf[..subnodes.len()].copy_from_slice(subnodes);
                (sz, datamap, nodemap, inline_kvs.len(), subnodes.len())
            }
        }
    };

    let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
    if (datamap & bit) != 0 {
        let data_slot = (datamap & (bit - 1)).count_ones() as usize;
        let kv_off = 2 * data_slot;
        if !hamt_keys_eq_in_heap_with_atoms(heap, atoms, kvs_buf[kv_off], key) {
            return Ok(UpdateExisting::Absent);
        }
        if kvs_buf[kv_off + 1] == val {
            return Ok(UpdateExisting::Unchanged);
        }
        kvs_buf[kv_off] = key;
        kvs_buf[kv_off + 1] = val;
    } else if (nodemap & bit) != 0 {
        let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
        let existing_sub = subs_buf[node_slot];
        match hamt_update_existing_rec(
            heap,
            atoms,
            existing_sub,
            key,
            val,
            hash,
            shift + HAMT_BITS,
        )? {
            UpdateExisting::Absent => return Ok(UpdateExisting::Absent),
            UpdateExisting::Unchanged => return Ok(UpdateExisting::Unchanged),
            UpdateExisting::Replaced(new_sub) => subs_buf[node_slot] = new_sub,
        }
    } else {
        return Ok(UpdateExisting::Absent);
    }

    Ok(UpdateExisting::Replaced(pack_champ_node(
        heap,
        head_size,
        datamap,
        nodemap,
        &kvs_buf[..kv_len],
        &subs_buf[..sub_len],
    )))
}

#[cold]
#[inline(never)]
fn hamt_update_existing_collision(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    pair_cnt: usize,
) -> Result<UpdateExisting, HeapErr> {
    let mut kvs = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        tail.get(2..2 + 2 * pair_cnt)
            .ok_or(HeapErr::BadMap)?
            .to_vec()
    };
    for i in 0..pair_cnt {
        if hamt_keys_eq_in_heap_with_atoms(heap, atoms, kvs[2 * i], key) {
            if kvs[2 * i + 1] == val {
                return Ok(UpdateExisting::Unchanged);
            }
            kvs[2 * i] = key;
            kvs[2 * i + 1] = val;
            return Ok(UpdateExisting::Replaced(pack_collision_node(heap, &kvs)));
        }
    }
    Ok(UpdateExisting::Absent)
}

/// Path-copying persistent removal from a 32-way CHAMP trie whose size stays above 32;
/// compacts single-entry inner/collision subtries upward into their parent's `datamap` so trie
/// structure stays canonical.
pub fn hamt_remove_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    hamt_remove_raw_with_atoms(heap, None, root, key)
}

/// [`hamt_remove_raw`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn hamt_remove_raw_with_atoms(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = dream_map_hash64_with_funs(heap, key, atoms.and_then(AtomTable::fun_table));
    Ok(match hamt_remove_rec(heap, atoms, root, key, hash, 0)? {
        Removal::Absent => None,
        Removal::Replaced(_, node) => Some(node),
        Removal::Emptied(_) | Removal::Singleton { .. } => return Err(HeapErr::BadMap),
    })
}

/// Path-copying persistent `maps:take/2` on a 32-way CHAMP trie returning `(removed_val, new_map)`,
/// or `None` when `key` is absent.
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
    let hash = dream_map_hash64_with_funs(heap, key, atoms.and_then(AtomTable::fun_table));
    if size > MAX_FLATMAP_ARITY + 1 {
        return Ok(match hamt_remove_rec(heap, atoms, root, key, hash, 0)? {
            Removal::Absent => None,
            Removal::Replaced(val, new_root) => Some((val, new_root)),
            Removal::Emptied(_) | Removal::Singleton { .. } => return Err(HeapErr::BadMap),
        });
    }
    let removed_val = match hamt_get_in_heap_with_hash_and_atoms(heap, atoms, root, key, hash) {
        Ok(v) => v,
        Err(HeapErr::BadKey) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut walk = HamtWalk::new();
    let mut pairs = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
    let mut n = 0usize;
    let mut overflow = false;
    walk.next_leaves(heap, root, usize::MAX, |k, v| {
        if !hamt_keys_eq_in_heap_with_atoms(heap, atoms, k, key) {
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
    Singleton {
        removed_val: RawWord,
        rem_key: RawWord,
        rem_val: RawWord,
    },
    Replaced(RawWord, RawWord),
}

fn hamt_remove_rec(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    node: RawWord,
    key: RawWord,
    hash: u64,
    shift: u32,
) -> Result<Removal, HeapErr> {
    let mut kvs_buf = [RawWord::nil(); 2 * HAMT_FANOUT];
    let mut subs_buf = [RawWord::nil(); HAMT_FANOUT];
    let (head_size, mut datamap, mut nodemap, mut kv_len, mut sub_len) = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
            HamtNodeView::Collision { pair_cnt, .. } => {
                let mut kvs = tail
                    .get(2..2 + 2 * pair_cnt)
                    .ok_or(HeapErr::BadMap)?
                    .to_vec();
                let mut found = None;
                for i in 0..pair_cnt {
                    if hamt_keys_eq_in_heap_with_atoms(heap, atoms, kvs[2 * i], key) {
                        found = Some((i, kvs[2 * i + 1]));
                        break;
                    }
                }
                let Some((at, removed_val)) = found else {
                    return Ok(Removal::Absent);
                };
                kvs.drain(2 * at..2 * at + 2);
                return Ok(if kvs.len() == 2 {
                    Removal::Singleton {
                        removed_val,
                        rem_key: kvs[0],
                        rem_val: kvs[1],
                    }
                } else {
                    Removal::Replaced(removed_val, pack_collision_node(heap, &kvs))
                });
            }
            HamtNodeView::Champ {
                is_head,
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
            } => {
                let sz = if is_head {
                    Some(
                        tail.get(1)
                            .and_then(|w| w.as_small())
                            .ok_or(HeapErr::BadMap)?,
                    )
                } else {
                    None
                };
                kvs_buf[..inline_kvs.len()].copy_from_slice(inline_kvs);
                subs_buf[..subnodes.len()].copy_from_slice(subnodes);
                (sz, datamap, nodemap, inline_kvs.len(), subnodes.len())
            }
        }
    };

    let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
    let removed_val = if (datamap & bit) != 0 {
        let data_slot = (datamap & (bit - 1)).count_ones() as usize;
        let kv_off = 2 * data_slot;
        if !hamt_keys_eq_in_heap_with_atoms(heap, atoms, kvs_buf[kv_off], key) {
            return Ok(Removal::Absent);
        }
        let v = kvs_buf[kv_off + 1];
        kvs_buf.copy_within(kv_off + 2..kv_len, kv_off);
        kv_len -= 2;
        datamap &= !bit;
        v
    } else if (nodemap & bit) != 0 {
        let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
        let existing_sub = subs_buf[node_slot];
        match hamt_remove_rec(heap, atoms, existing_sub, key, hash, shift + HAMT_BITS)? {
            Removal::Absent => return Ok(Removal::Absent),
            Removal::Emptied(v) => {
                subs_buf.copy_within(node_slot + 1..sub_len, node_slot);
                sub_len -= 1;
                nodemap &= !bit;
                v
            }
            Removal::Singleton {
                removed_val,
                rem_key,
                rem_val,
            } => {
                // Canonical CHAMP compaction: inline child's sole surviving `(rem_key, rem_val)`
                // into this node's `datamap` and drop `bit` from `nodemap`!
                subs_buf.copy_within(node_slot + 1..sub_len, node_slot);
                sub_len -= 1;
                nodemap &= !bit;

                let data_slot = (datamap & (bit - 1)).count_ones() as usize;
                let kv_off = 2 * data_slot;
                kvs_buf.copy_within(kv_off..kv_len, kv_off + 2);
                kvs_buf[kv_off] = rem_key;
                kvs_buf[kv_off + 1] = rem_val;
                kv_len += 2;
                datamap |= bit;
                removed_val
            }
            Removal::Replaced(v, new_sub) => {
                subs_buf[node_slot] = new_sub;
                v
            }
        }
    } else {
        return Ok(Removal::Absent);
    };

    if let Some(sz) = head_size {
        return Ok(Removal::Replaced(
            removed_val,
            pack_champ_node(
                heap,
                Some(sz - 1),
                datamap,
                nodemap,
                &kvs_buf[..kv_len],
                &subs_buf[..sub_len],
            ),
        ));
    }

    if kv_len == 0 && sub_len == 0 {
        Ok(Removal::Emptied(removed_val))
    } else if kv_len == 2 && sub_len == 0 {
        Ok(Removal::Singleton {
            removed_val,
            rem_key: kvs_buf[0],
            rem_val: kvs_buf[1],
        })
    } else {
        Ok(Removal::Replaced(
            removed_val,
            pack_champ_node(
                heap,
                None,
                datamap,
                nodemap,
                &kvs_buf[..kv_len],
                &subs_buf[..sub_len],
            ),
        ))
    }
}

/// The CHAMP subtrie holding two entries whose hashes agree below `shift`, using a fixed stack
/// chain buffer (`0` `Vec` allocs, `0` `TAG_CONS` leaf allocations).
#[allow(clippy::too_many_arguments)]
fn merge_two_leaves(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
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
    let mut node = if shift >= HAMT_MAX_SHIFT {
        let kvs = if crate::compare::beam_cmp_in_heap_with_atom_table(heap, atoms, k2, k1, true)
            .is_lt()
        {
            [k2, v2, k1, v1]
        } else {
            [k1, v1, k2, v2]
        };
        pack_collision_node(heap, &kvs)
    } else {
        let idx1 = h1.unbounded_shr(shift) & HAMT_MASK;
        let idx2 = h2.unbounded_shr(shift) & HAMT_MASK;
        let datamap = (1u32 << idx1) | (1u32 << idx2);
        let kvs = if idx1 < idx2 {
            [k1, v1, k2, v2]
        } else {
            [k2, v2, k1, v1]
        };
        pack_champ_node(heap, None, datamap, 0, &kvs, &[])
    };
    for &bit in chain[..chain_len].iter().rev() {
        node = pack_champ_node(heap, None, 0, bit, &[], &[node]);
    }
    node
}

/// Allocates a trie node: its header, then its words.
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
// Sliced 32-Way Bulk CHAMP Builder (`HamtBulk`) & Structural Merge (`HamtMerge`)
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
        datamap: u32,
        nodemap: u32,
        inline_pairs: [u32; HAMT_FANOUT],
        inline_len: u8,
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

/// Resumable 32-way bulk CHAMP builder for sliced `maps:from_list/1` and `maps:from_keys/2`.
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
        self.add_with_atoms(heap, None, roots, base, k, v)
    }

    /// [`Self::add`] resolving local closure keys via `AtomTable::fun_table()`.
    pub fn add_with_atoms(
        &mut self,
        heap: &HeapMut<'_>,
        atoms: Option<&AtomTable>,
        roots: &mut ProcWordVec,
        base: usize,
        k: RawWord,
        v: RawWord,
    ) -> Result<(), HeapErr> {
        let hash = dream_map_hash64_with_funs(heap, k, atoms.and_then(AtomTable::fun_table));
        let mut at = self.by_hash.get(&hash).copied().unwrap_or(NO_ENTRY);
        let first = at;
        while at != NO_ENTRY {
            let pair = base + 2 * self.entries[at as usize].pair as usize;
            if hamt_keys_eq_in_heap_with_atoms(heap, atoms, roots[pair], k) {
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

    /// Builds the 32-way CHAMP trie bottom-up in bounded slices of `units` work.
    pub fn build(
        &mut self,
        heap: &mut HeapMut<'_>,
        roots: &mut ProcWordVec,
        base: usize,
        units: u64,
    ) -> Result<Option<RawWord>, HeapErr> {
        self.build_with_atoms(heap, None, roots, base, units)
    }

    /// [`Self::build`] resolving local closure keys via `AtomTable::fun_table()`.
    pub fn build_with_atoms(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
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
        let mut kvs_buf = [RawWord::nil(); 2 * HAMT_FANOUT];
        let mut subs_buf = [RawWord::nil(); HAMT_FANOUT];
        while let Some(task) = self.tasks.pop() {
            if spent >= units {
                self.tasks.push(task);
                return Ok(None);
            }
            match task {
                BulkTask::Assemble {
                    head_size,
                    datamap,
                    nodemap,
                    inline_pairs,
                    inline_len,
                } => {
                    let data_cnt = inline_len as usize;
                    let sub_cnt = nodemap.count_ones() as usize;
                    for (slot, &pair_idx) in inline_pairs[..data_cnt].iter().enumerate() {
                        let p = base + 2 * (pair_idx as usize);
                        kvs_buf[2 * slot] = roots[p];
                        kvs_buf[2 * slot + 1] = roots[p + 1];
                    }
                    let split = roots.len() - sub_cnt;
                    subs_buf[..sub_cnt].copy_from_slice(&roots[split..]);
                    roots.truncate(split);
                    let node = pack_champ_node(
                        heap,
                        head_size.map(|s| s as i64),
                        datamap,
                        nodemap,
                        &kvs_buf[..2 * data_cnt],
                        &subs_buf[..sub_cnt],
                    );
                    roots.push(node);
                    self.leaves += data_cnt as u64;
                    spent += 1;
                }
                BulkTask::Build { shift, start, end } => {
                    spent += (end - start) as u64;
                    if shift >= HAMT_MAX_SHIFT {
                        let pair_cnt = end - start;
                        let mut order: Vec<u32> =
                            self.entries[start..end].iter().map(|e| e.pair).collect();
                        order.sort_by(|&pa, &pb| {
                            let ka = roots[base + 2 * (pa as usize)];
                            let kb = roots[base + 2 * (pb as usize)];
                            crate::compare::beam_cmp_in_heap_with_atom_table(
                                heap, atoms, ka, kb, true,
                            )
                        });
                        let mut coll_kvs = Vec::with_capacity(2 * pair_cnt);
                        for p in order {
                            let off = base + 2 * (p as usize);
                            coll_kvs.push(roots[off]);
                            coll_kvs.push(roots[off + 1]);
                        }
                        self.leaves += pair_cnt as u64;
                        roots.push(pack_collision_node(heap, &coll_kvs));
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

        let mut datamap = 0u32;
        let mut nodemap = 0u32;
        let mut inline_pairs = [0u32; HAMT_FANOUT];
        let mut inline_len = 0usize;
        let mut sub_runs = [(0usize, 0usize); HAMT_FANOUT];
        let mut sub_len = 0usize;

        for b in 0..HAMT_FANOUT {
            match counts[b] {
                0 => {}
                1 => {
                    datamap |= 1u32 << b;
                    inline_pairs[inline_len] = self.entries[start + offsets[b]].pair;
                    inline_len += 1;
                }
                c => {
                    nodemap |= 1u32 << b;
                    sub_runs[sub_len] = (start + offsets[b], start + offsets[b] + c);
                    sub_len += 1;
                }
            }
        }

        self.tasks.push(BulkTask::Assemble {
            head_size: (shift == 0).then_some(end - start),
            datamap,
            nodemap,
            inline_pairs,
            inline_len: inline_len as u8,
        });
        for &(rs, re) in sub_runs[..sub_len].iter().rev() {
            self.tasks.push(BulkTask::Build {
                shift: shift + HAMT_BITS,
                start: rs,
                end: re,
            });
        }
    }
}

#[derive(Clone, Copy)]
struct MergeSide {
    w0: RawWord,
    w1: RawWord,
    is_pair: bool,
    datamap: u32,
    nodemap: u32,
}

#[derive(Clone, Copy)]
enum SideSlot {
    Pair(RawWord, RawWord),
    Subnode(RawWord),
}

impl MergeSide {
    fn from_node(node: RawWord) -> Self {
        Self {
            w0: node,
            w1: RawWord::nil(),
            is_pair: false,
            datamap: 0,
            nodemap: 0,
        }
    }

    fn from_slot(slot: SideSlot) -> Self {
        match slot {
            SideSlot::Pair(k, v) => Self {
                w0: k,
                w1: v,
                is_pair: true,
                datamap: 0,
                nodemap: 0,
            },
            SideSlot::Subnode(n) => Self::from_node(n),
        }
    }

    #[inline]
    fn active_bitmap(&self) -> u32 {
        self.datamap | self.nodemap
    }

    fn slot_at(&self, heap: &HeapMut<'_>, bit: u32) -> Result<SideSlot, HeapErr> {
        if self.is_pair {
            return Ok(SideSlot::Pair(self.w0, self.w1));
        }
        let tail = heap
            .object_tail(self.w0, TAG_BOXED)
            .ok_or(HeapErr::BadMap)?;
        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
            HamtNodeView::Champ {
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
                ..
            } => {
                if (datamap & bit) != 0 {
                    let s = (datamap & (bit - 1)).count_ones() as usize;
                    let pair = inline_kvs.get(2 * s..2 * s + 2).ok_or(HeapErr::BadMap)?;
                    Ok(SideSlot::Pair(pair[0], pair[1]))
                } else if (nodemap & bit) != 0 {
                    let s = (nodemap & (bit - 1)).count_ones() as usize;
                    Ok(SideSlot::Subnode(*subnodes.get(s).ok_or(HeapErr::BadMap)?))
                } else {
                    Err(HeapErr::BadMap)
                }
            }
            HamtNodeView::Collision { .. } => Err(HeapErr::BadMap),
        }
    }

    fn collision_kvs(&self, heap: &HeapMut<'_>) -> Result<Vec<(RawWord, RawWord)>, HeapErr> {
        if self.is_pair {
            return Ok(vec![(self.w0, self.w1)]);
        }
        let tail = heap
            .object_tail(self.w0, TAG_BOXED)
            .ok_or(HeapErr::BadMap)?;
        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
            HamtNodeView::Collision { inline_kvs, .. } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                Ok(pairs.iter().map(|&[k, v]| (k, v)).collect())
            }
            HamtNodeView::Champ { .. } => Err(HeapErr::BadMap),
        }
    }
}

struct MergeFrame {
    a: MergeSide,
    b: MergeSide,
    rbm: u32,
    clash_bit: u32,
    res_datamap: u32,
    res_nodemap: u32,
    mix: u8,
    built_kvs: Vec<RawWord>,
    built_subs: Vec<RawWord>,
}

impl MergeFrame {
    fn new(a: MergeSide, b: MergeSide) -> Self {
        Self {
            a,
            b,
            rbm: 0,
            clash_bit: 0,
            res_datamap: 0,
            res_nodemap: 0,
            mix: 0,
            built_kvs: Vec::new(),
            built_subs: Vec::new(),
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

/// Resumable structural 32-way CHAMP merge (`maps:merge(A, B)` where `B` wins on shared keys).
pub struct HamtMerge {
    frames: Vec<MergeFrame>,
    phase: MergePhase,
    size: i64,
}

impl HamtMerge {
    #[must_use]
    pub fn new(a: RawWord, b: RawWord, size_a: usize, size_b: usize) -> Self {
        Self {
            frames: vec![MergeFrame::new(
                MergeSide::from_node(a),
                MergeSide::from_node(b),
            )],
            phase: MergePhase::Recurse,
            size: (size_a + size_b) as i64,
        }
    }

    /// Heap words held across slices so GC relocates them cleanly.
    pub fn words(&self) -> impl Iterator<Item = RawWord> + '_ {
        self.frames.iter().flat_map(|f| {
            [f.a.w0, f.a.w1, f.b.w0, f.b.w1]
                .into_iter()
                .chain(f.built_kvs.iter().copied())
                .chain(f.built_subs.iter().copied())
        })
    }

    /// Writes back relocated words in [`Self::words`] order.
    pub fn set_words(&mut self, mut words: &[RawWord]) {
        for f in &mut self.frames {
            let kv_n = f.built_kvs.len();
            let sub_n = f.built_subs.len();
            let (head, rest) = words.split_at(4 + kv_n + sub_n);
            f.a.w0 = head[0];
            f.a.w1 = head[1];
            f.b.w0 = head[2];
            f.b.w1 = head[3];
            f.built_kvs.copy_from_slice(&head[4..4 + kv_n]);
            f.built_subs.copy_from_slice(&head[4 + kv_n..]);
            words = rest;
        }
    }

    /// Runs up to `iterations` structural merge steps.
    pub fn run(
        &mut self,
        heap: &mut HeapMut<'_>,
        iterations: u64,
    ) -> Result<(MergeSlice, u64), HeapErr> {
        self.run_with_atoms(heap, None, iterations)
    }

    /// [`Self::run`] resolving local closure keys via `AtomTable::fun_table()`.
    pub fn run_with_atoms(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
        iterations: u64,
    ) -> Result<(MergeSlice, u64), HeapErr> {
        let mut left = iterations;
        let mut res: Option<RawWord> = None;
        if self.phase == MergePhase::Recurse {
            res = self.classify(heap, atoms)?;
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
                    parent.res_nodemap |= parent.clash_bit;
                    parent.built_subs.push(r);
                    parent.mix |= child.mix;
                } else if lvl < HAMT_MAX_LEVEL {
                    let top = self.top()?;
                    top.built_kvs.clear();
                    top.built_subs.clear();
                    top.res_datamap = 0;
                    top.res_nodemap = 0;
                    top.rbm = top.a.active_bitmap() | top.b.active_bitmap();
                } else {
                    res = Some(self.merge_collision(heap, atoms)?);
                    self.top()?.mix = 3;
                    continue;
                }
                if left == 0 {
                    self.phase = MergePhase::Resume;
                    return Ok((MergeSlice::Paused, iterations));
                }
                left = left.saturating_sub(1);
            }
            resume = false;
            let mut size_delta = 0i64;
            let mut clash = None;
            {
                let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
                let abm = top.a.active_bitmap();
                let bbm = top.b.active_bitmap();
                while top.rbm != 0 {
                    let bit = top.rbm & top.rbm.wrapping_neg();
                    top.rbm ^= bit;
                    left = left.saturating_sub(1);
                    match ((abm & bit) != 0, (bbm & bit) != 0) {
                        (true, false) => {
                            match top.a.slot_at(heap, bit)? {
                                SideSlot::Pair(k, v) => {
                                    top.res_datamap |= bit;
                                    top.built_kvs.extend_from_slice(&[k, v]);
                                }
                                SideSlot::Subnode(sub) => {
                                    top.res_nodemap |= bit;
                                    top.built_subs.push(sub);
                                }
                            }
                            top.mix |= 1;
                        }
                        (false, true) => {
                            match top.b.slot_at(heap, bit)? {
                                SideSlot::Pair(k, v) => {
                                    top.res_datamap |= bit;
                                    top.built_kvs.extend_from_slice(&[k, v]);
                                }
                                SideSlot::Subnode(sub) => {
                                    top.res_nodemap |= bit;
                                    top.built_subs.push(sub);
                                }
                            }
                            top.mix |= 2;
                        }
                        (true, true) => {
                            let sa = top.a.slot_at(heap, bit)?;
                            let sb = top.b.slot_at(heap, bit)?;
                            if let (SideSlot::Pair(ka, va), SideSlot::Pair(kb, vb)) = (sa, sb)
                                && hamt_keys_eq_in_heap_with_atoms(heap, atoms, ka, kb)
                            {
                                size_delta -= 1;
                                top.res_datamap |= bit;
                                top.built_kvs.extend_from_slice(&[kb, vb]);
                                if ka != kb || va != vb {
                                    top.mix |= 2;
                                }
                                continue;
                            }
                            top.clash_bit = bit;
                            clash = Some(MergeFrame::new(
                                MergeSide::from_slot(sa),
                                MergeSide::from_slot(sb),
                            ));
                            break;
                        }
                        (false, false) => {}
                    }
                }
            }
            self.size += size_delta;
            if let Some(frame) = clash {
                self.frames.push(frame);
                res = self.classify(heap, atoms)?;
                continue;
            }
            res = Some(self.finish_node(heap)?);
        }
    }

    fn top(&mut self) -> Result<&mut MergeFrame, HeapErr> {
        self.frames.last_mut().ok_or(HeapErr::BadMap)
    }

    fn classify(
        &mut self,
        heap: &HeapMut<'_>,
        atoms: Option<&AtomTable>,
    ) -> Result<Option<RawWord>, HeapErr> {
        let lvl = self.frames.len() - 1;
        let mut size = self.size;
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        if !top.a.is_pair && !top.b.is_pair && top.a.w0 == top.b.w0 {
            size -= subtree_size(heap, top.b.w0)? as i64;
            self.size = size;
            return Ok(Some(top.a.w0));
        }
        classify_side(heap, atoms, &mut top.a, lvl)?;
        classify_side(heap, atoms, &mut top.b, lvl)?;
        Ok(None)
    }

    fn merge_collision(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
    ) -> Result<RawWord, HeapErr> {
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        let la = top.a.collision_kvs(heap)?;
        let lb = top.b.collision_kvs(heap)?;
        let (mut ia, mut ib) = (0, 0);
        let mut merged = Vec::with_capacity(2 * (la.len() + lb.len()));
        while ia < la.len() && ib < lb.len() {
            let (ka, va) = la[ia];
            let (kb, vb) = lb[ib];
            let cmp = crate::compare::beam_cmp_in_heap_with_atom_table(heap, atoms, ka, kb, true);
            if cmp.is_lt() {
                merged.extend_from_slice(&[ka, va]);
                ia += 1;
            } else {
                merged.extend_from_slice(&[kb, vb]);
                ib += 1;
                if cmp.is_eq() {
                    ia += 1;
                    self.size -= 1;
                }
            }
        }
        for &(k, v) in &la[ia..] {
            merged.extend_from_slice(&[k, v]);
        }
        for &(k, v) in &lb[ib..] {
            merged.extend_from_slice(&[k, v]);
        }
        Ok(pack_collision_node(heap, &merged))
    }

    fn finish_node(&mut self, heap: &mut HeapMut<'_>) -> Result<RawWord, HeapErr> {
        let lvl = self.frames.len() - 1;
        let size = self.size;
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        Ok(match top.mix {
            0 | 1 if !top.a.is_pair => top.a.w0,
            2 if !top.b.is_pair => top.b.w0,
            _ => pack_champ_node(
                heap,
                (lvl == 0).then_some(size),
                top.res_datamap,
                top.res_nodemap,
                &top.built_kvs,
                &top.built_subs,
            ),
        })
    }
}

fn classify_side(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    side: &mut MergeSide,
    lvl: usize,
) -> Result<(), HeapErr> {
    if side.is_pair {
        if lvl < HAMT_MAX_LEVEL {
            let hash =
                dream_map_hash64_with_funs(heap, side.w0, atoms.and_then(AtomTable::fun_table));
            let bit = 1u32 << ((hash.unbounded_shr((HAMT_BITS as usize * lvl) as u32)) & HAMT_MASK);
            side.datamap = bit;
            side.nodemap = 0;
        } else {
            side.datamap = 0;
            side.nodemap = 0;
        }
        return Ok(());
    }
    let tail = heap
        .object_tail(side.w0, TAG_BOXED)
        .ok_or(HeapErr::BadMap)?;
    match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
        HamtNodeView::Champ {
            datamap, nodemap, ..
        } => {
            side.datamap = datamap;
            side.nodemap = nodemap;
        }
        HamtNodeView::Collision { .. } => {
            side.datamap = 0;
            side.nodemap = 0;
        }
    }
    Ok(())
}

fn subtree_size(heap: &HeapMut<'_>, node: RawWord) -> Result<usize, HeapErr> {
    let mut size = 0;
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        let tail = heap.object_tail(cur, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
            HamtNodeView::Champ {
                inline_kvs,
                subnodes,
                ..
            } => {
                size += inline_kvs.len() / 2;
                stack.extend_from_slice(subnodes);
            }
            HamtNodeView::Collision { pair_cnt, .. } => {
                size += pair_cnt;
            }
        }
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{alloc_binary_raw, alloc_sub_bin_raw};
    use crate::flatmap::{alloc_flatmap_pairs_raw, flatmap_or_hamt_get_in_heap};
    use crate::region::RegionOwner;
    use crate::term_size::{TermWords, dream_term_words};
    use dreamvm_core_word::{SPACE_LITERAL, TAG_BOXED};

    fn same_trie(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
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
        match (decode_hamt_node(ta), decode_hamt_node(tb)) {
            (
                Some(HamtNodeView::Champ {
                    is_head: ha,
                    datamap: da,
                    nodemap: na,
                    inline_kvs: kva,
                    subnodes: sa,
                }),
                Some(HamtNodeView::Champ {
                    is_head: hb,
                    datamap: db,
                    nodemap: nb,
                    inline_kvs: kvb,
                    subnodes: sb,
                }),
            ) => {
                if ha != hb || da != db || na != nb {
                    return false;
                }
                if ha && ta.get(1) != tb.get(1) {
                    return false;
                }
                let kvs_eq = kva
                    .iter()
                    .zip(kvb)
                    .all(|(&x, &y)| hamt_keys_eq_in_heap(heap, x, y));
                let kva_owned = kva.to_vec();
                let kvb_owned = kvb.to_vec();
                let sa_owned = sa.to_vec();
                let sb_owned = sb.to_vec();
                let _ = kvs_eq;
                kva_owned
                    .iter()
                    .zip(&kvb_owned)
                    .all(|(&x, &y)| hamt_keys_eq_in_heap(heap, x, y))
                    && sa_owned
                        .iter()
                        .zip(&sb_owned)
                        .all(|(&x, &y)| same_trie(heap, x, y))
            }
            (
                Some(HamtNodeView::Collision {
                    pair_cnt: pa,
                    inline_kvs: kva,
                }),
                Some(HamtNodeView::Collision {
                    pair_cnt: pb,
                    inline_kvs: kvb,
                }),
            ) => {
                if pa != pb {
                    return false;
                }
                let kva_owned = kva.to_vec();
                let kvb_owned = kvb.to_vec();
                kva_owned
                    .iter()
                    .zip(&kvb_owned)
                    .all(|(&x, &y)| hamt_keys_eq_in_heap(heap, x, y))
            }
            _ => false,
        }
    }

    fn trie_of(heap: &mut HeapMut<'_>, keys: impl Iterator<Item = i64>) -> RawWord {
        let mut trie = alloc_empty_hamt_raw(heap);
        for k in keys {
            trie = hamt_insert_raw(heap, trie, RawWord::small(k), RawWord::small(-k)).unwrap();
        }
        trie
    }

    #[test]
    fn champ_eliminates_all_cons_leaves_and_packs_pairs_compactly() {
        let mut owner = RegionOwner::with_capacity(1 << 20, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                for &n in &[64usize, 256, 1_000] {
                    let trie = trie_of(heap, 1..=(n as i64));
                    let words = dream_term_words(heap, trie, TermWords::Flat, usize::MAX);
                    // Legacy Cons-leaf HAMT required `>= 3.2 * n` words (`2 * n` Cons words +
                    // `>= 1.2 * n` pointer/header words); CHAMP stores `(K, V)` inline (`~2.2 * n` words)
                    // with ZERO `TAG_CONS` allocations!
                    assert!(
                        words <= 2 * n + (n * 7) / 8 + 8,
                        "expected compact CHAMP layout for n={n}, got {words} words"
                    );
                    let mut stack = vec![trie];
                    while let Some(node) = stack.pop() {
                        assert_ne!(node.tag(), TAG_CONS);
                        let tail = heap.object_tail(node, TAG_BOXED).unwrap();
                        match decode_hamt_node(tail).unwrap() {
                            HamtNodeView::Champ {
                                inline_kvs,
                                subnodes,
                                ..
                            } => {
                                for &w in inline_kvs {
                                    assert_ne!(w.tag(), TAG_CONS);
                                }
                                stack.extend_from_slice(subnodes);
                            }
                            HamtNodeView::Collision { inline_kvs, .. } => {
                                for &w in inline_kvs {
                                    assert_ne!(w.tag(), TAG_CONS);
                                }
                            }
                        }
                    }
                }
            })
            .unwrap();
    }

    #[test]
    fn binary_hashes_match_across_heap_bin_refc_bin_and_sub_bin() {
        let mut owner = RegionOwner::with_capacity(4096, 512);
        owner
            .with_heap_mut(|heap| {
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

                let pos0 = heap.alloc_float(0.0);
                let neg0 = heap.alloc_float(-0.0);
                assert_ne!(dream_map_hash64(heap, pos0), dream_map_hash64(heap, neg0));
            })
            .unwrap();
    }

    #[test]
    fn literal_backed_sub_bin_windows_hash_like_equivalent_binaries() {
        let payload: Vec<u8> = (0..200u8)
            .map(|i| i.wrapping_mul(31).wrapping_add(7))
            .collect();
        // A >64-byte `HDR_HEAP_BIN` packed directly into the literal space, as
        // the literal loader and the persistent-term pool store large binaries.
        let mut words = vec![RawWord::heap_bin_header(payload.len())];
        for chunk in payload.as_chunks::<8>().0 {
            words.push(RawWord(u64::from_le_bytes(*chunk)));
        }
        if let Some(rest) = payload.chunks(8).last()
            && !payload.len().is_multiple_of(8)
        {
            let mut tail = [0u8; 8];
            tail[..rest.len()].copy_from_slice(rest);
            words.push(RawWord(u64::from_le_bytes(tail)));
        }
        let lit: &'static [RawWord] = Box::leak(words.into_boxed_slice());
        let snapshot = crate::literal_pool::LiteralSnapshot::from_static_words(lit);
        let mut owner = RegionOwner::with_literals(4096, 512, snapshot);
        owner
            .with_heap_mut(|heap| {
                let lit_bin = RawWord::direct(TAG_BOXED, SPACE_LITERAL, 0);
                let lit_aligned = alloc_sub_bin_raw(heap, 0, 0, lit_bin, 17, 13).unwrap();
                let lit_shifted = alloc_sub_bin_raw(heap, 0, 3, lit_bin, 9, 30).unwrap();
                let lit_bits = alloc_sub_bin_raw(heap, 5, 3, lit_bin, 9, 3).unwrap();

                let refc = alloc_binary_raw(heap, &payload);
                let refc_aligned = alloc_sub_bin_raw(heap, 0, 0, refc, 17, 13).unwrap();
                let refc_shifted = alloc_sub_bin_raw(heap, 0, 3, refc, 9, 30).unwrap();
                let refc_bits = alloc_sub_bin_raw(heap, 5, 3, refc, 9, 3).unwrap();

                let aligned = &payload[17..30];
                assert_eq!(
                    dream_map_hash64(heap, lit_aligned),
                    binary_key_hash(aligned)
                );
                assert_eq!(
                    dream_map_hash64(heap, refc_aligned),
                    binary_key_hash(aligned)
                );
                let plain_aligned = alloc_binary_raw(heap, aligned);
                assert_eq!(
                    dream_map_hash64(heap, plain_aligned),
                    binary_key_hash(aligned)
                );

                let mut shifted = Vec::with_capacity(30);
                for i in 0..30 {
                    let lo = payload[9 + i];
                    let hi = payload[10 + i];
                    shifted.push((lo << 3) | (hi >> 5));
                }
                assert_eq!(
                    dream_map_hash64(heap, lit_shifted),
                    binary_key_hash(&shifted)
                );
                assert_eq!(
                    dream_map_hash64(heap, refc_shifted),
                    binary_key_hash(&shifted)
                );
                assert_eq!(
                    dream_map_hash64(heap, lit_bits),
                    dream_map_hash64(heap, refc_bits)
                );

                // A trie keyed by the literal-backed window resolves through an
                // exact-equal plain binary key, and the reverse.
                let mut trie = alloc_empty_hamt_raw(heap);
                for k in 0..40i64 {
                    trie =
                        hamt_insert_raw(heap, trie, RawWord::small(k), RawWord::small(-k)).unwrap();
                }
                let with_lit = hamt_insert_raw(heap, trie, lit_aligned, RawWord::small(7)).unwrap();
                assert_eq!(
                    hamt_get_in_heap(heap, with_lit, plain_aligned).unwrap(),
                    RawWord::small(7)
                );
                let with_plain =
                    hamt_insert_raw(heap, trie, plain_aligned, RawWord::small(9)).unwrap();
                assert_eq!(
                    hamt_get_in_heap(heap, with_plain, lit_aligned).unwrap(),
                    RawWord::small(9)
                );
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

                // Bulk builder produces the exact same canonical CHAMP trie as incremental insert!
                let mut roots = ProcWordVec::new_in(crate::OriginAlloc::new());
                let mut bulk = HamtBulk::new();
                for k in 1..=300i64 {
                    bulk.add(heap, &mut roots, 0, RawWord::small(k), RawWord::small(-k))
                        .unwrap();
                }
                let bulk_built = bulk.build(heap, &mut roots, 0, u64::MAX).unwrap().unwrap();
                assert!(same_trie(heap, full, bulk_built));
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
                let mut h = alloc_empty_hamt_raw(heap);
                for k in 0..40i64 {
                    h = hamt_insert_raw(heap, h, RawWord::small(k), RawWord::small(k)).unwrap();
                }

                let before_absent = heap.young_top;
                assert_eq!(
                    hamt_update_existing_raw(heap, h, RawWord::small(999), RawWord::small(1))
                        .unwrap(),
                    None
                );
                assert_eq!(heap.young_top, before_absent);

                let before_same = heap.young_top;
                assert_eq!(
                    hamt_update_existing_raw(heap, h, RawWord::small(0), RawWord::small(0))
                        .unwrap(),
                    Some(h)
                );
                assert_eq!(heap.young_top, before_same);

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

                let before_miss = heap.young_top;
                assert_eq!(
                    hamt_take_raw(heap, updated, RawWord::small(999)).unwrap(),
                    None
                );
                assert_eq!(heap.young_top, before_miss);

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
