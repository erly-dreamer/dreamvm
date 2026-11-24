//! OTP 29 structural term equality (`=:=`, `==`) and global Erlang term ordering
//! (`<`, `=<`, `>`, `>=`) over `TurnRead<'_, '_>`, including exact `i61 <-> f64`
//! numeric comparison without `2^53` float rounding loss and OTP 27+ `-0.0 =/= +0.0`
//! exact-equality semantics.

use core::cmp::Ordering;

use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_SUBTAG_MASK, RawWord, TAG_BOXED, TAG_MASK,
};

use crate::compare::{
    beam_cmp_with_atom_table, beam_eq_arith, beam_eq_exact, beam_eq_exact_with_atom_table,
};
use crate::region::TurnRead;

/// Exact `i64 <-> f64` numeric comparison without precision loss above `2^53`.
#[inline]
pub fn cmp_i64_f64(i: i64, f: f64) -> Ordering {
    crate::bigint::cmp_i64_f64_lossless(i, f)
}

/// Exact structural equality (`=:=`), preserving `1 =/= 1.0` and `+0.0 =/= -0.0` (OTP 27+/29).
#[inline]
pub fn term_eq_exact<'a, 'turn>(read: &'a TurnRead<'a, 'turn>, a: RawWord, b: RawWord) -> bool {
    beam_eq_exact(*read, a, b)
}

/// Exact structural equality (`=:=`) resolving local closures via `AtomTable::fun_table()`.
#[inline]
pub fn term_eq_exact_with_atoms<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    beam_eq_exact_with_atom_table(*read, atoms, a, b)
}

/// Arithmetic-coercing structural equality (`==`), where `1 == 1.0` and `+0.0 == -0.0`.
#[inline]
pub fn term_eq_arith<'a, 'turn>(read: &'a TurnRead<'a, 'turn>, a: RawWord, b: RawWord) -> bool {
    beam_eq_arith(*read, a, b)
}

/// Global Erlang term order (`number < atom < reference < fun < port < pid < tuple < map < nil < list < bitstring`).
#[inline]
pub fn term_cmp_erlang<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    beam_cmp_with_atom_table(*read, atoms, a, b, false)
}

/// OTP map-key order (`Integer < Float`, `-0.0 < +0.0`).
#[inline]
pub fn map_key_cmp<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    beam_cmp_with_atom_table(*read, atoms, a, b, true)
}

/// The number of entries in a map, read from its header (a flatmap) or head node (a trie);
/// `None` for a non-map.
pub fn map_size(src: &impl crate::etf_wire::RawWordSource, map: RawWord) -> Option<usize> {
    let tail = src.read_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP => Some(RawWord::header_payload(hdr)),
        HDR_HAMT_NODE => crate::hamt::hamt_head_size(tail),
        _ => None,
    }
}

/// The `(key, value)` pairs of a map in OTP's iteration order (`maps:to_list/1`); empty for a
/// non-map.
pub fn collect_map_pairs(read: &TurnRead<'_, '_>, map: RawWord) -> Vec<(RawWord, RawWord)> {
    crate::etf_wire::collect_map_pairs_iter(read, map).unwrap_or_default()
}

/// Exact-equality (`=:=`) map lookup supporting `FlatMap`, large-map trie, and compound keys.
pub fn map_get_general<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    map: RawWord,
    key: RawWord,
    ic_slot: Option<&mut u32>,
) -> Result<Option<RawWord>, crate::region::HeapErr> {
    map_get_general_with_atoms(read, None, map, key, ic_slot)
}

/// [`map_get_general`] resolving local closure keys via `AtomTable::fun_table()`.
pub fn map_get_general_with_atoms<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    map: RawWord,
    key: RawWord,
    ic_slot: Option<&mut u32>,
) -> Result<Option<RawWord>, crate::region::HeapErr> {
    use crate::flatmap::map_get_atom;
    use crate::hamt::hamt_get_with_atoms;
    use crate::region::HeapErr;

    if map.tag() != TAG_BOXED {
        return Err(HeapErr::BadMap);
    }
    let s = read.space_slice(map.0);
    let idx = map.ptr_index();
    let Some(&hdr) = s.get(idx) else {
        return Err(HeapErr::BadMap);
    };
    let sub = hdr.0 & HDR_SUBTAG_MASK;
    match sub {
        HDR_FLATMAP => {
            if let (Some(atom_idx), Some(slot)) = (key.as_atom(), ic_slot)
                && let Some(bw) = map_get_atom(
                    read,
                    BrandWord::from_raw_unchecked_brand(map),
                    atom_idx,
                    slot,
                )
            {
                return Ok(Some(bw.raw()));
            }
            let arity = RawWord::header_payload(hdr.0);
            if arity == 0 {
                return Ok(None);
            }
            let Some(&kt_word) = s.get(idx + 1) else {
                return Err(HeapErr::BadMap);
            };
            let ks_slice = read.space_slice(kt_word.0);
            let kt_idx = kt_word.ptr_index();
            let (Some(keys), Some(vals)) = (
                ks_slice.get(kt_idx + 1..kt_idx + 1 + arity),
                s.get(idx + 2..idx + 2 + arity),
            ) else {
                return Err(HeapErr::BadMap);
            };
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                if term_eq_exact_with_atoms(read, atoms, k, key) {
                    return Ok(Some(v));
                }
            }
            Ok(None)
        }
        HDR_HAMT_NODE => Ok(hamt_get_with_atoms(
            read,
            atoms,
            BrandWord::from_raw_unchecked_brand(map),
            BrandWord::from_raw_unchecked_brand(key),
        )
        .map(|bw| bw.raw())),
        _ => Err(HeapErr::BadMap),
    }
}
