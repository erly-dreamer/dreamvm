//! OTP 29 structural term equality (`=:=`, `==`) and global Erlang term ordering
//! (`<`, `=<`, `>`, `>=`) over `TurnRead<'_, '_>`, including exact `i61 <-> f64`
//! numeric comparison without `2^53` float rounding loss and OTP 27+ `-0.0 =/= +0.0`
//! exact-equality semantics.

use core::cmp::Ordering;

use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_KEY_TUPLE, HDR_SUBTAG_MASK, RawWord,
    TAG_BOXED, TAG_CONS,
};

use crate::compare::{beam_cmp_with_atom_table, beam_eq_arith, beam_eq_exact};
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
    beam_cmp_with_atom_table(*read, atoms, a, b, true)
}

/// OTP's flat-map key order (`erts_cmp_flatmap_keys` in `erl_utils.h`): two atoms compare
/// by atom index, any other pair by exact term order. Every flat map stores its keys in
/// this order, however it was built, so maps iterate, print and compare alike.
#[inline]
pub fn flatmap_key_cmp<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    match (a.as_atom(), b.as_atom()) {
        (Some(ia), Some(ib)) => ia.cmp(&ib),
        _ => map_key_cmp(read, atoms, a, b),
    }
}

/// Collects `(key, val)` pairs from either a `FlatMap` or a 32-way `HAMT` node.
pub fn collect_map_pairs(read: &TurnRead<'_, '_>, map: RawWord) -> Vec<(RawWord, RawWord)> {
    let mut out = Vec::new();
    if map.tag() != TAG_BOXED {
        return out;
    }
    let s = read.space_slice(map.0);
    let idx = map.ptr_index();
    let Some(&hdr) = s.get(idx) else {
        return out;
    };
    match hdr.0 & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr.0);
            if arity == 0 {
                return out;
            }
            let Some(&kt_word) = s.get(idx + 1) else {
                return out;
            };
            let ks_slice = read.space_slice(kt_word.0);
            let kt_idx = kt_word.ptr_index();
            let Some(&kt_hdr) = ks_slice.get(kt_idx) else {
                return out;
            };
            if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE {
                return out;
            }
            if let (Some(keys), Some(vals)) = (
                ks_slice.get(kt_idx + 1..kt_idx + 1 + arity),
                s.get(idx + 2..idx + 2 + arity),
            ) {
                for (&k, &v) in keys.iter().zip(vals.iter()) {
                    out.push((k, v));
                }
            }
        }
        HDR_HAMT_NODE => {
            collect_hamt_rec(read, map, &mut out);
        }
        _ => {}
    }
    out
}

fn collect_hamt_rec(read: &TurnRead<'_, '_>, node: RawWord, out: &mut Vec<(RawWord, RawWord)>) {
    if node.tag() != TAG_BOXED {
        return;
    }
    let s = read.space_slice(node.0);
    let idx = node.ptr_index();
    let Some(&hdr) = s.get(idx) else {
        return;
    };
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
        return;
    }
    let len = RawWord::hamt_child_len(hdr.0);
    let Some(children) = s.get(idx + 1..idx + 1 + len) else {
        return;
    };
    for &c in children {
        if c.tag() == TAG_CONS {
            if let Some((k, v)) = read.as_cons(BrandWord::from_raw_unchecked_brand(c)) {
                out.push((k.raw(), v.raw()));
            }
        } else {
            collect_hamt_rec(read, c, out);
        }
    }
}

/// Exact-equality (`=:=`) map lookup supporting `FlatMap`, 32-way `HAMT`, and compound keys.
pub fn map_get_general<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    map: RawWord,
    key: RawWord,
    ic_slot: Option<&mut u32>,
) -> Result<Option<RawWord>, crate::region::HeapErr> {
    use crate::flatmap::map_get_atom;
    use crate::hamt::hamt_get;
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
                if term_eq_exact(read, k, key) {
                    return Ok(Some(v));
                }
            }
            Ok(None)
        }
        HDR_HAMT_NODE => {
            if !key.is_direct_ptr() {
                return Ok(hamt_get(
                    read,
                    BrandWord::from_raw_unchecked_brand(map),
                    BrandWord::from_raw_unchecked_brand(key),
                )
                .map(|bw| bw.raw()));
            }
            let pairs = collect_map_pairs(read, map);
            for (k, v) in pairs {
                if term_eq_exact(read, k, key) {
                    return Ok(Some(v));
                }
            }
            Ok(None)
        }
        _ => Err(HeapErr::BadMap),
    }
}
