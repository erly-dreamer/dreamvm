//! OTP's 16-way bitmap-compressed persistent Hash Array Mapped Trie (`HDR_HAMT_NODE`): each
//! level takes the next 4 bits of OTP's 64-bit map hash (`erts_map_hash`), so a large map
//! has OTP's trie shape and iteration order,
//! with:
//! - Single-instruction `(hdr & 0xFF) != HDR_HAMT_NODE` bitmap-node tag check,
//! - `count_ones()` (`popcnt`) child-slot compression,
//! - Rust `1.97` `u32::lowest_one()` + `u32::isolate_lowest_one()` (`tzcnt` + `blsi`) sparse
//!   bitmap iteration and Rust `1.87` `u32::unbounded_shr` level shifting, and
//! - Seamless `FlatMap(32) -> HAMT(33)` promotion.

use core::hint::cold_path;

use dreamvm_core_word::{
    BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_KEY_TUPLE, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
};

use crate::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
};
use crate::region::{HeapErr, HeapMut, TurnRead};

/// Iterates set child bits `(bit_index_0_to_31, dense_slot_index)` of a 32-way HAMT bitmap
/// using Rust `1.97` `u32::lowest_one()` (`tzcnt`) and `u32::isolate_lowest_one()` (`blsi`).
#[inline(always)]
pub fn hamt_for_each_child_slot(mut bitmap: u32, mut f: impl FnMut(u32, usize)) {
    let mut dense_slot = 0usize;
    while let Some(bit_idx) = bitmap.lowest_one() {
        f(bit_idx, dense_slot);
        bitmap ^= bitmap.isolate_lowest_one();
        dense_slot += 1;
    }
}

/// Level-1 inline fast path for 32-way bitmap-compressed HAMT lookup (`0` panics, `0` allocs).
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
    // Simultaneously verifies `TAG_HEADER`, `HeaderSubtag::HamtNode`, and `collision_bit == 0`!
    if (hdr & 0xFF) != HDR_HAMT_NODE {
        return None;
    }
    let hash = crate::etf_wire::otp_map_hash(read, key.raw());
    let bit = 1u32 << (hash & 0xF);
    let bitmap = RawWord::hamt_bitmap(hdr);
    if (bitmap & bit) == 0 {
        return None;
    }
    let slot = (bitmap & (bit - 1)).count_ones() as usize;
    let entry = *tail.get(1 + slot)?;
    if (entry.0 & TAG_MASK) == TAG_CONS {
        let pair = read
            .space_slice(entry.0)
            .get((entry.0 >> 5) as usize..)?
            .get(..2)?;
        return if pair[0] == key.raw() {
            Some(BrandWord::from_raw_unchecked_brand(pair[1]))
        } else {
            None
        };
    }
    hamt_get_deeper(read, entry, key.raw(), hash, 4).map(BrandWord::from_raw_unchecked_brand)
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
                if kv[0] == target_key {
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
        let entry = *tail.get(1 + slot)?;
        if (entry.0 & TAG_MASK) == TAG_CONS {
            let kv = read
                .space_slice(entry.0)
                .get((entry.0 >> 5) as usize..)?
                .get(..2)?;
            return if kv[0] == target_key {
                Some(kv[1])
            } else {
                None
            };
        }
        node = entry;
        shift += 4;
        if shift >= 64 {
            return None;
        }
    }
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
        let Some(&entry) = tail.get(1 + slot) else {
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
        if shift >= 64 {
            return Err(HeapErr::BadKey);
        }
    }
}

/// Allocates an empty HAMT root node (`bitmap = 0`, 1 word).
pub fn alloc_empty_hamt_raw(heap: &mut HeapMut<'_>) -> RawWord {
    alloc_hamt_bitmap_node(heap, 0, 0, &[])
}

/// Path-copying persistent insert into a 32-way HAMT (`O(log_32 N)` copied words).
pub fn hamt_insert_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
) -> Result<RawWord, HeapErr> {
    let hash = crate::etf_wire::otp_map_hash(heap, key);
    let (new_root, _) = hamt_insert_rec(heap, root, key, val, hash, 0, None)?;
    Ok(new_root)
}

/// Insert entry allowing explicit `custom_hash` for deterministic collision-bucket testing.
pub fn hamt_insert_with_custom_hash_raw(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    key: RawWord,
    val: RawWord,
    custom_hash: u64,
) -> Result<RawWord, HeapErr> {
    let (new_root, _) = hamt_insert_rec(heap, root, key, val, custom_hash, 0, Some(custom_hash))?;
    Ok(new_root)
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
                let Some(kt_tail) = heap.object_tail(keys_word, TAG_BOXED) else {
                    return Err(HeapErr::BadMap);
                };
                let Some(&kt_hdr) = kt_tail.first() else {
                    return Err(HeapErr::BadMap);
                };
                if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE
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
                Ok(existing_idx) => {
                    let mut updated_vals = vals_vec;
                    updated_vals[existing_idx] = val;
                    alloc_flatmap_with_descriptor_raw(heap, flags, keys_word, &updated_vals)
                }
                Err(insert_pos) => {
                    if arity < MAX_FLATMAP_ARITY {
                        let mut pairs: Vec<(RawWord, RawWord)> = Vec::with_capacity(arity + 1);
                        for i in 0..arity {
                            if i == insert_pos {
                                pairs.push((key, val));
                            }
                            pairs.push((keys_vec[i], vals_vec[i]));
                        }
                        if insert_pos == arity {
                            pairs.push((key, val));
                        }
                        alloc_flatmap_pairs_raw(heap, &pairs)
                    } else {
                        cold_path();
                        let mut hamt = alloc_empty_hamt_raw(heap);
                        for i in 0..arity {
                            hamt = hamt_insert_raw(heap, hamt, keys_vec[i], vals_vec[i])?;
                        }
                        hamt_insert_raw(heap, hamt, key, val)
                    }
                }
            }
        }
        _ => Err(HeapErr::BadMap),
    }
}

fn hamt_insert_rec(
    heap: &mut HeapMut<'_>,
    node: RawWord,
    key: RawWord,
    val: RawWord,
    hash: u64,
    shift: u32,
    forced_leaf_hash: Option<u64>,
) -> Result<(RawWord, bool), HeapErr> {
    let (hdr, children) = {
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
        let len = RawWord::hamt_child_len(hdr);
        let Some(slice) = tail.get(1..1 + len) else {
            return Err(HeapErr::BadMap);
        };
        (hdr, slice.to_vec())
    };

    if RawWord::is_hamt_collision(hdr) {
        let mut updated = children;
        for slot in &mut updated {
            let kv = read_leaf_kv(heap, *slot)?;
            if hamt_keys_eq_in_heap(heap, kv.0, key) {
                *slot = heap.alloc_cons(key, val);
                return Ok((alloc_hamt_collision_node(heap, &updated), false));
            }
        }
        updated.push(heap.alloc_cons(key, val));
        return Ok((alloc_hamt_collision_node(heap, &updated), true));
    }

    let bitmap = RawWord::hamt_bitmap(hdr);
    let prev_count_hint = ((hdr >> 9) & 0x7F_FFFF) as u32;
    let bit = 1u32 << (hash.unbounded_shr(shift) & 0xF);
    let slot = (bitmap & (bit - 1)).count_ones() as usize;

    if (bitmap & bit) == 0 {
        let leaf = heap.alloc_cons(key, val);
        let mut next_children = Vec::with_capacity(children.len() + 1);
        next_children.extend_from_slice(&children[..slot]);
        next_children.push(leaf);
        next_children.extend_from_slice(&children[slot..]);
        let next_count = prev_count_hint.saturating_add(1);
        return Ok((
            alloc_hamt_bitmap_node(heap, next_count, bitmap | bit, &next_children),
            true,
        ));
    }

    let existing = children[slot];
    let is_leaf = (existing.0 & TAG_MASK) == TAG_CONS
        || existing.as_overflow_ref().map(|(t, _)| t) == Some(TAG_CONS);

    if is_leaf {
        let (old_k, old_v) = read_leaf_kv(heap, existing)?;
        if hamt_keys_eq_in_heap(heap, old_k, key) {
            let mut next_children = children;
            next_children[slot] = heap.alloc_cons(key, val);
            return Ok((
                alloc_hamt_bitmap_node(heap, prev_count_hint, bitmap, &next_children),
                false,
            ));
        }
        let old_hash =
            forced_leaf_hash.unwrap_or_else(|| crate::etf_wire::otp_map_hash(heap, old_k));
        let sub = merge_two_leaves(heap, old_k, old_v, old_hash, key, val, hash, shift + 4);
        let mut next_children = children;
        next_children[slot] = sub;
        let next_count = prev_count_hint.saturating_add(1);
        return Ok((
            alloc_hamt_bitmap_node(heap, next_count, bitmap, &next_children),
            true,
        ));
    }

    let (new_child, inserted) =
        hamt_insert_rec(heap, existing, key, val, hash, shift + 4, forced_leaf_hash)?;
    let mut next_children = children;
    next_children[slot] = new_child;
    let next_count = if inserted {
        prev_count_hint.saturating_add(1)
    } else {
        prev_count_hint
    };
    Ok((
        alloc_hamt_bitmap_node(heap, next_count, bitmap, &next_children),
        inserted,
    ))
}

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
    // All 16 levels of a 64-bit hash agree: OTP keeps the pair in a collision node.
    if shift >= 64 {
        let l1 = heap.alloc_cons(k1, v1);
        let l2 = heap.alloc_cons(k2, v2);
        return alloc_hamt_collision_node(heap, &[l1, l2]);
    }
    let idx1 = h1.unbounded_shr(shift) & 0xF;
    let idx2 = h2.unbounded_shr(shift) & 0xF;
    if idx1 == idx2 {
        let child = merge_two_leaves(heap, k1, v1, h1, k2, v2, h2, shift + 4);
        return alloc_hamt_bitmap_node(heap, 2, 1u32 << idx1, &[child]);
    }
    let l1 = heap.alloc_cons(k1, v1);
    let l2 = heap.alloc_cons(k2, v2);
    let bitmap = (1u32 << idx1) | (1u32 << idx2);
    if idx1 < idx2 {
        alloc_hamt_bitmap_node(heap, 2, bitmap, &[l1, l2])
    } else {
        alloc_hamt_bitmap_node(heap, 2, bitmap, &[l2, l1])
    }
}

fn read_leaf_kv(heap: &HeapMut<'_>, leaf: RawWord) -> Result<(RawWord, RawWord), HeapErr> {
    let Some(pair) = heap.object_tail(leaf, TAG_CONS).and_then(|s| s.get(..2)) else {
        return Err(HeapErr::BadMap);
    };
    Ok((pair[0], pair[1]))
}

fn alloc_hamt_bitmap_node(
    heap: &mut HeapMut<'_>,
    count_hint: u32,
    bitmap: u32,
    slots: &[RawWord],
) -> RawWord {
    let any_overflow = slots.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 1 + slots.len();
    let top = heap.young_top;
    if !any_overflow && let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..total)) {
        dst[0] = RawWord::hamt_bitmap_header(count_hint, bitmap);
        dst[1..].copy_from_slice(slots);
        heap.young_top = top + total;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut()
        .alloc_hamt_bitmap(count_hint, bitmap, slots)
}

fn alloc_hamt_collision_node(heap: &mut HeapMut<'_>, pairs: &[RawWord]) -> RawWord {
    let any_overflow = pairs.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 1 + pairs.len();
    let top = heap.young_top;
    if !any_overflow && let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..total)) {
        dst[0] = RawWord::hamt_collision_header(pairs.len());
        dst[1..].copy_from_slice(pairs);
        heap.young_top = top + total;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_hamt_collision(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flatmap::flatmap_or_hamt_get_in_heap;
    use crate::region::RegionOwner;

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

        // Also verify `hamt_for_each_child_slot` bitmap iteration (`lowest_one` + `isolate_lowest_one`)
        // and collision bucket handling!
        let mut visited = Vec::new();
        hamt_for_each_child_slot(0b1000_0000_0001_0101, |bit, slot| visited.push((bit, slot)));
        assert_eq!(visited, vec![(0, 0), (2, 1), (4, 2), (15, 3)]);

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
