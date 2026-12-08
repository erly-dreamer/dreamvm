//! Large map (`HDR_HAMT_NODE`): a 32-way dual-bitmap **CHAMP** (Compressed Hash-Array Mapped
//! Prefix-tree) keyed by DREAM's zero-transcode 64-bit value hash (`dream_map_hash64`), consuming
//! 5 hash bits per level (`13` CHAMP levels + inline collision nodes).
//!
//! Layout (Cheney-GC, `OverflowScratch`, literal-loader, and JIT `map_size` compatible;
//! **zero `TAG_CONS` leaf allocations**):
//! - **Head CHAMP node** (`2 + 2 * data_cnt` words when pure data, `3 + 2 * data_cnt + node_cnt`
//!   when branching):
//!   `[champ_header(true, datamap, nodemap), small(size), (champ_meta_word(nodemap) when nodemap != 0), k_0, v_0, .., sub_0, ..]`
//! - **Inner CHAMP node** (`1 + 2 * data_cnt` words when pure data, `2 + 2 * data_cnt + node_cnt`
//!   when branching):
//!   `[champ_header(false, datamap, nodemap), (champ_meta_word(nodemap) when nodemap != 0), k_0, v_0, .., sub_0, ..]`
//! - **Inline Collision node** (`2 + 2 * pair_cnt` words, `shift >= 65`):
//!   `[champ_collision_header(pair_cnt), champ_collision_meta_word(pair_cnt), k_0, v_0, ..]`
//!
//! A canonical key path visits at most `13` bitmap nodes (the root plus 12 child steps) and a
//! terminal collision node, so `HAMT_MAX_PATH = 14` bounds nodes per path (`13` edges), while
//! `CHAMP_MAX_BODY_WORDS` bounds the storage of any single bitmap node. The two layout diagrams
//! above are the canonical shapes this module produces and the only ones its mutators accept.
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
use crate::compare::{FunKey, WordSrc};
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

/// The most trie nodes on one head-to-leaf path: 13 bitmap nodes plus a terminal collision
/// node (`13` child edges).
pub const HAMT_MAX_PATH: usize = 14;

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
/// Pure-data nodes (`nodemap == 0`) omit the `meta` word completely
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

/// Decodes a CHAMP or inline-collision `HDR_HAMT_NODE` from its boxed slice (`tail[0] == hdr`),
/// validating only this node's local frame invariants: the header marker, payload span, metadata
/// kind, disjoint data/node bitmaps, and declared extents against the payload. Head cardinality,
/// key ordering and uniqueness, child routing coherence, and graph acyclicity are separate
/// proofs the caller owns.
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

/// Depth-first walk over the nodes of a large map, reading each node once.
///
/// [`Self::next_pairs`] yields one node's inline `[k_0, v_0, k_1, v_1, ..]` words at a
/// time, a node before its children. The walk keeps each open node's unvisited children
/// as a borrowed slice, one per level, so it neither recurses nor allocates. A path
/// deeper than [`HAMT_MAX_PATH`] is malformed, which also ends a walk of a cyclic graph.
pub struct HamtDfs<'s, S> {
    src: &'s S,
    open: [&'s [RawWord]; HAMT_MAX_PATH],
    depth: usize,
}

impl<'s, S: RawWordSource> HamtDfs<'s, S> {
    /// A walk of the trie under `root`, which may be any locally decodable node.
    #[must_use]
    pub fn new(src: &'s S, root: &'s RawWord) -> Self {
        let mut open: [&[RawWord]; HAMT_MAX_PATH] = [&[]; HAMT_MAX_PATH];
        open[0] = core::slice::from_ref(root);
        Self {
            src,
            open,
            depth: 1,
        }
    }

    /// The next node's inline pairs (an even number of words, possibly none), or
    /// `Ok(None)` once every node is visited.
    ///
    /// # Errors
    ///
    /// [`HeapErr::BadMap`] at a node that cannot be read or decoded. Earlier nodes have
    /// already been yielded.
    pub fn next_pairs(&mut self) -> Result<Option<&'s [RawWord]>, HeapErr> {
        while let Some(level) = self.depth.checked_sub(1) {
            let Some((&node, rest)) = self.open[level].split_first() else {
                self.depth = level;
                continue;
            };
            self.open[level] = rest;
            let src = self.src;
            let tail = src.read_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
            let (inline_kvs, subnodes) = match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
                HamtNodeView::Champ {
                    inline_kvs,
                    subnodes,
                    ..
                } => (inline_kvs, subnodes),
                HamtNodeView::Collision { inline_kvs, .. } => (inline_kvs, &[][..]),
            };
            if !subnodes.is_empty() {
                *self.open.get_mut(self.depth).ok_or(HeapErr::BadMap)? = subnodes;
                self.depth += 1;
            }
            return Ok(Some(inline_kvs));
        }
        Ok(None)
    }
}

/// Visits every `(key, val)` pair in `root` in [`HamtDfs`] order, returning `None` if
/// `root` or any reachable subnode is malformed. The visitor runs as nodes are decoded, so
/// a malformed descendant can deliver a strict prefix before `None`.
pub fn for_each_hamt_pair_raw(
    src: &impl RawWordSource,
    root: RawWord,
    mut visit: impl FnMut(RawWord, RawWord),
) -> Option<()> {
    let mut walk = HamtDfs::new(src, &root);
    while let Some(kvs) = walk.next_pairs().ok()? {
        for &[k, v] in kvs.as_chunks::<2>().0 {
            visit(k, v);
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

/// 64-bit SplitMix finalizer: full avalanche across all 64 bits via three shift/XOR rounds
/// and two multiplies.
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

/// Zero-transcode 64-bit value hash for DREAM's 32-way CHAMP `HAMT`. `=:=` terms hash
/// alike when `funs` is the VM's fun table, which identifies a loaded fun with its decoded copy.
/// A nested map whose graph fails mid-traversal (possible only for a corrupt source, never a
/// canonical producer) hashes the pairs decoded before the failure instead of erroring.
#[inline]
pub fn dream_map_hash64(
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
                                let key = FunKey::of(WordSrc(src), tail, funs);
                                key.hash_words(|w| state = mix_step(state, w));
                                for &e in key.env().iter().rev() {
                                    stack.push(HashWork::Term(e));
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
                                state = mix_step(state, HASH_TAG_EXT_ID);
                                if let Some((slot, ids, _)) =
                                    dreamvm_core_word::erly_bridge::external_ref_parts(tail)
                                {
                                    // `=:=` references hash alike whichever id count they carry.
                                    state = mix_step(state, u64::from(slot.0));
                                    for id in ids {
                                        state = mix_step(state, u64::from(id));
                                    }
                                } else {
                                    let total = crate::region::decode_header_layout(hdr)
                                        .map_or(1, |l| l.total_words);
                                    state = mix_step(state, hdr);
                                    if let Some(words) = tail.get(1..total) {
                                        for &w in words {
                                            state = mix_step(state, w.0);
                                        }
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

/// Inline CHAMP lookup of a key by `=:=` in a large map, resolving head inline `(K, V)` pairs
/// without chasing a `TAG_CONS` leaf pointer.
#[inline(always)]
pub fn hamt_get<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    map: BrandWord<'turn>,
    key: BrandWord<'turn>,
) -> Option<BrandWord<'turn>> {
    let tail = read.object_slice(map.raw(), TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & 0x1FF) != CHAMP_HEAD_LOW9 {
        return None;
    }
    let funs = atoms.and_then(AtomTable::fun_table);
    let hash = if key.raw().tag() == TAG_OVERFLOW {
        cold_path();
        dream_map_hash64(&read.objects(), key.raw(), funs)
    } else {
        dream_map_hash64(read, key.raw(), funs)
    };
    let bit = 1u32 << (hash & HAMT_MASK);
    let datamap = (hdr >> 32) as u32;
    let kv_words = 2 * (datamap.count_ones() as usize);
    let has_meta = usize::from(RawWord::hamt_child_len(hdr) != kv_words);
    if (datamap & bit) != 0 {
        let slot = (datamap & (bit - 1)).count_ones() as usize;
        let kv_idx = 2 + has_meta + 2 * slot;
        let pair = tail.get(kv_idx..kv_idx + 2)?;
        return if hamt_keys_eq(read, atoms, pair[0], key.raw()) {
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

/// Exact key equality: equal words win immediately (immediates and the same boxed
/// coordinate twice); distinct boxed keys, including tuples and conses, compare
/// structurally by `=:=`.
#[inline(always)]
fn hamt_keys_eq(
    read: &TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if a == b {
        return true;
    }
    if a.tag() == TAG_OVERFLOW || b.tag() == TAG_OVERFLOW {
        cold_path();
        return crate::compare::beam_eq_exact_in_source(&read.objects(), atoms, a, b);
    }
    ((a.0 | b.0) & 0b110) != 0 && crate::term_cmp::term_eq_exact(read, atoms, a, b)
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
        let tail = read.object_slice(node, TAG_BOXED)?;
        match decode_hamt_node(tail)? {
            HamtNodeView::Collision { inline_kvs, .. } => {
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k, v] in pairs {
                    if hamt_keys_eq(read, atoms, k, target_key) {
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
                    return hamt_keys_eq(read, atoms, pair[0], target_key).then_some(pair[1]);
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

/// CHAMP lookup of a key by `=:=` inside a `HeapMut` (supports `Young`, `Old`, `Literal`,
/// and `OverflowScratch`).
pub fn hamt_get_in_heap(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = dream_map_hash64(heap, target_key, atoms.and_then(AtomTable::fun_table));
    hamt_get_in_heap_with_hash(heap, atoms, map_raw, target_key, hash)
}

#[inline(always)]
pub(crate) fn hamt_keys_eq_in_heap(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if ((a.0 | b.0) & 0b110) == 0 {
        a == b
    } else {
        crate::compare::beam_eq_exact_in_heap(heap, atoms, a, b)
    }
}

/// [`hamt_get_in_heap`] with the key's precomputed [`dream_map_hash64`].
///
/// Starts the descent at `node`, which may be any locally decodable CHAMP or collision node
/// coordinate, not just a trie head; a caller starting from a map word owns the head-marker
/// check (the branded [`hamt_get`] entry performs it). Route depth beyond the 13-level
/// shift bound reports [`HeapErr::BadKey`].
pub fn hamt_get_in_heap_with_hash(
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
                    if hamt_keys_eq_in_heap(heap, atoms, k, target_key) {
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
                    return if hamt_keys_eq_in_heap(heap, atoms, pair[0], target_key) {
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
// Binary-Key Map Lookup (`map_get_binary_in_turn`)
// ============================================================================

use crate::binary::{MapLookupErr, binary_eq_bytes};

/// Looks up a binary key `key` in the map at `map_raw`, returning the associated
/// value or `Ok(None)` when absent.
pub fn map_get_binary_in_turn(
    read: &TurnRead<'_, '_>,
    map_raw: RawWord,
    key: &[u8],
) -> Result<Option<RawWord>, MapLookupErr> {
    let Some(tail) = read.object_slice(map_raw, TAG_BOXED) else {
        if map_raw.tag() == TAG_BOXED
            || map_raw
                .as_overflow_ref()
                .is_some_and(|(t, _)| t == TAG_BOXED)
        {
            return Err(MapLookupErr::Corrupt);
        }
        return Err(MapLookupErr::NotAMap);
    };
    let hdr = tail.first().ok_or(MapLookupErr::Corrupt)?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => map_get_binary_flatmap(read, tail, key),
        HDR_HAMT_NODE => map_get_binary_hamt(read, tail, hdr, key),
        _ => Err(MapLookupErr::NotAMap),
    }
}

fn map_get_binary_flatmap(
    read: &TurnRead<'_, '_>,
    tail: &[RawWord],
    key: &[u8],
) -> Result<Option<RawWord>, MapLookupErr> {
    let hdr = tail[0].0;
    let arity = RawWord::header_payload(hdr);
    if arity == 0 {
        let keys_word = *tail.get(1).ok_or(MapLookupErr::Corrupt)?;
        if keys_word != RawWord::EMPTY_TUPLE {
            return Err(MapLookupErr::Corrupt);
        }
        return Ok(None);
    }
    if arity > MAX_FLATMAP_ARITY {
        return Err(MapLookupErr::Corrupt);
    }
    let keys_word = *tail.get(1).ok_or(MapLookupErr::Corrupt)?;
    let keys_tail = read
        .object_slice(keys_word, TAG_TUPLE)
        .ok_or(MapLookupErr::Corrupt)?;
    let keys_hdr = keys_tail.first().ok_or(MapLookupErr::Corrupt)?.0;
    if (keys_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(keys_hdr) != arity {
        return Err(MapLookupErr::Corrupt);
    }
    let keys = keys_tail.get(1..1 + arity).ok_or(MapLookupErr::Corrupt)?;
    let vals = tail.get(2..2 + arity).ok_or(MapLookupErr::Corrupt)?;
    for (idx, &k) in keys.iter().enumerate() {
        if binary_eq_bytes(read, k, key)? {
            return Ok(Some(vals[idx]));
        }
    }
    Ok(None)
}

fn map_get_binary_hamt(
    read: &TurnRead<'_, '_>,
    head_tail: &[RawWord],
    head_hdr: u64,
    key: &[u8],
) -> Result<Option<RawWord>, MapLookupErr> {
    if (head_hdr & 0x1FF) != CHAMP_HEAD_LOW9 {
        return Err(MapLookupErr::Corrupt);
    }
    if hamt_head_size(head_tail).is_none() {
        return Err(MapLookupErr::Corrupt);
    }
    let view = decode_hamt_node(head_tail).ok_or(MapLookupErr::Corrupt)?;
    let HamtNodeView::Champ {
        datamap,
        nodemap,
        inline_kvs,
        subnodes,
        ..
    } = view
    else {
        return Err(MapLookupErr::Corrupt);
    };
    let hash = binary_key_hash(key);
    let bit = 1u32 << (hash & HAMT_MASK);
    if (datamap & bit) != 0 {
        let slot = (datamap & (bit - 1)).count_ones() as usize;
        let pair = inline_kvs
            .get(2 * slot..2 * slot + 2)
            .ok_or(MapLookupErr::Corrupt)?;
        return if binary_eq_bytes(read, pair[0], key)? {
            Ok(Some(pair[1]))
        } else {
            Ok(None)
        };
    }
    if (nodemap & bit) == 0 {
        return Ok(None);
    }
    let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
    let subnode = *subnodes.get(node_slot).ok_or(MapLookupErr::Corrupt)?;
    map_get_binary_hamt_deeper(read, subnode, key, hash, HAMT_BITS)
}

fn map_get_binary_hamt_deeper(
    read: &TurnRead<'_, '_>,
    mut node: RawWord,
    key: &[u8],
    hash: u64,
    mut shift: u32,
) -> Result<Option<RawWord>, MapLookupErr> {
    loop {
        let tail = read
            .object_slice(node, TAG_BOXED)
            .ok_or(MapLookupErr::Corrupt)?;
        let view = decode_hamt_node(tail).ok_or(MapLookupErr::Corrupt)?;
        match view {
            HamtNodeView::Collision { inline_kvs, .. } => {
                if shift < HAMT_MAX_SHIFT {
                    return Err(MapLookupErr::Corrupt);
                }
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k, v] in pairs {
                    if binary_eq_bytes(read, k, key)? {
                        return Ok(Some(v));
                    }
                }
                return Ok(None);
            }
            HamtNodeView::Champ {
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
                ..
            } => {
                if shift >= HAMT_MAX_SHIFT {
                    return Err(MapLookupErr::Corrupt);
                }
                let bit = 1u32 << (hash.unbounded_shr(shift) & HAMT_MASK);
                if (datamap & bit) != 0 {
                    let slot = (datamap & (bit - 1)).count_ones() as usize;
                    let pair = inline_kvs
                        .get(2 * slot..2 * slot + 2)
                        .ok_or(MapLookupErr::Corrupt)?;
                    return if binary_eq_bytes(read, pair[0], key)? {
                        Ok(Some(pair[1]))
                    } else {
                        Ok(None)
                    };
                }
                if (nodemap & bit) == 0 {
                    return Ok(None);
                }
                let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
                node = *subnodes.get(node_slot).ok_or(MapLookupErr::Corrupt)?;
                shift += HAMT_BITS;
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
/// level-13 collision bucket index inside a compact `u128` path. The path encoding is internal
/// to this crate: only [`Self::settle`] and [`Self::at_path`] produce and consume it, and it is
/// only meaningful for the same logical trie layout in the same direction. A default (all-zero)
/// path restarts at the trie's first entry in the walk's direction; [`Self::path`] names the
/// pair a settled walk stopped on and does not itself check [`Self::is_done`].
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
    ///
    /// Reads only the fields down to the pair the walk settles on: the 13 five-bit slot
    /// fields, then, on a level-13 collision bucket, one full `u32` step. Path bits above
    /// the settled pair are ignored, so a path recorded for an earlier (shallower) leaf
    /// keeps resolving to that leaf.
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

    /// Encodes the walk's settled position as a compact `u128` path. Bits above the
    /// settled pair's fields stay zero; [`Self::at_path`] ignores them.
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

/// Allocates a large map from unique `(key, value)` pairs, ordering collision buckets in
/// term order.
pub fn alloc_hamt_from_pairs(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    pairs: &[(RawWord, RawWord)],
) -> RawWord {
    crate::etf_wire::build_hamt_in_heap(heap, atoms, pairs)
}

/// An upper bound on the heap words [`alloc_hamt_from_pairs`] writes for distinct keys with
/// these [`dream_map_hash64`] hashes. Reorders and overwrites `hashes`.
///
/// Keys whose hashes share `n` leading five-bit digits sit under a chain of `n` nodes below
/// the head, so the bound depends on the hashes and not only on how many there are.
pub fn hamt_words_bound(hashes: &mut [u64]) -> usize {
    // The trie consumes a hash from its low bits. Reversed and sorted, the hashes under any
    // one node are neighbours.
    for hash in hashes.iter_mut() {
        *hash = hash.reverse_bits();
    }
    hashes.sort_unstable();
    let mut nodes = 0usize;
    let mut open = 0usize;
    for &[a, b] in hashes.array_windows::<2>() {
        let shared = if a == b {
            HAMT_MAX_LEVEL
        } else {
            ((a ^ b).leading_zeros() / HAMT_BITS) as usize
        };
        nodes += shared.saturating_sub(open);
        open = shared;
    }
    // The head is a header, size and metadata word. Every other node is a header, at most one
    // metadata word, and the pointer its parent holds.
    3 + 2 * hashes.len() + 3 * nodes
}

// ============================================================================
// Zero-`Vec` Path-Copying CHAMP Insert, Update, & Canonical Remove (`O(log_32 N)`)
// ============================================================================

/// Path-copying insert of `key => val` into a large map, replacing a `=:=` key.
///
/// Assumes `root` is a canonical trie this module produced (child descent bounded to 13 bitmap
/// levels before a collision node): lookup caps the hash shift, but mutation recurses by child
/// pointers, so raw callers must supply canonical graphs.
pub fn hamt_insert_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = dream_map_hash64(heap, key, atoms.and_then(AtomTable::fun_table));
    Ok(hamt_insert_rec(heap, atoms, root, key, val, hash, 0, None)?
        .map_or(root, |(new_root, _)| new_root))
}

/// Insert entry allowing explicit `custom_hash` for deterministic collision-bucket testing.
///
/// Single fixed-hash contract: every key in such a trie is inserted under one caller-chosen
/// hash, and a collision displaces the existing leaf under that same incoming hash, so only
/// lookups that pass the identical synthetic hash via [`hamt_get_in_heap_with_hash`] resolve
/// (a trie built with several distinct synthetic hashes is only partially routable). The
/// synthetic hash exists only on this insert and lookup seam: operations that hash for
/// themselves, such as [`hamt_remove_raw`], route by [`dream_map_hash64`] and will miss.
pub fn hamt_insert_with_custom_hash_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
    custom_hash: u64,
) -> Result<RawWord, HeapErr> {
    let inserted = hamt_insert_rec(
        heap,
        atoms,
        root,
        key,
        val,
        custom_hash,
        0,
        Some(custom_hash),
    )?;
    Ok(inserted.map_or(root, |(new_root, _)| new_root))
}

/// `Map#{Key => Value}` on a flat or large map, replacing a `=:=` key.
pub fn map_put_raw(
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
        HDR_HAMT_NODE => hamt_insert_raw(heap, atoms, map, key, val),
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
                    .position(|&probe| hamt_keys_eq_in_heap(heap, atoms, probe, key))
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
                Ok(alloc_hamt_from_pairs(heap, atoms, &pairs[..new_len]))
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
        if hamt_keys_eq_in_heap(heap, atoms, old_k, key) {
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
                dream_map_hash64(heap, old_k, atoms.and_then(AtomTable::fun_table))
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
    // Scan the stored body by borrow first: an unchanged or missing key must not pay for a clone.
    let body = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        tail.get(2..2 + 2 * pair_cnt).ok_or(HeapErr::BadMap)?
    };
    let mut at_pair: Option<usize> = None;
    let mut replace_at: Option<usize> = None;
    for i in 0..pair_cnt {
        let leaf_key = body[2 * i];
        let leaf_val = body[2 * i + 1];
        match crate::compare::beam_cmp_in_heap(heap, atoms, key, leaf_key, true) {
            core::cmp::Ordering::Equal if leaf_val == val => return Ok(None),
            core::cmp::Ordering::Equal => {
                replace_at = Some(i);
                break;
            }
            core::cmp::Ordering::Less => {
                if at_pair.is_none() {
                    at_pair = Some(i);
                }
            }
            core::cmp::Ordering::Greater => {}
        }
    }
    let mut kvs = body.to_vec();
    if let Some(i) = replace_at {
        kvs[2 * i] = key;
        kvs[2 * i + 1] = val;
        return Ok(Some((pack_collision_node(heap, &kvs), false)));
    }
    let insert_at = at_pair.unwrap_or(pair_cnt);
    kvs.splice(2 * insert_at..2 * insert_at, [key, val]);
    Ok(Some((pack_collision_node(heap, &kvs), true)))
}

/// `Map#{Key := Value}` on a large map: `None` when no key is `=:=` to `key`.
///
/// Like [`hamt_insert_raw`], assumes `root` is a canonical trie this module produced;
/// raw callers must supply canonical graphs.
pub fn hamt_update_existing_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = dream_map_hash64(heap, key, atoms.and_then(AtomTable::fun_table));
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
        if !hamt_keys_eq_in_heap(heap, atoms, kvs_buf[kv_off], key) {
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
    // Scan the stored body by borrow first: an absent key must not pay for a clone.
    let body = {
        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        tail.get(2..2 + 2 * pair_cnt).ok_or(HeapErr::BadMap)?
    };
    let mut at: Option<usize> = None;
    for i in 0..pair_cnt {
        if hamt_keys_eq_in_heap(heap, atoms, body[2 * i], key) {
            at = Some(i);
            break;
        }
    }
    let Some(i) = at else {
        return Ok(UpdateExisting::Absent);
    };
    if body[2 * i + 1] == val {
        return Ok(UpdateExisting::Unchanged);
    }
    let mut kvs = body.to_vec();
    kvs[2 * i] = key;
    kvs[2 * i + 1] = val;
    Ok(UpdateExisting::Replaced(pack_collision_node(heap, &kvs)))
}

/// Path-copying removal of the key `=:=` to `key` from a large map: `None` when absent.
///
/// Like [`hamt_insert_raw`], assumes `root` is a canonical trie this module produced.
/// Raw removal leaves demotion to its caller: a trie that empties or drops to a single
/// surviving pair reports [`HeapErr::BadMap`] instead of rebuilding a smaller map (see
/// [`hamt_take_raw`] for the demoting entry).
pub fn hamt_remove_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = dream_map_hash64(heap, key, atoms.and_then(AtomTable::fun_table));
    Ok(match hamt_remove_rec(heap, atoms, root, key, hash, 0)? {
        Removal::Absent => None,
        Removal::Replaced(_, node) => Some(node),
        Removal::Emptied(_) | Removal::Singleton { .. } => return Err(HeapErr::BadMap),
    })
}

/// Removes the key `=:=` to `key` from a large map and returns the new map and the removed
/// value, ordering mixed keys in term order when a `33`-entry trie demotes to a `32`-key
/// `FlatMap`.
///
/// Assumes `root` is a canonical trie this module produced; above the demotion boundary
/// it delegates to [`hamt_remove_raw`]'s path-copying removal.
pub fn hamt_take_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&dreamvm_core_word::AtomTable>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<(RawWord, RawWord)>, HeapErr> {
    let size = {
        let tail = heap.object_tail(root, TAG_BOXED).ok_or(HeapErr::BadMap)?;
        hamt_head_size(tail).ok_or(HeapErr::BadMap)?
    };
    let hash = dream_map_hash64(heap, key, atoms.and_then(AtomTable::fun_table));
    if size > MAX_FLATMAP_ARITY + 1 {
        return Ok(match hamt_remove_rec(heap, atoms, root, key, hash, 0)? {
            Removal::Absent => None,
            Removal::Replaced(val, new_root) => Some((val, new_root)),
            Removal::Emptied(_) | Removal::Singleton { .. } => return Err(HeapErr::BadMap),
        });
    }
    let removed_val = match hamt_get_in_heap_with_hash(heap, atoms, root, key, hash) {
        Ok(v) => v,
        Err(HeapErr::BadKey) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut walk = HamtWalk::new();
    let mut pairs = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
    let mut n = 0usize;
    let mut overflow = false;
    walk.next_leaves(heap, root, usize::MAX, |k, v| {
        if !hamt_keys_eq_in_heap(heap, atoms, k, key) {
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
                // Scan the stored body by borrow first: an absent key must not pay for a clone.
                let body = {
                    let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
                    tail.get(2..2 + 2 * pair_cnt).ok_or(HeapErr::BadMap)?
                };
                let mut found = None;
                for i in 0..pair_cnt {
                    if hamt_keys_eq_in_heap(heap, atoms, body[2 * i], key) {
                        found = Some((i, body[2 * i + 1]));
                        break;
                    }
                }
                let Some((at, removed_val)) = found else {
                    return Ok(Removal::Absent);
                };
                let mut kvs = body.to_vec();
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
        if !hamt_keys_eq_in_heap(heap, atoms, kvs_buf[kv_off], key) {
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
        let kvs = if crate::compare::beam_cmp_in_heap(heap, atoms, k2, k1, true).is_lt() {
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

struct BulkSplit {
    shift: u32,
    start: usize,
    end: usize,
    cursor: usize,
    phase: BulkSplitPhase,
    counts: [usize; HAMT_FANOUT],
    offsets: [usize; HAMT_FANOUT],
    next: [usize; HAMT_FANOUT],
}

#[derive(Clone, Copy)]
enum BulkSplitPhase {
    Count,
    Scatter,
    Commit,
}

struct BulkCollide {
    order: Vec<u32>,
    scratch: Vec<u32>,
    width: usize,
    left: usize,
    i: usize,
    j: usize,
}

enum BulkTask {
    Build {
        shift: u32,
        start: usize,
        end: usize,
    },
    Split(Box<BulkSplit>),
    Collide(Box<BulkCollide>),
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
    scratch: Vec<BulkEntry>,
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

    /// Counts leaf entries assembled so far. Progress tracking only: partitioning a range
    /// spends work without changing this count, so it is not a work-unit ledger.
    #[must_use]
    pub fn leaves_built(&self) -> u64 {
        self.leaves
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds `k => v` to the rooted pair vector at `roots[base..]`; a later `=:=` key
    /// replaces the value of an earlier one.
    ///
    /// Collection phase only: every `add` in a bulk session must target the same `roots`
    /// buffer with the same `base`, and the builder is a plain collector until the first
    /// [`Self::build`]. `roots[base..]` must keep exactly the pairs this builder pushed
    /// (two words per pair) for dedup indexing and `build` to stay coherent.
    pub fn add(
        &mut self,
        heap: &HeapMut<'_>,
        atoms: Option<&AtomTable>,
        roots: &mut ProcWordVec,
        base: usize,
        k: RawWord,
        v: RawWord,
    ) -> Result<(), HeapErr> {
        let hash = dream_map_hash64(heap, k, atoms.and_then(AtomTable::fun_table));
        self.add_with_hash(heap, atoms, roots, base, (k, v), hash)
    }

    fn add_with_hash(
        &mut self,
        heap: &HeapMut<'_>,
        atoms: Option<&AtomTable>,
        roots: &mut ProcWordVec,
        base: usize,
        (k, v): (RawWord, RawWord),
        hash: u64,
    ) -> Result<(), HeapErr> {
        let mut at = self.by_hash.get(&hash).copied().unwrap_or(NO_ENTRY);
        let first = at;
        while at != NO_ENTRY {
            let pair = base + 2 * self.entries[at as usize].pair as usize;
            if hamt_keys_eq_in_heap(heap, atoms, roots[pair], k) {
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

    /// The distinct pairs collected, in first-seen order. Only meaningful during collection:
    /// [`Self::build`]'s partitioning reorders the entry list, so call this before `build`.
    pub fn pairs<'r>(
        &'r self,
        roots: &'r [RawWord],
        base: usize,
    ) -> impl Iterator<Item = (RawWord, RawWord)> + 'r {
        self.entries.iter().map(move |e| {
            let off = base + 2 * e.pair as usize;
            (roots[off], roots[off + 1])
        })
    }

    /// Builds the 32-way CHAMP trie bottom-up in bounded slices of `units` work.
    ///
    /// One-shot build phase: run only after collection, with the same `roots`/`base` as the
    /// `add` calls. `Some(root)` pops the finished root out of `roots`, ending the session;
    /// a `debug_assert!` guards a second `build`, which would otherwise pop the root again.
    pub fn build(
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
            let rem = usize::try_from(units - spent).unwrap_or(usize::MAX);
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
                    spent += 1 + (data_cnt + sub_cnt) as u64;
                }
                BulkTask::Build { shift, start, end } => {
                    let len = end - start;
                    if shift >= HAMT_MAX_SHIFT {
                        let order: Vec<u32> =
                            self.entries[start..end].iter().map(|e| e.pair).collect();
                        if order.len() <= 1 {
                            let mut coll_kvs = Vec::with_capacity(2 * order.len());
                            for p in order {
                                let off = base + 2 * (p as usize);
                                coll_kvs.push(roots[off]);
                                coll_kvs.push(roots[off + 1]);
                            }
                            self.leaves += len as u64;
                            roots.push(pack_collision_node(heap, &coll_kvs));
                            spent += 1;
                        } else {
                            self.tasks.push(BulkTask::Collide(Box::new(BulkCollide {
                                order,
                                scratch: Vec::new(),
                                width: 1,
                                left: 0,
                                i: 0,
                                j: 1,
                            })));
                        }
                    } else if len <= rem {
                        self.split_inline(shift, start, end);
                        spent += (len as u64).max(1);
                    } else {
                        self.tasks.push(BulkTask::Split(Box::new(BulkSplit {
                            shift,
                            start,
                            end,
                            cursor: start,
                            phase: BulkSplitPhase::Count,
                            counts: [0usize; HAMT_FANOUT],
                            offsets: [0usize; HAMT_FANOUT],
                            next: [0usize; HAMT_FANOUT],
                        })));
                    }
                }
                BulkTask::Split(mut split) => match split.phase {
                    BulkSplitPhase::Count => {
                        let take = (split.end - split.cursor).min(rem);
                        let stop = split.cursor + take;
                        for e in &self.entries[split.cursor..stop] {
                            let b = (e.hash.unbounded_shr(split.shift) & HAMT_MASK) as usize;
                            split.counts[b] += 1;
                        }
                        split.cursor = stop;
                        spent += take as u64;
                        if split.cursor < split.end {
                            self.tasks.push(BulkTask::Split(split));
                        } else {
                            let mut acc = 0usize;
                            for (o, &c) in split.offsets.iter_mut().zip(split.counts.iter()) {
                                *o = acc;
                                acc += c;
                            }
                            split.next = split.offsets;
                            split.cursor = split.start;
                            split.phase = BulkSplitPhase::Scatter;
                            self.scratch
                                .resize(split.end - split.start, BulkEntry { hash: 0, pair: 0 });
                            self.tasks.push(BulkTask::Split(split));
                        }
                    }
                    BulkSplitPhase::Scatter => {
                        let take = (split.end - split.cursor).min(rem);
                        let stop = split.cursor + take;
                        for e in &self.entries[split.cursor..stop] {
                            let b = (e.hash.unbounded_shr(split.shift) & HAMT_MASK) as usize;
                            self.scratch[split.next[b]] = *e;
                            split.next[b] += 1;
                        }
                        split.cursor = stop;
                        spent += take as u64;
                        if split.cursor < split.end {
                            self.tasks.push(BulkTask::Split(split));
                        } else {
                            split.cursor = 0;
                            split.phase = BulkSplitPhase::Commit;
                            self.tasks.push(BulkTask::Split(split));
                        }
                    }
                    BulkSplitPhase::Commit => {
                        let len = split.end - split.start;
                        let take = (len - split.cursor).min(rem);
                        let stop = split.cursor + take;
                        self.entries[split.start + split.cursor..split.start + stop]
                            .copy_from_slice(&self.scratch[split.cursor..stop]);
                        split.cursor = stop;
                        spent += take as u64;
                        if split.cursor < len {
                            self.tasks.push(BulkTask::Split(split));
                        } else {
                            self.scratch.clear();
                            self.push_split_children(
                                split.shift,
                                split.start,
                                split.end,
                                &split.counts,
                                &split.offsets,
                            );
                        }
                    }
                },
                BulkTask::Collide(mut col) => {
                    let n = col.order.len();
                    while col.width < n && spent < units {
                        let mid = (col.left + col.width).min(n);
                        if mid >= n {
                            col.width = col.width.saturating_mul(2);
                            col.left = 0;
                            col.i = 0;
                            col.j = col.width.min(n);
                            continue;
                        }
                        let right = (col.left + 2 * col.width).min(n);
                        while col.i < mid && col.j < right && spent < units {
                            let ka = roots[base + 2 * (col.order[col.i] as usize)];
                            let kb = roots[base + 2 * (col.order[col.j] as usize)];
                            spent += 1;
                            if crate::compare::beam_cmp_in_heap(heap, atoms, ka, kb, true).is_le() {
                                col.scratch.push(col.order[col.i]);
                                col.i += 1;
                            } else {
                                col.scratch.push(col.order[col.j]);
                                col.j += 1;
                            }
                        }
                        if col.i < mid && col.j < right {
                            break;
                        }
                        while col.i < mid && spent < units {
                            col.scratch.push(col.order[col.i]);
                            col.i += 1;
                            spent += 1;
                        }
                        while col.j < right && spent < units {
                            col.scratch.push(col.order[col.j]);
                            col.j += 1;
                            spent += 1;
                        }
                        if col.i < mid || col.j < right {
                            break;
                        }
                        col.order[col.left..right].copy_from_slice(&col.scratch);
                        col.scratch.clear();
                        col.left += 2 * col.width;
                        if col.left >= n {
                            col.width = col.width.saturating_mul(2);
                            col.left = 0;
                        }
                        col.i = col.left;
                        col.j = (col.left + col.width).min(n);
                    }
                    if col.width < n {
                        self.tasks.push(BulkTask::Collide(col));
                    } else {
                        let mut coll_kvs = Vec::with_capacity(2 * n);
                        for p in col.order {
                            let off = base + 2 * (p as usize);
                            coll_kvs.push(roots[off]);
                            coll_kvs.push(roots[off + 1]);
                        }
                        self.leaves += n as u64;
                        roots.push(pack_collision_node(heap, &coll_kvs));
                        spent += 1;
                    }
                }
            }
        }
        self.scratch.clear();
        debug_assert_eq!(roots.len(), results + 1);
        Ok(roots.pop())
    }

    fn split_inline(&mut self, shift: u32, start: usize, end: usize) {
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
        self.scratch
            .resize(end - start, BulkEntry { hash: 0, pair: 0 });
        let mut next = offsets;
        for e in &self.entries[start..end] {
            let b = bucket(e);
            self.scratch[next[b]] = *e;
            next[b] += 1;
        }
        self.entries[start..end].copy_from_slice(&self.scratch[..end - start]);
        self.scratch.clear();
        self.push_split_children(shift, start, end, &counts, &offsets);
    }

    fn push_split_children(
        &mut self,
        shift: u32,
        start: usize,
        end: usize,
        counts: &[usize; HAMT_FANOUT],
        offsets: &[usize; HAMT_FANOUT],
    ) {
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
    Classify,
    Resume,
    CountSubtree,
    MergeCollision,
}

struct CollisionMergeState {
    la: Vec<(RawWord, RawWord)>,
    lb: Vec<(RawWord, RawWord)>,
    ia: usize,
    ib: usize,
    merged: Vec<RawWord>,
}

/// Outcome of one sliced structural merge step.
pub enum MergeSlice {
    Done(RawWord),
    Paused,
}

/// Resumable structural 32-way CHAMP merge (`maps:merge(A, B)` where `B` wins on shared keys).
pub struct HamtMerge {
    frames: Vec<MergeFrame>,
    count_stack: Vec<RawWord>,
    collision: Option<CollisionMergeState>,
    phase: MergePhase,
    size: i64,
}

impl HamtMerge {
    /// Starts a structural merge of two CHAMP tries where `b` wins on shared keys.
    ///
    /// Trusts `a` and `b` to be trie heads this module produced and `size_a`/`size_b` to be
    /// their current entry counts: the result's size is seeded from the sum and corrected by
    /// structural deltas (shared subtrees, deduplicated keys) as the merge walks.
    #[must_use]
    pub fn new(a: RawWord, b: RawWord, size_a: usize, size_b: usize) -> Self {
        Self {
            frames: vec![MergeFrame::new(
                MergeSide::from_node(a),
                MergeSide::from_node(b),
            )],
            count_stack: Vec::new(),
            collision: None,
            phase: MergePhase::Classify,
            size: (size_a + size_b) as i64,
        }
    }

    /// Heap words held across slices so GC relocates them cleanly.
    pub fn words(&self) -> impl Iterator<Item = RawWord> + '_ {
        let frame_words = self.frames.iter().flat_map(|f| {
            [f.a.w0, f.a.w1, f.b.w0, f.b.w1]
                .into_iter()
                .chain(f.built_kvs.iter().copied())
                .chain(f.built_subs.iter().copied())
        });
        let count_words = self.count_stack.iter().copied();
        let collision_words = self.collision.iter().flat_map(|c| {
            c.la.iter()
                .flat_map(|&(k, v)| [k, v])
                .chain(c.lb.iter().flat_map(|&(k, v)| [k, v]))
                .chain(c.merged.iter().copied())
        });
        frame_words.chain(count_words).chain(collision_words)
    }

    /// Writes back relocated words in [`Self::words`] order.
    ///
    /// The GC contract: collect exactly [`Self::words`] as roots and hand back exactly that
    /// slice, same length, same order, after one relocation. A short slice panics and extra
    /// words are ignored, so only the paired call is valid; a `debug_assert!` checks the
    /// length when the caller's collection is under test.
    pub fn set_words(&mut self, mut words: &[RawWord]) {
        debug_assert_eq!(
            words.len(),
            self.frames
                .iter()
                .map(|f| 4 + f.built_kvs.len() + f.built_subs.len())
                .sum::<usize>()
                + self.count_stack.len()
                + self
                    .collision
                    .as_ref()
                    .map_or(0, |c| 2 * (c.la.len() + c.lb.len()) + c.merged.len()),
            "set_words needs exactly the words() slice back"
        );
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
        let (count_head, rest) = words.split_at(self.count_stack.len());
        self.count_stack.copy_from_slice(count_head);
        words = rest;
        if let Some(c) = &mut self.collision {
            let (la_head, rest) = words.split_at(2 * c.la.len());
            for (slot, pair) in c.la.iter_mut().zip(la_head.as_chunks::<2>().0) {
                *slot = (pair[0], pair[1]);
            }
            let (lb_head, rest) = rest.split_at(2 * c.lb.len());
            for (slot, pair) in c.lb.iter_mut().zip(lb_head.as_chunks::<2>().0) {
                *slot = (pair[0], pair[1]);
            }
            let (merged_head, _) = rest.split_at(c.merged.len());
            c.merged.copy_from_slice(merged_head);
        }
    }

    /// Runs up to `iterations` structural merge work units.
    ///
    /// One-shot per merge: [`MergeSlice::Done`] ends the session and the merged root must not
    /// be produced twice, so stop calling `run` once `Done` is returned.
    pub fn run(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: Option<&AtomTable>,
        iterations: u64,
    ) -> Result<(MergeSlice, u64), HeapErr> {
        if iterations == 0 {
            return Ok((MergeSlice::Paused, 0));
        }
        let mut left = iterations;
        let mut res: Option<RawWord> = None;
        loop {
            if let Some(r) = res.take() {
                let lvl = self.frames.len() - 1;
                if lvl == 0 {
                    return Ok((MergeSlice::Done(r), iterations - left));
                }
                let child = self.frames.pop().ok_or(HeapErr::BadMap)?;
                let parent = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
                parent.res_nodemap |= parent.clash_bit;
                parent.built_subs.push(r);
                parent.mix |= child.mix;
                self.phase = MergePhase::Resume;
                continue;
            }
            match self.phase {
                MergePhase::Classify => {
                    if left == 0 {
                        return Ok((MergeSlice::Paused, iterations));
                    }
                    left -= 1;
                    let lvl = self.frames.len() - 1;
                    let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
                    if !top.a.is_pair && !top.b.is_pair && top.a.w0 == top.b.w0 {
                        let shared = top.b.w0;
                        self.count_stack.clear();
                        self.count_stack.push(shared);
                        self.phase = MergePhase::CountSubtree;
                        continue;
                    }
                    classify_side(heap, atoms, &mut top.a, lvl)?;
                    classify_side(heap, atoms, &mut top.b, lvl)?;
                    if lvl < HAMT_MAX_LEVEL {
                        top.built_kvs.clear();
                        top.built_subs.clear();
                        top.res_datamap = 0;
                        top.res_nodemap = 0;
                        top.rbm = top.a.active_bitmap() | top.b.active_bitmap();
                        self.phase = MergePhase::Resume;
                    } else {
                        let mut la = top.a.collision_kvs(heap)?;
                        let mut lb = top.b.collision_kvs(heap)?;
                        sort_collision_pairs_if_needed(heap, atoms, &mut la);
                        sort_collision_pairs_if_needed(heap, atoms, &mut lb);
                        let cap = 2 * (la.len() + lb.len());
                        self.collision = Some(CollisionMergeState {
                            la,
                            lb,
                            ia: 0,
                            ib: 0,
                            merged: Vec::with_capacity(cap),
                        });
                        self.phase = MergePhase::MergeCollision;
                    }
                }
                MergePhase::CountSubtree => {
                    while let Some(node) = self.count_stack.pop() {
                        if left == 0 {
                            self.count_stack.push(node);
                            return Ok((MergeSlice::Paused, iterations));
                        }
                        left -= 1;
                        let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
                        match decode_hamt_node(tail).ok_or(HeapErr::BadMap)? {
                            HamtNodeView::Champ {
                                inline_kvs,
                                subnodes,
                                ..
                            } => {
                                self.size -= (inline_kvs.len() / 2) as i64;
                                self.count_stack.extend_from_slice(subnodes);
                            }
                            HamtNodeView::Collision { pair_cnt, .. } => {
                                self.size -= pair_cnt as i64;
                            }
                        }
                    }
                    res = Some(self.top()?.a.w0);
                }
                MergePhase::MergeCollision => {
                    let state = self.collision.as_mut().ok_or(HeapErr::BadMap)?;
                    let mut dup_delta = 0i64;
                    let mut paused = false;
                    while state.ia < state.la.len() && state.ib < state.lb.len() {
                        if left == 0 {
                            paused = true;
                            break;
                        }
                        left -= 1;
                        let (ka, va) = state.la[state.ia];
                        let (kb, vb) = state.lb[state.ib];
                        let cmp = crate::compare::beam_cmp_in_heap(heap, atoms, ka, kb, true);
                        if cmp.is_lt() {
                            state.merged.extend_from_slice(&[ka, va]);
                            state.ia += 1;
                        } else {
                            state.merged.extend_from_slice(&[kb, vb]);
                            state.ib += 1;
                            if cmp.is_eq() {
                                state.ia += 1;
                                dup_delta -= 1;
                            }
                        }
                    }
                    while !paused && state.ia < state.la.len() {
                        if left == 0 {
                            paused = true;
                            break;
                        }
                        left -= 1;
                        let (k, v) = state.la[state.ia];
                        state.merged.extend_from_slice(&[k, v]);
                        state.ia += 1;
                    }
                    while !paused && state.ib < state.lb.len() {
                        if left == 0 {
                            paused = true;
                            break;
                        }
                        left -= 1;
                        let (k, v) = state.lb[state.ib];
                        state.merged.extend_from_slice(&[k, v]);
                        state.ib += 1;
                    }
                    self.size += dup_delta;
                    if paused {
                        return Ok((MergeSlice::Paused, iterations));
                    }
                    let state = self.collision.take().ok_or(HeapErr::BadMap)?;
                    let node = pack_collision_node(heap, &state.merged);
                    self.top()?.mix = 3;
                    res = Some(node);
                }
                MergePhase::Resume => {
                    let mut size_delta = 0i64;
                    let mut clash = None;
                    let mut paused = false;
                    {
                        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
                        let abm = top.a.active_bitmap();
                        let bbm = top.b.active_bitmap();
                        while top.rbm != 0 {
                            if left == 0 {
                                paused = true;
                                break;
                            }
                            let bit = top.rbm & top.rbm.wrapping_neg();
                            top.rbm ^= bit;
                            left -= 1;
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
                                    if let (SideSlot::Pair(ka, va), SideSlot::Pair(kb, vb)) =
                                        (sa, sb)
                                        && hamt_keys_eq_in_heap(heap, atoms, ka, kb)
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
                    if paused {
                        return Ok((MergeSlice::Paused, iterations));
                    }
                    if let Some(frame) = clash {
                        self.frames.push(frame);
                        self.phase = MergePhase::Classify;
                        continue;
                    }
                    res = Some(self.finish_node(heap)?);
                }
            }
        }
    }

    fn top(&mut self) -> Result<&mut MergeFrame, HeapErr> {
        self.frames.last_mut().ok_or(HeapErr::BadMap)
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

fn sort_collision_pairs_if_needed(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    pairs: &mut [(RawWord, RawWord)],
) {
    let ordered = pairs
        .windows(2)
        .all(|w| crate::compare::beam_cmp_in_heap(heap, atoms, w[0].0, w[1].0, true).is_le());
    if !ordered {
        pairs.sort_by(|&(ka, _), &(kb, _)| {
            crate::compare::beam_cmp_in_heap(heap, atoms, ka, kb, true)
        });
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
            let hash = dream_map_hash64(heap, side.w0, atoms.and_then(AtomTable::fun_table));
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
                kva.iter()
                    .zip(kvb)
                    .all(|(&x, &y)| hamt_keys_eq_in_heap(heap, None, x, y))
                    && sa.iter().zip(sb).all(|(&x, &y)| same_trie(heap, x, y))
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
                kva.iter()
                    .zip(kvb)
                    .all(|(&x, &y)| hamt_keys_eq_in_heap(heap, None, x, y))
            }
            _ => false,
        }
    }

    fn trie_of(heap: &mut HeapMut<'_>, keys: impl Iterator<Item = i64>) -> RawWord {
        let mut trie = alloc_empty_hamt_raw(heap);
        for k in keys {
            trie =
                hamt_insert_raw(heap, None, trie, RawWord::small(k), RawWord::small(-k)).unwrap();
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
                let h_heap = dream_map_hash64(heap, hbin, None);
                let h_sub = dream_map_hash64(heap, sub, None);
                assert_eq!(h_slice, h_heap);
                assert_eq!(h_slice, h_sub);

                let pos0 = heap.alloc_float(0.0);
                let neg0 = heap.alloc_float(-0.0);
                assert_ne!(
                    dream_map_hash64(heap, pos0, None),
                    dream_map_hash64(heap, neg0, None)
                );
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
                    dream_map_hash64(heap, lit_aligned, None),
                    binary_key_hash(aligned)
                );
                assert_eq!(
                    dream_map_hash64(heap, refc_aligned, None),
                    binary_key_hash(aligned)
                );
                let plain_aligned = alloc_binary_raw(heap, aligned);
                assert_eq!(
                    dream_map_hash64(heap, plain_aligned, None),
                    binary_key_hash(aligned)
                );

                let mut shifted = Vec::with_capacity(30);
                for i in 0..30 {
                    let lo = payload[9 + i];
                    let hi = payload[10 + i];
                    shifted.push((lo << 3) | (hi >> 5));
                }
                assert_eq!(
                    dream_map_hash64(heap, lit_shifted, None),
                    binary_key_hash(&shifted)
                );
                assert_eq!(
                    dream_map_hash64(heap, refc_shifted, None),
                    binary_key_hash(&shifted)
                );
                assert_eq!(
                    dream_map_hash64(heap, lit_bits, None),
                    dream_map_hash64(heap, refc_bits, None)
                );

                // A trie keyed by the literal-backed window resolves through an
                // exact-equal plain binary key, and the reverse.
                let mut trie = alloc_empty_hamt_raw(heap);
                for k in 0..40i64 {
                    trie = hamt_insert_raw(heap, None, trie, RawWord::small(k), RawWord::small(-k))
                        .unwrap();
                }
                let with_lit =
                    hamt_insert_raw(heap, None, trie, lit_aligned, RawWord::small(7)).unwrap();
                assert_eq!(
                    hamt_get_in_heap(heap, None, with_lit, plain_aligned).unwrap(),
                    RawWord::small(7)
                );
                let with_plain =
                    hamt_insert_raw(heap, None, trie, plain_aligned, RawWord::small(9)).unwrap();
                assert_eq!(
                    hamt_get_in_heap(heap, None, with_plain, lit_aligned).unwrap(),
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
                    hamt_remove_raw(heap, None, full, RawWord::small(301)).unwrap(),
                    None
                );
                for gone in [1, 2, 17, 64, 150, 299, 300] {
                    let removed = hamt_remove_raw(heap, None, full, RawWord::small(gone))
                        .unwrap()
                        .expect("present key");
                    let rebuilt = trie_of(heap, keys.clone().filter(|&k| k != gone));
                    assert!(same_trie(heap, removed, rebuilt), "removing {gone}");
                }
                let mut trie = full;
                for k in 34..=300 {
                    trie = hamt_remove_raw(heap, None, trie, RawWord::small(k))
                        .unwrap()
                        .unwrap();
                }
                let rebuilt = trie_of(heap, 1..=33);
                assert!(same_trie(heap, trie, rebuilt));

                // Bulk builder produces the exact same canonical CHAMP trie as incremental insert!
                let mut roots = ProcWordVec::new_in(crate::OriginAlloc::new());
                let mut bulk = HamtBulk::new();
                for k in 1..=300i64 {
                    bulk.add(
                        heap,
                        None,
                        &mut roots,
                        0,
                        RawWord::small(k),
                        RawWord::small(-k),
                    )
                    .unwrap();
                }
                let bulk_built = bulk
                    .build(heap, None, &mut roots, 0, u64::MAX)
                    .unwrap()
                    .unwrap();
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
                        None,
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
                        flatmap_or_hamt_get_in_heap(heap, None, map_root, RawWord::atom(i as u32))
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
                        None,
                        h,
                        RawWord::small(k),
                        RawWord::small(k * 100),
                        0xCAFE_BABE,
                    )
                    .unwrap();
                }
                for k in 1..=4i64 {
                    assert_eq!(
                        hamt_get_in_heap_with_hash(heap, None, h, RawWord::small(k), 0xCAFE_BABE)
                            .unwrap(),
                        RawWord::small(k * 100)
                    );
                }
                h
            })
            .unwrap();
        let mut r = [coll_root];
        owner.collect_minor(&mut r, ov_c.as_ref());

        // The GC'd custom-hash trie must still route every key under the forced hash.
        owner
            .with_heap_mut(|heap| {
                for k in 1..=4i64 {
                    assert_eq!(
                        hamt_get_in_heap_with_hash(
                            heap,
                            None,
                            r[0],
                            RawWord::small(k),
                            0xCAFE_BABE
                        )
                        .unwrap(),
                        RawWord::small(k * 100)
                    );
                }
            })
            .unwrap();

        owner
            .with_heap_mut(|heap| {
                let mut h = alloc_empty_hamt_raw(heap);
                for idx in 0..40i64 {
                    let s = format!("/usr/lib/erlang/lib/app_{idx}/ebin");
                    let mut list = RawWord::nil();
                    for b in s.bytes().rev() {
                        list = heap.alloc_cons(RawWord::small(i64::from(b)), list);
                    }
                    h = hamt_insert_raw(heap, None, h, list, RawWord::small(idx)).unwrap();
                }
                for idx in 0..40i64 {
                    let s = format!("/usr/lib/erlang/lib/app_{idx}/ebin");
                    let mut list = RawWord::nil();
                    for b in s.bytes().rev() {
                        list = heap.alloc_cons(RawWord::small(i64::from(b)), list);
                    }
                    assert_eq!(
                        hamt_get_in_heap(heap, None, h, list),
                        Ok(RawWord::small(idx))
                    );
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
                    h = hamt_insert_raw(heap, None, h, RawWord::small(k), RawWord::small(k))
                        .unwrap();
                }

                let before_absent = heap.young_top;
                assert_eq!(
                    hamt_update_existing_raw(heap, None, h, RawWord::small(999), RawWord::small(1))
                        .unwrap(),
                    None
                );
                assert_eq!(heap.young_top, before_absent);

                let before_same = heap.young_top;
                assert_eq!(
                    hamt_update_existing_raw(heap, None, h, RawWord::small(0), RawWord::small(0))
                        .unwrap(),
                    Some(h)
                );
                assert_eq!(heap.young_top, before_same);

                let float_zero = heap.alloc_float(0.0);
                let updated =
                    hamt_update_existing_raw(heap, None, h, RawWord::small(0), float_zero)
                        .unwrap()
                        .expect("present key");
                assert_ne!(updated, h);
                assert_eq!(
                    hamt_get_in_heap(heap, None, updated, RawWord::small(0)).unwrap(),
                    float_zero
                );
                assert_eq!(
                    hamt_get_in_heap(heap, None, h, RawWord::small(0)).unwrap(),
                    RawWord::small(0)
                );

                let before_miss = heap.young_top;
                assert_eq!(
                    hamt_take_raw(heap, None, updated, RawWord::small(999)).unwrap(),
                    None
                );
                assert_eq!(heap.young_top, before_miss);

                let mut cur = updated;
                for k in (32..=39i64).rev() {
                    let (val, next) = hamt_take_raw(heap, None, cur, RawWord::small(k))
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
                    flatmap_or_hamt_get_in_heap(heap, None, cur, RawWord::small(0)).unwrap(),
                    float_zero
                );
                for k in 1..32i64 {
                    assert_eq!(
                        flatmap_or_hamt_get_in_heap(heap, None, cur, RawWord::small(k)).unwrap(),
                        RawWord::small(k)
                    );
                }
            })
            .unwrap();
    }

    #[test]
    fn collision_insert_and_merge_avoid_duplicates_across_ordering_authorities() {
        let atoms = AtomTable::new();
        // Intern `"zzz"` before `"aaa"` so atom ID order (`zzz < aaa`) differs from lexical order (`aaa < zzz`).
        let z_atom = RawWord::atom(atoms.intern("zzz"));
        let a_atom = RawWord::atom(atoms.intern("aaa"));
        let m_atom = RawWord::atom(atoms.intern("mmm"));
        assert!(z_atom.0 < a_atom.0);

        let mut owner = RegionOwner::with_capacity(1 << 16, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                // Build a collision bucket under atom-ID order (`None`), then insert/merge with `Some(&atoms)`.
                let forced_hash = 0xDEAD_BEEF_CAFE_BABEu64;
                let mut map_id_order = alloc_empty_hamt_raw(heap);
                map_id_order = hamt_insert_with_custom_hash_raw(
                    heap,
                    None,
                    map_id_order,
                    z_atom,
                    RawWord::small(1),
                    forced_hash,
                )
                .unwrap();
                map_id_order = hamt_insert_with_custom_hash_raw(
                    heap,
                    None,
                    map_id_order,
                    a_atom,
                    RawWord::small(2),
                    forced_hash,
                )
                .unwrap();

                // Insert existing `a_atom` with a new value using lexical atom ordering:
                // must replace in place instead of stopping early and duplicating `a_atom`.
                let (updated_root, inserted) = hamt_insert_rec(
                    heap,
                    Some(&atoms),
                    map_id_order,
                    a_atom,
                    RawWord::small(20),
                    forced_hash,
                    0,
                    Some(forced_hash),
                )
                .unwrap()
                .expect("value changed");
                assert!(!inserted, "existing key must update, not insert duplicate");
                assert_eq!(
                    hamt_head_size(heap.object_tail(updated_root, TAG_BOXED).unwrap()),
                    Some(2)
                );

                // Merge a map ordered by ID (`[z=>1, a=>2]`) with one ordered lexically (`[a=>200, m=>3]`).
                let mut map_lex_order = alloc_empty_hamt_raw(heap);
                let (m1, _) = hamt_insert_rec(
                    heap,
                    Some(&atoms),
                    map_lex_order,
                    a_atom,
                    RawWord::small(200),
                    forced_hash,
                    0,
                    Some(forced_hash),
                )
                .unwrap()
                .unwrap();
                let (m2, _) = hamt_insert_rec(
                    heap,
                    Some(&atoms),
                    m1,
                    m_atom,
                    RawWord::small(3),
                    forced_hash,
                    0,
                    Some(forced_hash),
                )
                .unwrap()
                .unwrap();
                map_lex_order = m2;

                let mut merge = HamtMerge::new(map_id_order, map_lex_order, 2, 2);
                let merged = loop {
                    match merge.run(heap, Some(&atoms), 1).unwrap().0 {
                        MergeSlice::Done(r) => break r,
                        MergeSlice::Paused => {}
                    }
                };
                assert_eq!(
                    hamt_head_size(heap.object_tail(merged, TAG_BOXED).unwrap()),
                    Some(3)
                );
                let mut seen = Vec::new();
                let mut walk = HamtWalk::new();
                walk.next_leaves(heap, merged, 16, |k, v| seen.push((k, v)))
                    .unwrap();
                assert_eq!(
                    seen,
                    vec![
                        (a_atom, RawWord::small(200)),
                        (m_atom, RawWord::small(3)),
                        (z_atom, RawWord::small(1)),
                    ]
                );
            })
            .unwrap();
    }

    #[test]
    fn hamt_bulk_slices_root_partition_and_collision_sort_within_budget() {
        let mut owner = RegionOwner::with_capacity(1 << 18, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                let mut bulk = HamtBulk::new();
                let mut roots = ProcWordVec::new_in(crate::OriginAlloc::new());
                for k in 0..256i64 {
                    bulk.add(
                        heap,
                        None,
                        &mut roots,
                        0,
                        RawWord::small(k),
                        RawWord::small(k * 10),
                    )
                    .unwrap();
                }
                // With budget = 16, partitioning 256 entries must pause multiple times before
                // assembling even a single leaf.
                let mut pauses_before_first_leaf = 0usize;
                let mut total_slices = 0usize;
                let map = loop {
                    total_slices += 1;
                    match bulk.build(heap, None, &mut roots, 0, 16).unwrap() {
                        Some(m) => break m,
                        None => {
                            if bulk.leaves_built() == 0 {
                                pauses_before_first_leaf += 1;
                            }
                        }
                    }
                };
                assert!(
                    pauses_before_first_leaf >= 10,
                    "expected root partition to pause across slices, got {pauses_before_first_leaf}"
                );
                assert!(total_slices > 20);
                // Sliced partitioning must land on the same canonical trie shape as
                // incremental insertion of the same pairs (the earlier discarded
                // `trie_of` fixture held `-k` values, which could never match).
                let mut expected = alloc_flatmap_pairs_raw(heap, &[]).unwrap();
                for k in 0..256i64 {
                    expected = map_put_raw(
                        heap,
                        None,
                        expected,
                        RawWord::small(k),
                        RawWord::small(k * 10),
                    )
                    .unwrap();
                }
                assert_eq!(
                    hamt_head_size(heap.object_tail(map, TAG_BOXED).unwrap()),
                    Some(256)
                );
                for k in 0..256i64 {
                    assert_eq!(
                        hamt_get_in_heap(heap, None, map, RawWord::small(k)).unwrap(),
                        RawWord::small(k * 10)
                    );
                }
                assert!(same_trie(heap, map, expected));
            })
            .unwrap();
    }

    #[test]
    fn hamt_merge_slices_bitmap_loops_and_shared_subtree_counting() {
        let mut owner = RegionOwner::with_capacity(1 << 18, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                let a = trie_of(heap, 0..128);
                // Identical-subtree merge must pause across subtree counting when budget is 1.
                let mut same_merge = HamtMerge::new(a, a, 128, 128);
                let mut pauses = 0usize;
                let mut total_used = 0u64;
                let merged_same = loop {
                    let (slice, used) = same_merge.run(heap, None, 1).unwrap();
                    assert!(used <= 1);
                    total_used += used;
                    match slice {
                        MergeSlice::Done(r) => break r,
                        MergeSlice::Paused => pauses += 1,
                    }
                };
                assert_eq!(merged_same, a);
                assert!(
                    pauses >= 4,
                    "expected shared subtree count to pause, got {pauses}"
                );
                assert!(total_used >= 5);

                // Disjoint/overlapping merge with budget = 1 must pause mid-frame inside the bitmap loop.
                let b = trie_of(heap, 64..192);
                let mut diff_merge = HamtMerge::new(a, b, 128, 128);
                let mut diff_pauses = 0usize;
                let merged_diff = loop {
                    let (slice, used) = diff_merge.run(heap, None, 1).unwrap();
                    assert!(used <= 1);
                    match slice {
                        MergeSlice::Done(r) => break r,
                        MergeSlice::Paused => diff_pauses += 1,
                    }
                };
                assert!(diff_pauses >= 32);
                assert_eq!(
                    hamt_head_size(heap.object_tail(merged_diff, TAG_BOXED).unwrap()),
                    Some(192)
                );
            })
            .unwrap();
    }

    #[test]
    fn hamt_bulk_slices_collision_sort_in_lexical_atom_order() {
        let atoms = AtomTable::new();
        // Intern in non-lexical order so lexical sort differs from atom-ID order.
        let names = ["zebra", "mango", "apple", "pear", "banana", "cherry"];
        let atom_words: Vec<RawWord> = names
            .iter()
            .map(|name| RawWord::atom(atoms.intern(name)))
            .collect();
        let forced_hash = 0x1234_5678_9ABC_DEF0u64;

        let mut owner = RegionOwner::with_capacity(1 << 16, 1 << 10);
        owner
            .with_heap_mut(|heap| {
                let mut bulk = HamtBulk::new();
                let mut roots = ProcWordVec::new_in(crate::OriginAlloc::new());
                for (idx, &k) in atom_words.iter().enumerate() {
                    bulk.add_with_hash(
                        heap,
                        Some(&atoms),
                        &mut roots,
                        0,
                        (k, RawWord::small(idx as i64)),
                        forced_hash,
                    )
                    .unwrap();
                }

                // Step with `units = 1` so `BulkTask::Collide` must pause mid-sort across slices.
                let mut collide_pauses = 0usize;
                let map = loop {
                    match bulk.build(heap, Some(&atoms), &mut roots, 0, 1).unwrap() {
                        Some(m) => break m,
                        None => {
                            if matches!(bulk.tasks.last(), Some(BulkTask::Collide(_))) {
                                collide_pauses += 1;
                            }
                        }
                    }
                };
                assert!(
                    collide_pauses >= 10,
                    "expected mid-sort pauses inside BulkTask::Collide, got {collide_pauses}"
                );
                assert_eq!(
                    hamt_head_size(heap.object_tail(map, TAG_BOXED).unwrap()),
                    Some(names.len())
                );

                let mut seen = Vec::new();
                let mut walk = HamtWalk::new();
                walk.next_leaves(heap, map, 16, |k, v| {
                    let atom_name = atoms.resolve(k.as_atom().unwrap()).unwrap().to_owned();
                    seen.push((atom_name, v.as_small().unwrap()));
                })
                .unwrap();
                assert_eq!(
                    seen,
                    vec![
                        ("apple".to_owned(), 2),
                        ("banana".to_owned(), 4),
                        ("cherry".to_owned(), 5),
                        ("mango".to_owned(), 1),
                        ("pear".to_owned(), 3),
                        ("zebra".to_owned(), 0),
                    ]
                );
            })
            .unwrap();
    }

    #[test]
    fn hamt_merge_relocates_count_stack_and_collision_words_across_minor_gc() {
        let atoms = AtomTable::new();
        let key_names = ["zeta", "delta", "alpha", "gamma", "beta", "epsilon"];
        let key_atoms: Vec<RawWord> = key_names
            .iter()
            .map(|n| RawWord::atom(atoms.intern(n)))
            .collect();

        // 1. Minor GC while paused inside `MergePhase::CountSubtree` over boxed tuple keys.
        let mut owner = RegionOwner::with_capacity(1 << 16, 1 << 12);
        let (boxed_trie, _) = owner
            .with_heap_mut(|heap| {
                // Allocate junk prefix so minor GC genuinely relocates every young word.
                for i in 0..64i64 {
                    let _ = heap.alloc_tuple2(RawWord::small(i), RawWord::small(-i));
                }
                let mut trie = alloc_empty_hamt_raw(heap);
                for k in 0..80i64 {
                    let key_tup = heap.alloc_tuple2(RawWord::small(k), RawWord::small(k + 1000));
                    let val_tup = heap.alloc_tuple2(RawWord::small(k * 2), RawWord::small(k * 3));
                    trie = hamt_insert_raw(heap, None, trie, key_tup, val_tup).unwrap();
                }
                trie
            })
            .unwrap();

        let mut same_merge = HamtMerge::new(boxed_trie, boxed_trie, 80, 80);
        let mut gc_during_count = false;
        let merged_same = loop {
            let (slice, _) = owner
                .with_heap_mut(|heap| same_merge.run(heap, None, 1).unwrap().0)
                .unwrap();
            match slice {
                MergeSlice::Done(r) => break r,
                MergeSlice::Paused => {
                    if !gc_during_count
                        && same_merge.phase == MergePhase::CountSubtree
                        && !same_merge.count_stack.is_empty()
                    {
                        let mut gc_roots: Vec<RawWord> = same_merge.words().collect();
                        let _ = owner.collect_minor(&mut gc_roots, None);
                        same_merge.set_words(&gc_roots);
                        gc_during_count = true;
                    }
                }
            }
        };
        assert!(
            gc_during_count,
            "must exercise minor GC while paused in MergePhase::CountSubtree"
        );
        owner
            .with_heap_mut(|heap| {
                assert_eq!(
                    hamt_head_size(heap.object_tail(merged_same, TAG_BOXED).unwrap()),
                    Some(80)
                );
                for k in 0..80i64 {
                    let probe = heap.alloc_tuple2(RawWord::small(k), RawWord::small(k + 1000));
                    let val = hamt_get_in_heap(heap, None, merged_same, probe).unwrap();
                    let expected = heap.alloc_tuple2(RawWord::small(k * 2), RawWord::small(k * 3));
                    assert!(hamt_keys_eq_in_heap(heap, None, val, expected));
                }
            })
            .unwrap();

        // 2. Minor GC while paused mid-merge inside `MergePhase::MergeCollision` over boxed keys.
        let mut owner2 = RegionOwner::with_capacity(1 << 16, 1 << 12);
        let forced_hash = 0xCAFE_BABE_DEAD_BEEFu64;
        let ((map_a, map_b), _) = owner2
            .with_heap_mut(|heap| {
                for i in 0..64i64 {
                    let _ = heap.alloc_tuple2(RawWord::small(i), RawWord::small(i));
                }
                let mut a = alloc_empty_hamt_raw(heap);
                for &idx in &[0usize, 1, 2, 3] {
                    let k = heap.alloc_tuple2(key_atoms[idx], RawWord::small(idx as i64));
                    let v = heap.alloc_tuple2(RawWord::small(1), RawWord::small(idx as i64));
                    a = hamt_insert_rec(
                        heap,
                        Some(&atoms),
                        a,
                        k,
                        v,
                        forced_hash,
                        0,
                        Some(forced_hash),
                    )
                    .unwrap()
                    .unwrap()
                    .0;
                }
                let mut b = alloc_empty_hamt_raw(heap);
                for &idx in &[2usize, 3, 4, 5] {
                    let k = heap.alloc_tuple2(key_atoms[idx], RawWord::small(idx as i64));
                    let v = heap.alloc_tuple2(RawWord::small(2), RawWord::small(idx as i64));
                    b = hamt_insert_rec(
                        heap,
                        Some(&atoms),
                        b,
                        k,
                        v,
                        forced_hash,
                        0,
                        Some(forced_hash),
                    )
                    .unwrap()
                    .unwrap()
                    .0;
                }
                (a, b)
            })
            .unwrap();

        let mut coll_merge = HamtMerge::new(map_a, map_b, 4, 4);
        let mut gc_during_collision = false;
        let merged_coll = loop {
            let (slice, _) = owner2
                .with_heap_mut(|heap| coll_merge.run(heap, Some(&atoms), 1).unwrap().0)
                .unwrap();
            match slice {
                MergeSlice::Done(r) => break r,
                MergeSlice::Paused => {
                    if !gc_during_collision
                        && coll_merge.phase == MergePhase::MergeCollision
                        && coll_merge
                            .collision
                            .as_ref()
                            .is_some_and(|c| !c.merged.is_empty())
                    {
                        let mut gc_roots: Vec<RawWord> = coll_merge.words().collect();
                        let _ = owner2.collect_minor(&mut gc_roots, None);
                        coll_merge.set_words(&gc_roots);
                        gc_during_collision = true;
                    }
                }
            }
        };
        assert!(
            gc_during_collision,
            "must exercise minor GC while paused in MergePhase::MergeCollision"
        );
        owner2
            .with_heap_mut(|heap| {
                assert_eq!(
                    hamt_head_size(heap.object_tail(merged_coll, TAG_BOXED).unwrap()),
                    Some(6)
                );
                let mut seen = Vec::new();
                let mut walk = HamtWalk::new();
                walk.next_leaves(heap, merged_coll, 16, |k, v| {
                    let kt = heap.object_tail(k, TAG_TUPLE).unwrap();
                    let vt = heap.object_tail(v, TAG_TUPLE).unwrap();
                    let name = atoms.resolve(kt[1].as_atom().unwrap()).unwrap().to_owned();
                    let winner = vt[1].as_small().unwrap();
                    let idx = vt[2].as_small().unwrap();
                    seen.push((name, winner, idx));
                })
                .unwrap();
                // B wins on shared indices 2 ("alpha") and 3 ("gamma").
                assert_eq!(
                    seen,
                    vec![
                        ("alpha".to_owned(), 2, 2),
                        ("beta".to_owned(), 2, 4),
                        ("delta".to_owned(), 1, 1),
                        ("epsilon".to_owned(), 2, 5),
                        ("gamma".to_owned(), 2, 3),
                        ("zeta".to_owned(), 1, 0),
                    ]
                );
            })
            .unwrap();
    }
}
