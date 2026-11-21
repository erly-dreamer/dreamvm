//! Elixir struct and small map (`<= 32` keys) representation: as on OTP, a `FlatMap` is
//! `[header, keys, V1..Vn]` where `keys` is an ordinary tuple (`{}` when empty) that map
//! versions with the same key set share. The header carries the keys' flags. With:
//! - 100% `#![forbid(unsafe_code)]` value-SIMD atom-key scan (`#[target_feature(enable = "sse2,sse4.1")]`
//!   `_mm_cmpeq_epi64` + Rust `1.97` `u32::lowest_one()` + Rust `1.88` `[RawWord]::as_chunks::<2>()`),
//! - 1-slot `MapKeyIC` (`~12–18` x86-64 instructions on IC hit), and
//! - Pure-XMM (`4 × movups`) zero-key-copy `update_map_exact_raw`.

use core::hint::cold_path;

use dreamvm_core_word::{
    BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord, RawWord,
    SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::region::{HeapErr, HeapMut, TurnRead, compute_flatmap_flags};

pub const MAX_FLATMAP_ARITY: usize = 32;

/// Explicit 128-bit SSE4.1 value-SIMD scan over unsorted/sorted atom flatmap keys
/// (`<= 32` keys), written in **100% `#![forbid(unsafe_code)]` safe Rust** via Rust's
/// value-based `core::arch::x86_64` intrinsics, `[RawWord]::as_chunks::<2>()` (`1.88`),
/// and `u32::lowest_one()` (`1.97`).
///
/// # Safety
/// Callers must execute on an `x86_64` CPU supporting `sse2` and `sse4.1` (enforced
/// safely without `unsafe` when the caller also carries `#[target_feature(enable = "sse2,sse4.1")]`
/// or `#[cfg(target_feature = "sse4.1")]`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2,sse4.1")]
pub fn find_atom_key_simd_sse41(keys: &[RawWord], needle: RawWord) -> Option<usize> {
    use core::arch::x86_64::{
        _mm_castsi128_pd, _mm_cmpeq_epi64, _mm_movemask_pd, _mm_set_epi64x, _mm_set1_epi64x,
    };

    let target_vec = _mm_set1_epi64x(needle.0 as i64);
    let (pairs, rem) = keys.as_chunks::<2>();
    for (pair_idx, &[k0, k1]) in pairs.iter().enumerate() {
        let chunk_vec = _mm_set_epi64x(k1.0 as i64, k0.0 as i64);
        let cmp = _mm_cmpeq_epi64(chunk_vec, target_vec);
        let mask = _mm_movemask_pd(_mm_castsi128_pd(cmp)) as u32;
        if let Some(lane) = mask.lowest_one() {
            return Some(pair_idx * 2 + (lane as usize));
        }
    }
    if let [last] = rem
        && *last == needle
    {
        return Some(pairs.len() * 2);
    }
    None
}

/// Portable 2-wide branchless chunked atom-key scan using `[RawWord]::as_chunks::<2>()` (`1.88`)
/// and `u32::lowest_one()` (`1.97`), auto-dispatching to `find_atom_key_simd_sse41` whenever
/// `sse4.1` is statically enabled at compile time.
#[inline(always)]
pub fn find_atom_key_fast(keys: &[RawWord], needle: RawWord) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
    {
        return find_atom_key_simd_sse41(keys, needle);
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse4.1")))]
    {
        let (pairs, rem) = keys.as_chunks::<2>();
        for (pair_idx, &[k0, k1]) in pairs.iter().enumerate() {
            let mask = u32::from(k0 == needle) | (u32::from(k1 == needle) << 1);
            if let Some(lane) = mask.lowest_one() {
                return Some(pair_idx * 2 + (lane as usize));
            }
        }
        if let [last] = rem
            && *last == needle
        {
            return Some(pairs.len() * 2);
        }
        None
    }
}

/// Decodes a 32-bit 1-slot inline cache entry into `(expected_keys_word, val_idx)`.
///
/// Encoding:
/// - `bits 0..5`: `val_idx` (`0..31`)
/// - `bits 5..7`: `space ^ 0b11` (`0b10` for `Old`, `0b01` for `Literal`; `0b00` when `ic == 0`!)
/// - `bits 7..32`: `word_idx` (`0..2^25`)
///
/// Decoding `(((ic >> 2) & !0b111) ^ 0b11_011)` takes 3 ALU ops and maps `ic == 0`
/// (uninitialized) to a `TAG_TUPLE` pointer at `(SPACE_DETACHED, 0)`, which is permanently
/// reserved as `Nil`, so it never equals a real keys tuple.
#[inline(always)]
pub const fn decode_ic(ic: u32) -> (u64, usize) {
    let ic64 = ic as u64;
    let expected_keys = ((ic64 >> 2) & !0b111) ^ 0b11_011;
    let val_idx = (ic64 & 0x1F) as usize;
    (expected_keys, val_idx)
}

#[inline(always)]
pub const fn try_encode_ic(keys_word: RawWord, val_idx: usize) -> Option<u32> {
    let space = keys_word.ptr_space();
    if (keys_word.0 & TAG_MASK) == TAG_TUPLE
        && (space == SPACE_OLD || space == SPACE_LITERAL)
        && (keys_word.0 >> 30) == 0
        && val_idx < MAX_FLATMAP_ARITY
    {
        Some((((keys_word.0 as u32) ^ 0b11_011) << 2) | (val_idx as u32))
    } else {
        None
    }
}

/// `O(1)` 1-slot inline-cached atom lookup on `FlatMap` (`conn.status`, `socket.assigns`).
/// Each `ic_slot` belongs to a specific static `key_atom_idx` instruction site (`MapKeyIC`).
#[inline(always)]
pub fn map_get_atom<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    map: BrandWord<'turn>,
    key_atom_idx: u32,
    ic_slot: &mut u32,
) -> Option<BrandWord<'turn>> {
    let w = map.raw().0;
    if (w & TAG_MASK) != TAG_BOXED {
        return None;
    }
    let slice = read.space_slice(w);
    let idx = (w >> 5) as usize;
    let tail = slice.get(idx..)?;
    let ([hdr, keys], vals) = tail.split_first_chunk::<2>()?;
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_FLATMAP {
        return None;
    }
    let (expected_keys, val_idx) = decode_ic(*ic_slot);
    if keys.0 == expected_keys
        && read
            .space_slice(keys.0)
            .get(((keys.0 >> 5) as usize) + 1 + val_idx)
            == Some(&RawWord::atom(key_atom_idx))
        && let Some(&val) = vals.get(val_idx)
    {
        return Some(BrandWord::from_raw_unchecked_brand(val));
    }
    map_get_atom_slow(read, map, key_atom_idx, ic_slot)
}

#[inline(never)]
#[cold]
fn map_get_atom_slow<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    map: BrandWord<'turn>,
    key_atom_idx: u32,
    ic_slot: &mut u32,
) -> Option<BrandWord<'turn>> {
    cold_path();
    let w = map.raw().0;
    let idx = (w >> 5) as usize;
    let tail = read.space_slice(w).get(idx..)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_FLATMAP {
        return None;
    }
    let arity = RawWord::header_payload(hdr);
    if arity == 0 || arity > MAX_FLATMAP_ARITY {
        return None;
    }
    let map_words = tail.get(..2 + arity)?;
    let keys_word = map_words[1];
    if (keys_word.0 & TAG_MASK) != TAG_TUPLE {
        return None;
    }
    let keys_idx = (keys_word.0 >> 5) as usize;
    let keys_tail = read.space_slice(keys_word.0).get(keys_idx..)?;
    let keys_hdr = keys_tail.first()?.0;
    if (keys_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(keys_hdr) != arity {
        return None;
    }
    let keys = keys_tail.get(1..1 + arity)?;
    let target = RawWord::atom(key_atom_idx);
    let val_idx = find_atom_key_fast(keys, target)?;
    if let Some(encoded) = try_encode_ic(keys_word, val_idx) {
        *ic_slot = encoded;
    }
    Some(BrandWord::from_raw_unchecked_brand(map_words[2 + val_idx]))
}

/// Exact-key `FlatMap` functional update (`%{map | key => new_val}`).
/// Reuses `keys_tuple_word` with **zero key copying**, cloning small struct bodies via
/// overlapping 4-word XMM register loads/stores (`4 × movups`) with **zero `memcpy` calls**
/// and **zero `panic_fmt` blocks**.
#[inline(always)]
pub fn update_map_exact_raw(
    heap: &mut HeapMut<'_>,
    map: RawWord,
    key_atom_idx: u32,
    new_val: RawWord,
    ic_slot: &mut u32,
) -> Result<RawWord, HeapErr> {
    let w = map.0;
    let top = heap.young_top;
    if (w & TAG_MASK) == TAG_BOXED
        && (new_val.0 & TAG_MASK) != TAG_OVERFLOW
        && top <= heap.young.len()
    {
        let (young_init, young_free) = heap.young.split_at_mut(top);
        let src_slice: &[RawWord] = match ((w >> 3) as usize) & 0b11 {
            SPACE_YOUNG => young_init,
            SPACE_OLD => &*heap.old,
            SPACE_LITERAL => heap.lit,
            _ => return update_map_exact_slow(heap, map, key_atom_idx, new_val, ic_slot),
        };
        let (expected_keys, val_idx) = decode_ic(*ic_slot);
        let idx = (w >> 5) as usize;
        if let Some(tail) = src_slice.get(idx..)
            && let Some(hdr_pair) = tail.get(..2)
        {
            let hdr = hdr_pair[0].0;
            let arity = RawWord::header_payload(hdr);
            let ks_slice: &[RawWord] = match ((hdr_pair[1].0 >> 3) as usize) & 0b11 {
                SPACE_OLD => &*heap.old,
                SPACE_LITERAL => heap.lit,
                _ => &[],
            };
            if hdr_pair[1].0 == expected_keys
                && (hdr & HDR_SUBTAG_MASK) == HDR_FLATMAP
                && val_idx < arity
                && arity <= 6
                && ks_slice.get(((hdr_pair[1].0 >> 5) as usize) + 1 + val_idx)
                    == Some(&RawWord::atom(key_atom_idx))
            {
                let total = 2 + arity;
                // OTP returns the map itself when the key already holds this value.
                if tail.get(2 + val_idx) == Some(&new_val) {
                    return Ok(map);
                }
                if let (Some(src_obj), Some(dst_obj)) =
                    (tail.get(..total), young_free.get_mut(..total))
                {
                    if total == 3 {
                        if let (Some(&s), Some(d)) =
                            (src_obj.first_chunk::<3>(), dst_obj.first_chunk_mut::<3>())
                        {
                            *d = s;
                        }
                    } else if arity >= 2 {
                        if let (Some(sh), Some(dh)) =
                            (src_obj.first_chunk::<4>(), dst_obj.first_chunk_mut::<4>())
                        {
                            *dh = *sh;
                        }
                        let tail_off = arity - 2;
                        if let (Some(st), Some(dt)) = (
                            src_obj.get(tail_off..).and_then(|s| s.first_chunk::<4>()),
                            dst_obj
                                .get_mut(tail_off..)
                                .and_then(|d| d.first_chunk_mut::<4>()),
                        ) {
                            *dt = *st;
                        }
                    }
                    if let Some(slot) = dst_obj.get_mut(2 + val_idx) {
                        *slot = new_val;
                    }
                    heap.young_top = top + total;
                    return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
                }
            }
        }
    }
    update_map_exact_slow(heap, map, key_atom_idx, new_val, ic_slot)
}

#[inline(never)]
#[cold]
fn update_map_exact_slow(
    heap: &mut HeapMut<'_>,
    map: RawWord,
    key_atom_idx: u32,
    new_val: RawWord,
    ic_slot: &mut u32,
) -> Result<RawWord, HeapErr> {
    cold_path();
    let target = RawWord::atom(key_atom_idx);
    if heap
        .object_tail(map, TAG_BOXED)
        .and_then(|t| t.first())
        .map(|h| h.0 & HDR_SUBTAG_MASK)
        == Some(HDR_HAMT_NODE)
    {
        let _ = crate::hamt::hamt_get_in_heap(heap, map, target)?;
        return crate::hamt::hamt_insert_raw(heap, map, target, new_val);
    }
    let (flags, keys_word, mut vals, val_idx) = inspect_flatmap_lookup(heap, map, target)?;
    if let Some(encoded) = try_encode_ic(keys_word, val_idx) {
        *ic_slot = encoded;
    }
    if vals[val_idx] == new_val {
        return Ok(map);
    }
    vals[val_idx] = new_val;
    let arity = vals.len();
    let total = 2 + arity;
    let any_overflow = (keys_word.0 & TAG_MASK) == TAG_OVERFLOW
        || vals.iter().any(|v| (v.0 & TAG_MASK) == TAG_OVERFLOW);
    let top = heap.young_top;
    if !any_overflow
        && let Some(end) = top.checked_add(total)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::flatmap_header(arity, flags);
        dst[1] = keys_word;
        dst[2..].copy_from_slice(&vals);
        heap.young_top = end;
        return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
    }
    Ok(heap.overflow_mut().alloc_flatmap(flags, keys_word, &vals))
}

/// General `erlang:map_get/2` lookup supporting both `FlatMap` (`<= 32` keys) and `HAMT` (`>= 33` keys).
pub fn flatmap_or_hamt_get_in_heap(
    heap: &HeapMut<'_>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    let Some(tail) = heap.object_tail(map_raw, TAG_BOXED) else {
        return Err(HeapErr::BadMap);
    };
    let Some(&hdr_word) = tail.first() else {
        return Err(HeapErr::BadMap);
    };
    if (hdr_word.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE {
        return crate::hamt::hamt_get_in_heap(heap, map_raw, target_key);
    }
    if (hdr_word.0 & HDR_SUBTAG_MASK) != HDR_FLATMAP {
        return Err(HeapErr::BadMap);
    }
    let arity = RawWord::header_payload(hdr_word.0);
    if arity > MAX_FLATMAP_ARITY {
        return Err(HeapErr::BadMap);
    }
    let Some(map_words) = tail.get(..2 + arity) else {
        return Err(HeapErr::BadMap);
    };
    if arity == 0 {
        return Err(HeapErr::BadKey);
    }
    let keys_word = map_words[1];
    let Some(keys_tail) = heap.object_tail(keys_word, TAG_TUPLE) else {
        return Err(HeapErr::BadMap);
    };
    let Some(&keys_hdr) = keys_tail.first() else {
        return Err(HeapErr::BadMap);
    };
    if (keys_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(keys_hdr.0) != arity {
        return Err(HeapErr::BadMap);
    }
    let Some(keys) = keys_tail.get(1..1 + arity) else {
        return Err(HeapErr::BadMap);
    };
    let val_idx = if target_key.is_atom() {
        find_atom_key_fast(keys, target_key).ok_or(HeapErr::BadKey)?
    } else if (target_key.0 & 0b110) == 0 {
        keys.iter()
            .position(|&k| k == target_key)
            .ok_or(HeapErr::BadKey)?
    } else {
        keys.iter()
            .position(|&k| crate::compare::beam_eq_exact_in_heap(heap, k, target_key))
            .ok_or(HeapErr::BadKey)?
    };
    Ok(map_words[2 + val_idx])
}

fn inspect_flatmap_lookup(
    heap: &HeapMut<'_>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<(u8, RawWord, Vec<RawWord>, usize), HeapErr> {
    let Some(tail) = heap.object_tail(map_raw, TAG_BOXED) else {
        return Err(HeapErr::BadMap);
    };
    let Some(&hdr_word) = tail.first() else {
        return Err(HeapErr::BadMap);
    };
    if (hdr_word.0 & HDR_SUBTAG_MASK) != HDR_FLATMAP {
        return Err(HeapErr::BadMap);
    };
    let arity = RawWord::header_payload(hdr_word.0);
    if arity > MAX_FLATMAP_ARITY {
        return Err(HeapErr::BadMap);
    };
    let Some(map_words) = tail.get(..2 + arity) else {
        return Err(HeapErr::BadMap);
    };
    if arity == 0 {
        return Err(HeapErr::BadKey);
    }
    let keys_word = map_words[1];
    let Some(keys_tail) = heap.object_tail(keys_word, TAG_TUPLE) else {
        return Err(HeapErr::BadMap);
    };
    let Some(&keys_hdr) = keys_tail.first() else {
        return Err(HeapErr::BadMap);
    };
    if (keys_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(keys_hdr.0) != arity {
        return Err(HeapErr::BadMap);
    }
    let Some(keys) = keys_tail.get(1..1 + arity) else {
        return Err(HeapErr::BadMap);
    };
    let flags = HeaderWord(hdr_word.0).flags();
    let val_idx = if target_key.is_atom() {
        find_atom_key_fast(keys, target_key).ok_or(HeapErr::BadKey)?
    } else if (target_key.0 & 0b110) == 0 {
        keys.iter()
            .position(|&k| k == target_key)
            .ok_or(HeapErr::BadKey)?
    } else {
        keys.iter()
            .position(|&k| crate::compare::beam_eq_exact_in_heap(heap, k, target_key))
            .ok_or(HeapErr::BadKey)?
    };
    Ok((flags, keys_word, map_words[2..2 + arity].to_vec(), val_idx))
}

/// Allocates a flatmap's keys, in the order given, as an ordinary tuple on `Young` (or
/// `OverflowScratch` if full). No keys yield the immediate empty tuple, as on OTP.
pub fn alloc_flatmap_keys(heap: &mut HeapMut<'_>, keys: &[RawWord]) -> RawWord {
    if keys.is_empty() {
        RawWord::EMPTY_TUPLE
    } else {
        heap.alloc_tuple(keys)
    }
}

/// Sorts `keys` in flat-map key order and allocates them as a keys tuple, returning the
/// flatmap header flags with it.
pub fn alloc_key_tuple_raw(heap: &mut HeapMut<'_>, keys: &[RawWord]) -> (u8, RawWord) {
    let mut sorted = keys.to_vec();
    if sorted.iter().all(|k| (k.0 & 0b110) == 0 && !k.is_atom()) {
        sorted.sort_by(|a, b| a.immediate_key_cmp(*b));
    } else {
        sorted.sort_by(|a, b| crate::compare::flatmap_key_cmp_in_heap(heap, None, *a, *b));
    }
    (
        compute_flatmap_flags(&sorted),
        alloc_flatmap_keys(heap, &sorted),
    )
}

/// Allocates a `FlatMap` (`<= 32` entries) from `(key, value)` pairs, sorting keys canonically.
pub fn alloc_flatmap_pairs_raw(
    heap: &mut HeapMut<'_>,
    pairs: &[(RawWord, RawWord)],
) -> Result<RawWord, HeapErr> {
    if pairs.len() > MAX_FLATMAP_ARITY {
        return Err(HeapErr::SystemLimit);
    }
    let mut kv = pairs.to_vec();
    if kv.iter().all(|(k, _)| (k.0 & 0b110) == 0 && !k.is_atom()) {
        kv.sort_by(|(ka, _), (kb, _)| ka.immediate_key_cmp(*kb));
    } else {
        kv.sort_by(|(ka, _), (kb, _)| {
            crate::compare::flatmap_key_cmp_in_heap(heap, None, *ka, *kb)
        });
    }
    let keys_raw: Vec<RawWord> = kv.iter().map(|(k, _)| *k).collect();
    let (flags, keys_tuple) = alloc_key_tuple_raw(heap, &keys_raw);
    let vals: Vec<RawWord> = kv.iter().map(|(_, v)| *v).collect();
    alloc_flatmap_with_descriptor_raw(heap, flags, keys_tuple, &vals)
}

/// Allocates a `FlatMap` sharing an existing sorted `keys_tuple` descriptor.
pub fn alloc_flatmap_with_descriptor_raw(
    heap: &mut HeapMut<'_>,
    flags: u8,
    keys_tuple: RawWord,
    vals: &[RawWord],
) -> Result<RawWord, HeapErr> {
    if vals.len() > MAX_FLATMAP_ARITY {
        return Err(HeapErr::SystemLimit);
    }
    let any_overflow = (keys_tuple.0 & TAG_MASK) == TAG_OVERFLOW
        || vals.iter().any(|v| (v.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 2 + vals.len();
    let top = heap.young_top;
    if !any_overflow
        && let Some(end) = top.checked_add(total)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::flatmap_header(vals.len(), flags);
        dst[1] = keys_tuple;
        dst[2..].copy_from_slice(vals);
        heap.young_top = end;
        return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
    }
    Ok(heap.overflow_mut().alloc_flatmap(flags, keys_tuple, vals))
}

/// Allocates a flatmap that shares `src`'s keys tuple and header flags but holds `vals`, as
/// OTP does for every update that keeps a flatmap's key set.
pub fn alloc_flatmap_sharing_keys(
    heap: &mut HeapMut<'_>,
    src: RawWord,
    vals: &[RawWord],
) -> Result<RawWord, HeapErr> {
    let (flags, keys_tuple) = flatmap_keys_word(heap, src)
        .filter(|&(_, _, arity)| arity == vals.len())
        .map(|(flags, keys, _)| (flags, keys))
        .ok_or(HeapErr::BadMap)?;
    alloc_flatmap_with_descriptor_raw(heap, flags, keys_tuple, vals)
}

/// A flatmap's `(header flags, keys tuple word, size)`, or `None` for any other term.
pub fn flatmap_keys_word(heap: &HeapMut<'_>, map: RawWord) -> Option<(u8, RawWord, usize)> {
    let [hdr, keys] = *heap.object_tail(map, TAG_BOXED)?.first_chunk::<2>()?;
    ((hdr.0 & HDR_SUBTAG_MASK) == HDR_FLATMAP).then(|| {
        (
            HeaderWord(hdr.0).flags(),
            keys,
            RawWord::header_payload(hdr.0),
        )
    })
}

/// OTP `flatmap_merge`'s one heap mutation: when two flatmaps have equal key sets and only
/// the left one's keys tuple is a literal, OTP re-points the right map at that literal tuple
/// and returns the right map, so both maps then share it. This replaces the keys word of
/// `map`, a process-heap flatmap whose own keys tuple is not a literal, with
/// `literal_keys`, and reports whether it did.
///
/// The caller proves that both keys tuples hold the same keys in the same order. Only the
/// map's own keys word changes, so its value is unchanged, and a literal pointer creates no
/// old-to-young edge, so a map in either generation may hold it.
pub fn share_literal_keys(heap: &mut HeapMut<'_>, map: RawWord, literal_keys: RawWord) -> bool {
    if (literal_keys.0 & TAG_MASK) != TAG_TUPLE || literal_keys.ptr_space() != SPACE_LITERAL {
        return false;
    }
    let words = match map.as_overflow_ref() {
        Some((TAG_BOXED, idx)) => heap
            .overflow
            .as_mut()
            .map(|ov| &mut ov.words[..])
            .zip(Some(idx)),
        Some(_) => None,
        None if (map.0 & TAG_MASK) == TAG_BOXED => {
            let idx = map.ptr_index();
            match map.ptr_space() {
                SPACE_YOUNG => heap.young.get_mut(..heap.young_top).zip(Some(idx)),
                SPACE_OLD => Some((&mut *heap.old, idx)),
                _ => None,
            }
        }
        None => None,
    };
    let Some([hdr, keys]) = words.and_then(|(w, idx)| w.get_mut(idx..)?.first_chunk_mut::<2>())
    else {
        return false;
    };
    let keys_are_literal = keys.is_direct_ptr() && keys.ptr_space() == SPACE_LITERAL;
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_FLATMAP || keys_are_literal {
        return false;
    }
    *keys = literal_keys;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::region::RegionOwner;

    #[test]
    fn flatmap_ic_lookup_simd_atom_scan_and_zero_key_copy_update() {
        let mut owner = RegionOwner::with_capacity(128, 128);
        let keys: Vec<RawWord> = (1u32..=5).map(RawWord::atom).collect();
        let kt_lit = owner.intern_literal_key_tuple(&keys);
        let map_lit = owner.intern_literal_flatmap(
            kt_lit,
            &[
                RawWord::small(100),
                RawWord::small(200),
                RawWord::small(300),
                RawWord::small(400),
                RawWord::small(500),
            ],
        );

        let mut ic_k4 = 0u32;
        let mut ic_k1 = 0u32;
        let mut ic_k5 = 0u32;
        let mut ic_missing = 0u32;
        owner
            .with_turn_read(map_lit, |read, m| {
                // Cold miss populates `ic_k4` via `ALL_ATOMS` fast scan!
                assert_eq!(
                    map_get_atom(read, m, 4, &mut ic_k4).unwrap().as_small(),
                    Some(400)
                );
                assert_ne!(ic_k4, 0);
                // Hot IC hit!
                assert_eq!(
                    map_get_atom(read, m, 4, &mut ic_k4).unwrap().as_small(),
                    Some(400)
                );
                assert!(map_get_atom(read, m, 99, &mut ic_missing).is_none());
            })
            .unwrap();

        let (updated, ov) = owner
            .with_heap_mut(|heap| {
                let mut upd_ic = ic_k4;
                update_map_exact_raw(heap, map_lit, 4, RawWord::small(444), &mut upd_ic).unwrap()
            })
            .unwrap();
        assert!(ov.is_none());
        // `update_map_exact_raw` allocated only `2 + 5 = 7` words (zero key copy!).
        assert_eq!(owner.young_used(), 7);

        owner
            .with_turn_read(updated, |read, m| {
                assert_eq!(
                    map_get_atom(read, m, 4, &mut ic_k4).unwrap().as_small(),
                    Some(444)
                );
                assert_eq!(
                    map_get_atom(read, m, 1, &mut ic_k1).unwrap().as_small(),
                    Some(100)
                );
                assert_eq!(
                    map_get_atom(read, m, 5, &mut ic_k5).unwrap().as_small(),
                    Some(500)
                );
            })
            .unwrap();
    }
}
