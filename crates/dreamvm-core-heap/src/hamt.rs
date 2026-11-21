//! OTP's large map (`HDR_HAMT_NODE`): a 16-way bitmap-compressed persistent hash trie keyed
//! by OTP's 64-bit map hash (`erts_map_hash`), each level taking the next 4 bits.
//!
//! The layout is OTP's (`erl_map.h`): a head node (`2 + n` words: header, size, children),
//! inner nodes (`1 + n`), and collision nodes (`1 + n` `[K|V]` leaves whose hashes agree on
//! all 16 levels, in term order). Leaves are `[K|V]` cells. The trie is canonical: every leaf
//! sits at the shallowest level where its hash nibble is unshared, so its shape and iteration
//! order depend only on the keys, as on OTP. A map of more than 32 keys is a trie; a
//! `FlatMap(32)` promotes on its 33rd key.

use core::hint::cold_path;

use dreamvm_core_word::{
    BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
};
use crate::region::{HeapErr, HeapMut, TurnRead};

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
    let hash = crate::etf_wire::otp_map_hash(read, key.raw());
    let bit = 1u32 << (hash & 0xF);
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
    hamt_get_deeper(read, entry, key.raw(), hash, 4).map(BrandWord::from_raw_unchecked_brand)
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
        let bit = 1u32 << (hash.unbounded_shr(shift) & 0xF);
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
        shift += 4;
        if shift > 64 {
            return None;
        }
    }
}

/// The size of a large map from its head node's words (header first): OTP's untagged size
/// word, which DREAM stores as a small integer.
#[inline]
pub fn hamt_head_size(head: &[RawWord]) -> Option<usize> {
    let hdr = head.first()?.0;
    if !RawWord::is_hamt_head(hdr) {
        return None;
    }
    usize::try_from(head.get(1)?.as_small()?).ok()
}

/// OTP's map hash (`erts_map_hash`) of an immediate key, which needs no heap: the hash
/// that places it in a large map. `None` for keys OTP stores boxed.
pub fn immediate_key_hash(key: RawWord) -> Option<u64> {
    crate::etf_wire::otp_immediate_key_hash(key)
}

/// OTP's map hash of a byte-aligned binary key with these bytes.
pub fn binary_key_hash(bytes: &[u8]) -> u64 {
    crate::etf_wire::otp_binary_key_hash(bytes)
}

/// HAMT lookup inside a `HeapMut` (supports `Young`, `Old`, `Literal`, and `OverflowScratch`).
pub fn hamt_get_in_heap(
    heap: &HeapMut<'_>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = crate::etf_wire::otp_map_hash(heap, target_key);
    hamt_get_in_heap_with_hash(heap, map_raw, target_key, hash)
}

#[inline(always)]
fn hamt_keys_eq_in_heap(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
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
        let bit = 1u32 << (hash.unbounded_shr(shift) & 0xF);
        let bitmap = RawWord::hamt_bitmap(hdr);
        if (bitmap & bit) == 0 {
            return Err(HeapErr::BadKey);
        }
        let slot = (bitmap & (bit - 1)).count_ones() as usize;
        let Some(&entry) = tail.get(RawWord::hamt_children_offset(hdr) + slot) else {
            return Err(HeapErr::BadMap);
        };
        if (entry.0 & TAG_MASK) == TAG_CONS
            || entry.as_overflow_ref().map(|(t, _)| t) == Some(TAG_CONS)
        {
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
        shift += 4;
        if shift > 64 {
            return Err(HeapErr::BadKey);
        }
    }
}

/// The most child steps from a trie's head to a leaf: sixteen 4-bit levels
/// of a 64-bit hash, then a collision node.
pub const HAMT_MAX_PATH: usize = 17;

/// A hash trie walked a few leaves at a time across slices, in OTP's
/// iteration order (`hashmap_iterator_next`): depth first, each node's
/// children in slot order, a subnode entered at its slot. A backward walk
/// (`hashmap_iterator_prev`) takes each node's children last first.
///
/// The walk keeps only the slot steps from the trie's head to its next
/// leaf, counted from the end of each node when backward, as the integer
/// path of OTP's `erts_internal:map_next/3` counts them. The trie stays
/// rooted by its caller, so the walk holds no heap words; each slice
/// descends again from the head.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HamtWalk {
    /// `steps[..depth]` are the slots entered from the head; `steps[depth]`
    /// is the next slot to visit in the node they reach.
    steps: [u8; HAMT_MAX_PATH + 1],
    depth: u8,
    backward: bool,
    done: bool,
}

/// Bits a level takes in OTP's `map_next` path (`PATH_ELEM_SIZE`).
const OTP_PATH_ELEM_BITS: u32 = 4;

impl HamtWalk {
    /// A walk from the trie's root node.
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

    /// The index of slot `step` of a node with `len` children.
    fn slot(&self, len: usize, step: u8) -> Option<usize> {
        let step = usize::from(step);
        (step < len).then(|| if self.backward { len - 1 - step } else { step })
    }

    /// A walk resuming at the leaf OTP's `map_next` path `path` names in the
    /// trie `root`: from the head, each level's slot is the path's next 4
    /// bits, lowest first, until a slot holds a leaf. `Err` when a slot is
    /// past its node's children.
    pub fn at_otp_path(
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
            let step = (path & 0xF) as u8;
            path >>= OTP_PATH_ELEM_BITS;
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

    /// OTP's `map_next` path to the walk's next leaf, after [`Self::settle`];
    /// `None` if a slot does not fit its 4 bits.
    #[must_use]
    pub fn otp_path(&self) -> Option<u128> {
        let mut path = 0u128;
        for (d, &step) in self.steps[..=usize::from(self.depth)].iter().enumerate() {
            if step > 0xF {
                return None;
            }
            path |= u128::from(step) << (OTP_PATH_ELEM_BITS * d as u32);
        }
        Some(path)
    }

    /// Visits the leaves of the next pending node of the trie `root`; `false`
    /// once the walk is complete. `Err` reports a malformed trie.
    pub fn next_node(
        &mut self,
        heap: &HeapMut<'_>,
        root: RawWord,
        max: usize,
        leaf: impl FnMut(RawWord, RawWord),
    ) -> Result<usize, HeapErr> {
        self.run(heap, root, max, false, leaf)
    }

    /// Moves the walk onto its next leaf without visiting it, so that
    /// [`Self::otp_path`] names that leaf, or finishes the walk.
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
                // This node is finished; continue after it in its parent.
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
            } else {
                let mut sub = path;
                let depth = usize::from(path.len);
                *sub.steps.get_mut(depth).ok_or(HeapErr::BadMap)? = i as u8;
                sub.len += 1;
                self.pending.push(sub);
            }
        }
        Ok(true)
    }
}

/// The children of the trie node `node`.
pub fn hamt_children<'h>(heap: &'h HeapMut<'_>, node: RawWord) -> Result<&'h [RawWord], HeapErr> {
    let tail = heap.object_tail(node, TAG_BOXED).ok_or(HeapErr::BadMap)?;
    let hdr = tail.first().ok_or(HeapErr::BadMap)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
        return Err(HeapErr::BadMap);
    }
    tail.get(1..1 + RawWord::hamt_child_len(hdr))
        .ok_or(HeapErr::BadMap)
}

impl Default for HamtWalk {
    fn default() -> Self {
        Self::new()
    }
}

/// Allocates an empty HAMT root node (`bitmap = 0`, 1 word).
pub fn alloc_empty_hamt_raw(heap: &mut HeapMut<'_>) -> RawWord {
    alloc_hamt_node(heap, RawWord::hamt_head_header(0), &[RawWord::small(0)])
}

/// Builds the trie of a large map from `pairs`: unique keys in map-key order (the order of a
/// flatmap's keys). Faster than inserting one key at a time, with the same canonical trie.
pub fn alloc_hamt_from_pairs(heap: &mut HeapMut<'_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
    crate::etf_wire::build_hamt_in_heap(heap, pairs)
}

/// Path-copying persistent insert into a trie (`O(log_16 N)` copied nodes).
pub fn hamt_insert_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = crate::etf_wire::otp_map_hash(heap, key);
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
/// - Updates or grows `FlatMap` up to `32` keys.
/// - Automatically promotes **`FlatMap(32) -> HAMT(33)`** when inserting a 33rd distinct key!
/// - Path-copies `HAMT` for all maps of size `>= 33`.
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
            let flags = ((hdr >> 7) & 0xFF) as u8;
            let Some(map_words) = tail.get(..2 + arity) else {
                return Err(HeapErr::BadMap);
            };
            let keys_word = map_words[1];
            let vals_vec: Vec<RawWord> = map_words[2..2 + arity].to_vec();
            let keys_vec: Vec<RawWord> = if arity == 0 {
                Vec::new()
            } else {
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
                };
                let Some(ks) = kt_tail.get(1..1 + arity) else {
                    return Err(HeapErr::BadMap);
                };
                ks.to_vec()
            };

            let all_non_atom_imm = ((key.0) & 0b110) == 0
                && !key.is_atom()
                && keys_vec.iter().all(|k| (k.0 & 0b110) == 0 && !k.is_atom());
            let search = if all_non_atom_imm {
                keys_vec.binary_search_by(|probe| probe.immediate_key_cmp(key))
            } else if let Some(idx) = keys_vec
                .iter()
                .position(|&probe| hamt_keys_eq_in_heap(heap, probe, key))
            {
                Ok(idx)
            } else {
                let pos = keys_vec.partition_point(|&probe| {
                    crate::compare::beam_cmp_in_heap(heap, probe, key, true).is_lt()
                });
                Err(pos)
            };
            match search {
                // OTP returns the map itself when the key already holds this value.
                Ok(existing_idx) if vals_vec[existing_idx] == val => Ok(map),
                Ok(existing_idx) => {
                    let mut updated_vals = vals_vec;
                    updated_vals[existing_idx] = val;
                    alloc_flatmap_with_descriptor_raw(heap, flags, keys_word, &updated_vals)
                }
                Err(insert_pos) => {
                    let mut pairs: Vec<(RawWord, RawWord)> = Vec::with_capacity(arity + 1);
                    pairs.extend(keys_vec.iter().copied().zip(vals_vec.iter().copied()));
                    pairs.insert(insert_pos, (key, val));
                    if arity < MAX_FLATMAP_ARITY {
                        alloc_flatmap_pairs_raw(heap, &pairs)
                    } else {
                        cold_path();
                        Ok(alloc_hamt_from_pairs(heap, &pairs))
                    }
                }
            }
        }
        _ => Err(HeapErr::BadMap),
    }
}

/// The node with `key` put, and whether the key is new; `None` when the key already holds
/// this very value, so the map is unchanged (OTP returns the original map then).
fn hamt_insert_rec(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    hash: u64,
    shift: u32,
    forced_leaf_hash: Option<u64>,
) -> Result<Option<(RawWord, bool)>, HeapErr> {
    let (hdr, size, children) = {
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
        let Some(slice) =
            tail.get(RawWord::hamt_children_offset(hdr)..RawWord::hamt_node_words(hdr))
        else {
            return Err(HeapErr::BadMap);
        };
        (hdr, size, slice.to_vec())
    };

    if RawWord::is_hamt_collision(hdr) {
        // OTP keeps a collision node's leaves in term order (`erts_hashmap_insert_down`).
        let mut updated = children;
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
        // OTP keeps a collision node's leaves in term order, so a map lists
        // them the same way whatever order its keys were put in.
        let mut at = updated.len();
        for (i, slot) in updated.iter().enumerate() {
            let leaf_key = read_leaf_kv(heap, *slot)?.0;
            if crate::compare::beam_cmp_in_heap(heap, key, leaf_key, true).is_lt() {
                at = i;
                break;
            }
        }
        updated.insert(at, heap.alloc_cons(key, val));
        return Ok((alloc_hamt_collision_node(heap, &updated), true));
    }

    let bitmap = RawWord::hamt_bitmap(hdr);
    let bit = 1u32 << (hash.unbounded_shr(shift) & 0xF);
    let slot = (bitmap & (bit - 1)).count_ones() as usize;

    let (next_bitmap, next_children, inserted) = if (bitmap & bit) == 0 {
        let mut next = Vec::with_capacity(children.len() + 1);
        next.extend_from_slice(&children[..slot]);
        next.push(heap.alloc_cons(key, val));
        next.extend_from_slice(&children[slot..]);
        (bitmap | bit, next, true)
    } else {
        let existing = children[slot];
        let is_leaf = (existing.0 & TAG_MASK) == TAG_CONS
            || existing.as_overflow_ref().map(|(t, _)| t) == Some(TAG_CONS);
        let (child, inserted) = if is_leaf {
            let (old_k, old_v) = read_leaf_kv(heap, existing)?;
            if hamt_keys_eq_in_heap(heap, old_k, key) {
                if old_v == val {
                    return Ok(None);
                }
                (heap.alloc_cons(key, val), false)
            } else {
                let old_hash =
                    forced_leaf_hash.unwrap_or_else(|| crate::etf_wire::otp_map_hash(heap, old_k));
                let sub = merge_two_leaves(heap, old_k, old_v, old_hash, key, val, hash, shift + 4);
                (sub, true)
            }
        } else {
            let Some(changed) =
                hamt_insert_rec(heap, existing, key, val, hash, shift + 4, forced_leaf_hash)?
            else {
                return Ok(None);
            };
            changed
        };
        let mut next = children;
        next[slot] = child;
        (bitmap, next, inserted)
    };
    let next_bitmap = next_bitmap as u16;
    let new_node = match size {
        Some(size) => {
            let mut words = Vec::with_capacity(1 + next_children.len());
            words.push(RawWord::small(size + i64::from(inserted)));
            words.extend_from_slice(&next_children);
            alloc_hamt_node(heap, RawWord::hamt_head_header(next_bitmap), &words)
        }
        None => alloc_hamt_node(
            heap,
            RawWord::hamt_inner_header(next_bitmap),
            &next_children,
        ),
    };
    Ok(Some((new_node, inserted)))
}

/// Path-copying persistent removal from a trie whose size stays above 32 (`O(log_16 N)`
/// copied nodes); `None` when `key` is absent. A map of at most 32 keys is a flatmap, so a
/// caller that would shrink the trie to that size builds the flatmap instead.
///
/// The result is the canonical trie `hashmap_delete` leaves: an inner node left holding a
/// single leaf collapses into that leaf, and a collision node left with one leaf becomes it.
pub fn hamt_remove_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
) -> Result<Option<RawWord>, HeapErr> {
    let hash = crate::etf_wire::otp_map_hash(heap, key);
    Ok(match hamt_remove_rec(heap, root, key, hash, 0)? {
        Removal::Absent => None,
        Removal::Replaced(node) => Some(node),
        // A head node is rebuilt even when emptied, so this cannot reach the root.
        Removal::Emptied => return Err(HeapErr::BadMap),
    })
}

enum Removal {
    Absent,
    /// The subtrie lost its last key.
    Emptied,
    Replaced(RawWord),
}

fn is_leaf_word(w: RawWord) -> bool {
    (w.0 & TAG_MASK) == TAG_CONS || w.as_overflow_ref().map(|(t, _)| t) == Some(TAG_CONS)
}

fn hamt_remove_rec(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    hash: u64,
    shift: u32,
) -> Result<Removal, HeapErr> {
    let (hdr, size, mut children) = {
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
        let Some(slice) =
            tail.get(RawWord::hamt_children_offset(hdr)..RawWord::hamt_node_words(hdr))
        else {
            return Err(HeapErr::BadMap);
        };
        (hdr, size, slice.to_vec())
    };

    if RawWord::is_hamt_collision(hdr) {
        let mut found = None;
        for (i, &leaf) in children.iter().enumerate() {
            if hamt_keys_eq_in_heap(heap, read_leaf_kv(heap, leaf)?.0, key) {
                found = Some(i);
                break;
            }
        }
        let Some(at) = found else {
            return Ok(Removal::Absent);
        };
        children.remove(at);
        return Ok(Removal::Replaced(if let [leaf] = children[..] {
            leaf
        } else {
            alloc_hamt_node(
                heap,
                RawWord::hamt_collision_header(children.len()),
                &children,
            )
        }));
    }

    let mut bitmap = RawWord::hamt_bitmap(hdr);
    let bit = 1u32 << (hash.unbounded_shr(shift) & 0xF);
    if (bitmap & bit) == 0 {
        return Ok(Removal::Absent);
    }
    let slot = (bitmap & (bit - 1)).count_ones() as usize;
    let existing = children[slot];
    let child = if is_leaf_word(existing) {
        if !hamt_keys_eq_in_heap(heap, read_leaf_kv(heap, existing)?.0, key) {
            return Ok(Removal::Absent);
        }
        Removal::Emptied
    } else {
        hamt_remove_rec(heap, existing, key, hash, shift + 4)?
    };
    match child {
        Removal::Absent => return Ok(Removal::Absent),
        Removal::Emptied => {
            children.remove(slot);
            bitmap &= !bit;
        }
        Removal::Replaced(child) => children[slot] = child,
    }
    let bitmap = bitmap as u16;
    Ok(match size {
        Some(size) => {
            let mut words = Vec::with_capacity(1 + children.len());
            words.push(RawWord::small(size - 1));
            words.extend_from_slice(&children);
            Removal::Replaced(alloc_hamt_node(
                heap,
                RawWord::hamt_head_header(bitmap),
                &words,
            ))
        }
        None => match children[..] {
            [] => Removal::Emptied,
            [only] if is_leaf_word(only) => Removal::Replaced(only),
            _ => Removal::Replaced(alloc_hamt_node(
                heap,
                RawWord::hamt_inner_header(bitmap),
                &children,
            )),
        },
    })
}

/// The subtrie holding two leaves whose hashes agree below `shift`: single-child nodes down
/// to the first level where their nibbles differ, or a collision node past the last level.
#[allow(clippy::too_many_arguments)]
fn merge_two_leaves(
    heap: &mut HeapMut<'_>,
    k1: RawWord,
    v1: RawWord,
    h1: u64,
    k2: RawWord,
    v2: RawWord,
    h2: u64,
    shift: u32,
) -> RawWord {
    if shift >= 30 && ((h1 >> 30) & 0x3) == ((h2 >> 30) & 0x3) {
        let l1 = heap.alloc_cons(k1, v1);
        let l2 = heap.alloc_cons(k2, v2);
        let leaves = if crate::compare::beam_cmp_in_heap(heap, k2, k1, true).is_lt() {
            [l2, l1]
        } else {
            [l1, l2]
        };
        return alloc_hamt_collision_node(heap, &leaves);
    }
    let idx1 = h1.unbounded_shr(shift) & 0x1F;
    let idx2 = h2.unbounded_shr(shift) & 0x1F;
    if idx1 == idx2 {
        let child = merge_two_leaves(heap, k1, v1, h1, k2, v2, h2, shift + 5);
        return alloc_hamt_bitmap_node(heap, 2, 1u32 << idx1, &[child]);
    }
    let l1 = heap.alloc_cons(k1, v1);
    let l2 = heap.alloc_cons(k2, v2);
    let mut node = if shift >= 64 {
        let pair = if crate::compare::beam_cmp_in_heap(heap, k2, k1, true).is_lt() {
            [l2, l1]
        } else {
            [l1, l2]
        };
        alloc_hamt_node(heap, RawWord::hamt_collision_header(2), &pair)
    } else {
        let idx1 = h1.unbounded_shr(shift) & 0xF;
        let idx2 = h2.unbounded_shr(shift) & 0xF;
        let bitmap = (1u16 << idx1) | (1u16 << idx2);
        let pair = if idx1 < idx2 { [l1, l2] } else { [l2, l1] };
        alloc_hamt_node(heap, RawWord::hamt_inner_header(bitmap), &pair)
    };
    for &bit in chain.iter().rev() {
        node = alloc_hamt_node(heap, RawWord::hamt_inner_header(bit), &[node]);
    }
    node
}

fn read_leaf_kv(heap: &HeapMut<'_>, leaf: RawWord) -> Result<(RawWord, RawWord), HeapErr> {
    let Some(pair) = heap.object_tail(leaf, TAG_CONS).and_then(|s| s.get(..2)) else {
        return Err(HeapErr::BadMap);
    };
    Ok((pair[0], pair[1]))
}

/// Allocates a trie node: its header, then its words (a head's size word, then children).
fn alloc_hamt_node(heap: &mut HeapMut<'_>, hdr: RawWord, words: &[RawWord]) -> RawWord {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flatmap::flatmap_or_hamt_get_in_heap;
    use crate::region::RegionOwner;

    /// Whether two tries have the same nodes, leaf for leaf.
    fn same_trie(heap: &HeapMut<'_>, a: RawWord, b: RawWord) -> bool {
        if is_leaf_word(a) || is_leaf_word(b) {
            return is_leaf_word(a)
                && is_leaf_word(b)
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
                // Removing every key but 33 collapses each emptied branch on the way.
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

        // Keys whose 64-bit hashes are equal share a collision node.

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
    }
}
