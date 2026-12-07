//! Elixir struct and small map (`<= 32` keys) representation: as on OTP, a `FlatMap` is
//! `[header, keys, V1..Vn]` where `keys` is an ordinary tuple (`{}` when empty) that map
//! versions with the same key set share. The header carries the keys' flags.
//! Atom lookups use a chunked scan and can cache a key slot in `MapKeyIC`.
//! Updating an existing flatmap value shares the keys tuple with the original map
//! (large-map updates go through the trie, which copies inline pairs).

use core::hint::cold_path;

use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord,
    RawWord, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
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

/// Portable chunked branchless atom-key scan using `[RawWord]::as_chunks()` and
/// `u32::lowest_one()`, written in **100% `#![forbid(unsafe_code)]` safe Rust**.
///
/// The 4-wide `[RawWord; 4]` chunk loop (selected when `avx2` is enabled at compile
/// time, or on `aarch64`) is laid out to auto-vectorize; the exact instructions
/// (`vpbroadcastq` + `vpcmpeqq` + `tzcntl`, or NEON `cmeq`) depend on the build's
/// target flags and compiler, so any instruction-level claim should be checked
/// against the built artifact. The loop shape also avoids calling
/// `#[target_feature]` functions from a non-`#[target_feature]` context (rustc
/// `target_feature_11`, E0133). On baseline targets, the 2-wide `[RawWord; 2]`
/// chunk loop keeps register pressure low on small maps/structs.
#[inline(always)]
pub fn find_atom_key_fast(keys: &[RawWord], needle: RawWord) -> Option<usize> {
    #[cfg(any(target_feature = "avx2", target_arch = "aarch64"))]
    {
        let (quads, rem) = keys.as_chunks::<4>();
        for (q_idx, &[k0, k1, k2, k3]) in quads.iter().enumerate() {
            let mask = u32::from(k0 == needle)
                | (u32::from(k1 == needle) << 1)
                | (u32::from(k2 == needle) << 2)
                | (u32::from(k3 == needle) << 3);
            if let Some(lane) = mask.lowest_one() {
                return Some(q_idx * 4 + (lane as usize));
            }
        }
        for (i, &k) in rem.iter().enumerate() {
            if k == needle {
                return Some(quads.len() * 4 + i);
            }
        }
        None
    }
    #[cfg(not(any(target_feature = "avx2", target_arch = "aarch64")))]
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

/// Inline-cached atom lookup on `FlatMap` (`conn.status`, `socket.assigns`). A
/// populated, matching cache slot answers in `O(1)`; any other case falls back to
/// `map_get_atom_slow`, which scans the keys tuple and repopulates the slot.
/// The hit path trusts the canonical flatmap shape (`<= 32` keys, keys-tuple arity
/// matching the header, same-owner storage as produced by this crate) and
/// revalidates the hint by matching the cached atom before reading the value slot.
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
        return if (w & TAG_MASK) == TAG_OVERFLOW {
            map_get_atom_slow(read, map, key_atom_idx, ic_slot)
        } else {
            None
        };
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
    let tail = read.object_slice(map.raw(), TAG_BOXED)?;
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
    let keys_tail = read.object_slice(keys_word, TAG_TUPLE)?;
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

/// Exact-key map functional update (`%{map | key => new_val}`). FlatMap branches
/// reuse `keys_tuple_word` with **zero key copying**: a same-value update returns
/// the original map unchanged, the eligible small hot path copies the checked map
/// window with fixed-size chunk copies, and anything else takes the general cold
/// path. A large-map (HAMT) input instead goes through the inserting traversal,
/// which copies inline pairs. The committed word-count test (seven words for a
/// five-entry changed-value flatmap update) is evidence for that case, not a claim
/// about a particular instruction mix.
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
            SPACE_OLD => heap.old,
            SPACE_LITERAL => heap.lit.newest(heap.lit_upgrade.as_ref()),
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
                SPACE_OLD => heap.old,
                SPACE_LITERAL => heap.lit.newest(heap.lit_upgrade.as_ref()),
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
        let _ = crate::hamt::hamt_get_in_heap(heap, None, map, target)?;
        return crate::hamt::hamt_insert_raw(heap, None, map, target, new_val);
    }
    let (flags, keys_word, arity, val_idx, vals) = {
        let view = flatmap_view(heap, map)?;
        let val_idx = find_atom_key_fast(view.keys, target).ok_or(HeapErr::BadKey)?;
        if let Some(encoded) = try_encode_ic(view.keys_word, val_idx) {
            *ic_slot = encoded;
        }
        // Return the original map when the key already holds this value,
        // before staging any copy of the values.
        if view.vals[val_idx] == new_val {
            return Ok(map);
        }
        (
            view.flags,
            view.keys_word,
            view.arity,
            val_idx,
            view.vals.to_vec(),
        )
    };
    let mut vals = vals;
    vals[val_idx] = new_val;
    debug_assert_eq!(vals.len(), arity);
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

/// A checked, borrowed projection of a canonical `FlatMap`: header flags, keys-tuple
/// word, and the key and value slices of one map instance.
struct FlatmapView<'a> {
    flags: u8,
    keys_word: RawWord,
    arity: usize,
    keys: &'a [RawWord],
    vals: &'a [RawWord],
}

/// Validates the boxed flatmap envelope (`HDR_FLATMAP`, `<= 32` keys, matching
/// keys-tuple tuple-header arity) and returns its borrowed key/value slices, or
/// `HeapErr::BadMap` (`HeapErr::BadKey` for an empty map, whose keys word is the
/// immediate empty tuple).
fn flatmap_view<'a>(heap: &'a HeapMut<'_>, map_raw: RawWord) -> Result<FlatmapView<'a>, HeapErr> {
    let tail = heap
        .object_tail(map_raw, TAG_BOXED)
        .ok_or(HeapErr::BadMap)?;
    let hdr_word = *tail.first().ok_or(HeapErr::BadMap)?;
    if (hdr_word.0 & HDR_SUBTAG_MASK) != HDR_FLATMAP {
        return Err(HeapErr::BadMap);
    }
    let arity = RawWord::header_payload(hdr_word.0);
    if arity > MAX_FLATMAP_ARITY {
        return Err(HeapErr::BadMap);
    }
    if arity == 0 {
        return Err(HeapErr::BadKey);
    }
    let map_words = tail.get(..2 + arity).ok_or(HeapErr::BadMap)?;
    let keys_word = map_words[1];
    let keys_tail = heap
        .object_tail(keys_word, TAG_TUPLE)
        .ok_or(HeapErr::BadMap)?;
    let keys_hdr = *keys_tail.first().ok_or(HeapErr::BadMap)?;
    if (keys_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(keys_hdr.0) != arity {
        return Err(HeapErr::BadMap);
    }
    Ok(FlatmapView {
        flags: HeaderWord(hdr_word.0).flags(),
        keys_word,
        arity,
        keys: keys_tail.get(1..1 + arity).ok_or(HeapErr::BadMap)?,
        vals: map_words.get(2..2 + arity).ok_or(HeapErr::BadMap)?,
    })
}

/// General `erlang:map_get/2` lookup by `=:=` supporting both `FlatMap` (`<= 32` keys) and
/// `HAMT` (`>= 33` keys).
pub fn flatmap_or_hamt_get_in_heap(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    map_raw: RawWord,
    target_key: RawWord,
) -> Result<RawWord, HeapErr> {
    let is_hamt = heap
        .object_tail(map_raw, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE);
    if is_hamt {
        return crate::hamt::hamt_get_in_heap(heap, atoms, map_raw, target_key);
    }
    let view = flatmap_view(heap, map_raw)?;
    let val_idx = if target_key.is_atom() {
        find_atom_key_fast(view.keys, target_key).ok_or(HeapErr::BadKey)?
    } else if (target_key.0 & 0b110) == 0 {
        view.keys
            .iter()
            .position(|&k| k == target_key)
            .ok_or(HeapErr::BadKey)?
    } else {
        view.keys
            .iter()
            .position(|&k| crate::compare::beam_eq_exact_in_heap(heap, atoms, k, target_key))
            .ok_or(HeapErr::BadKey)?
    };
    Ok(view.vals[val_idx])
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

/// Sorts `keys` in DREAM flat-map key order and allocates them as a keys tuple.
/// All-atom maps sort by ascending `RawWord::atom(idx).0`; all-immediate non-atom
/// maps sort with `RawWord::immediate_key_cmp`; any other mix sorts structurally
/// with `beam_cmp_in_heap(..., exact = true)` and no atom-name resolver.
///
/// Preconditions: at most `MAX_FLATMAP_ARITY` keys (debug-asserted; the fixed staging
/// buffer slices to the given length) and no duplicate keys. Staging itself uses a
/// fixed stack array; only the structural-comparison sort branch may allocate a work
/// `Vec` inside `beam_cmp_in_heap`.
pub fn alloc_key_tuple_raw(heap: &mut HeapMut<'_>, keys: &[RawWord]) -> (u8, RawWord) {
    let n = keys.len();
    debug_assert!(n <= MAX_FLATMAP_ARITY);
    if n == 0 {
        return (compute_flatmap_flags(&[]), RawWord::EMPTY_TUPLE);
    }
    let mut sorted = [RawWord::nil(); MAX_FLATMAP_ARITY];
    let slice = &mut sorted[..n];
    slice.copy_from_slice(keys);
    if slice.iter().all(|k| k.is_atom()) {
        slice.sort_unstable_by_key(|k| k.0);
    } else if slice.iter().all(|k| (k.0 & 0b110) == 0 && !k.is_atom()) {
        slice.sort_unstable_by(|a, b| a.immediate_key_cmp(*b));
    } else {
        slice.sort_by(|a, b| crate::compare::beam_cmp_in_heap(heap, None, *a, *b, true));
    }
    (
        compute_flatmap_flags(slice),
        alloc_flatmap_keys(heap, slice),
    )
}

/// Allocates a `FlatMap` (`<= 32` entries) from `(key, value)` pairs with a single sort.
/// Pairs must already have distinct keys (upstream callers such as the codecs
/// deduplicate first); staging uses fixed stack arrays.
pub fn alloc_flatmap_pairs_raw(
    heap: &mut HeapMut<'_>,
    pairs: &[(RawWord, RawWord)],
) -> Result<RawWord, HeapErr> {
    alloc_flatmap_pairs_with_atoms_raw(heap, None, pairs)
}

/// Allocates a `FlatMap` (`<= 32` entries) from `(key, value)` pairs with a single
/// sort: all-atom maps sort by ascending `RawWord::atom(idx).0`; all-immediate
/// non-atom maps sort with `RawWord::immediate_key_cmp`; any other mix sorts
/// structurally with `beam_cmp_in_heap(..., exact = true)`, which may allocate a
/// work `Vec`. Pairs must already have distinct keys.
pub fn alloc_flatmap_pairs_with_atoms_raw(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    pairs: &[(RawWord, RawWord)],
) -> Result<RawWord, HeapErr> {
    let n = pairs.len();
    if n > MAX_FLATMAP_ARITY {
        return Err(HeapErr::SystemLimit);
    }
    if n == 0 {
        return alloc_flatmap_with_descriptor_raw(
            heap,
            compute_flatmap_flags(&[]),
            RawWord::EMPTY_TUPLE,
            &[],
        );
    }
    let mut kv = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
    let kv_slice = &mut kv[..n];
    kv_slice.copy_from_slice(pairs);
    if kv_slice.iter().all(|(k, _)| k.is_atom()) {
        kv_slice.sort_unstable_by_key(|(k, _)| k.0);
    } else if kv_slice
        .iter()
        .all(|(k, _)| (k.0 & 0b110) == 0 && !k.is_atom())
    {
        kv_slice.sort_unstable_by(|(ka, _), (kb, _)| ka.immediate_key_cmp(*kb));
    } else {
        kv_slice.sort_by(|(ka, _), (kb, _)| {
            crate::compare::beam_cmp_in_heap(heap, atoms, *ka, *kb, true)
        });
    }
    let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
    let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
    for (i, &(k, v)) in kv_slice.iter().enumerate() {
        keys[i] = k;
        vals[i] = v;
    }
    let flags = compute_flatmap_flags(&keys[..n]);
    let keys_tuple = alloc_flatmap_keys(heap, &keys[..n]);
    alloc_flatmap_with_descriptor_raw(heap, flags, keys_tuple, &vals[..n])
}

/// Allocates a `FlatMap` sharing an existing sorted `keys_tuple` descriptor. The descriptor
/// is trusted: `keys_tuple` must be a same-owner tuple whose arity equals `vals.len()` and
/// whose order matches `flags` and the value positions (as produced by
/// [`alloc_key_tuple_raw`] / [`alloc_flatmap_pairs_raw`]); only the value count is checked here.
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

/// A flatmap's keys and values, position by position; both are empty for `#{}`. `None`
/// for any other term.
pub fn flatmap_entries_in_heap<'h>(
    heap: &'h HeapMut<'_>,
    map: RawWord,
) -> Option<(&'h [RawWord], &'h [RawWord])> {
    match flatmap_view(heap, map) {
        Ok(view) => Some((view.keys, view.vals)),
        // `flatmap_view` reports only the empty map this way.
        Err(HeapErr::BadKey) => Some((&[], &[])),
        Err(_) => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::region::RegionOwner;

    #[test]
    fn flatmap_ic_lookup_atom_scan_and_zero_key_copy_update() {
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
