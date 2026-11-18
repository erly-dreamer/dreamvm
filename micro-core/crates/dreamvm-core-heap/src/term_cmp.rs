//! OTP 29 structural term equality (`=:=`, `==`) and global Erlang term ordering
//! (`<`, `=<`, `>`, `>=`) over `TurnRead<'_, '_>`, including exact `i61 <-> f64`
//! numeric comparison without `2^53` float rounding loss and OTP 27+ `-0.0 =/= +0.0`
//! exact-equality semantics.

use core::cmp::Ordering;

use dreamvm_core_word::{
    AtomTable, BrandWord, EMPTY_TUPLE_RAW, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW, RawWord, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};

use crate::binary::read_binary;
use crate::region::TurnRead;

/// Exact `i64 <-> f64` numeric comparison without precision loss above `2^53`.
#[inline]
pub fn cmp_i64_f64(i: i64, f: f64) -> Ordering {
    if f.is_nan() {
        return Ordering::Less;
    }
    // `2^63` is exactly representable in IEEE-754 `f64` (`9223372036854775808.0`).
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if f >= TWO_POW_63 {
        return Ordering::Less;
    }
    if f < (i64::MIN as f64) {
        return Ordering::Greater;
    }
    let trunc = f.trunc() as i64;
    match i.cmp(&trunc) {
        Ordering::Less => Ordering::Less,
        Ordering::Greater => Ordering::Greater,
        Ordering::Equal => {
            let frac = f - (trunc as f64);
            if frac > 0.0 {
                Ordering::Less
            } else if frac < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
    }
}

/// Exact structural equality (`=:=`), preserving `1 =/= 1.0` and `+0.0 =/= -0.0` (OTP 27+).
pub fn term_eq_exact<'a, 'turn>(read: &'a TurnRead<'a, 'turn>, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    match (a.tag(), b.tag()) {
        (TAG_CONS, TAG_CONS) => {
            let (Some((ha, ta)), Some((hb, tb))) = (
                read.as_cons(BrandWord::from_raw_unchecked_brand(a)),
                read.as_cons(BrandWord::from_raw_unchecked_brand(b)),
            ) else {
                return false;
            };
            term_eq_exact(read, ha.raw(), hb.raw()) && term_eq_exact(read, ta.raw(), tb.raw())
        }
        (TAG_TUPLE, TAG_TUPLE) => {
            let sa = read.space_slice(a.0);
            let sb = read.space_slice(b.0);
            let (ia, ib) = (a.ptr_index(), b.ptr_index());
            let (Some(&ha), Some(&hb)) = (sa.get(ia), sb.get(ib)) else {
                return false;
            };
            if (ha.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || ha != hb {
                return false;
            }
            let arity = RawWord::header_payload(ha.0);
            let (Some(ea), Some(eb)) = (
                sa.get(ia + 1..ia + 1 + arity),
                sb.get(ib + 1..ib + 1 + arity),
            ) else {
                return false;
            };
            ea.iter()
                .zip(eb.iter())
                .all(|(&x, &y)| term_eq_exact(read, x, y))
        }
        (TAG_BOXED, TAG_BOXED) => boxed_eq(read, a, b, true),
        _ => false,
    }
}

/// Arithmetic-coercing structural equality (`==`), where `1 == 1.0` and `+0.0 == -0.0`.
pub fn term_eq_arith<'a, 'turn>(read: &'a TurnRead<'a, 'turn>, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    if let (Some(na), Some(nb)) = (as_num(read, a), as_num(read, b)) {
        return num_cmp(na, nb) == Ordering::Equal;
    }
    match (a.tag(), b.tag()) {
        (TAG_CONS, TAG_CONS) => {
            let (Some((ha, ta)), Some((hb, tb))) = (
                read.as_cons(BrandWord::from_raw_unchecked_brand(a)),
                read.as_cons(BrandWord::from_raw_unchecked_brand(b)),
            ) else {
                return false;
            };
            term_eq_arith(read, ha.raw(), hb.raw()) && term_eq_arith(read, ta.raw(), tb.raw())
        }
        (TAG_TUPLE, TAG_TUPLE) => {
            let sa = read.space_slice(a.0);
            let sb = read.space_slice(b.0);
            let (ia, ib) = (a.ptr_index(), b.ptr_index());
            let (Some(&ha), Some(&hb)) = (sa.get(ia), sb.get(ib)) else {
                return false;
            };
            if (ha.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || ha != hb {
                return false;
            }
            let arity = RawWord::header_payload(ha.0);
            let (Some(ea), Some(eb)) = (
                sa.get(ia + 1..ia + 1 + arity),
                sb.get(ib + 1..ib + 1 + arity),
            ) else {
                return false;
            };
            ea.iter()
                .zip(eb.iter())
                .all(|(&x, &y)| term_eq_arith(read, x, y))
        }
        (TAG_BOXED, TAG_BOXED) => boxed_eq(read, a, b, false),
        _ => false,
    }
}

/// Global Erlang term order (`number < atom < reference < fun < port < pid < tuple < map < nil < list < bitstring`).
pub fn term_cmp_erlang<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let ka = term_order_rank(read, a);
    let kb = term_order_rank(read, b);
    if ka != kb {
        return ka.cmp(&kb);
    }
    match ka {
        // 0: Number (`Small` or `Float`)
        0 => {
            let na = as_num(read, a).unwrap_or(NumVal::Int(0));
            let nb = as_num(read, b).unwrap_or(NumVal::Int(0));
            num_cmp(na, nb)
        }
        // 1: Atom (lexicographical by UTF-8 codepoint order when `AtomTable` is supplied!)
        1 => {
            let ia = a.as_atom().unwrap_or(0);
            let ib = b.as_atom().unwrap_or(0);
            if let Some(tbl) = atoms
                && let (Some(sa), Some(sb)) = (tbl.resolve(ia), tbl.resolve(ib))
            {
                return sa.cmp(&sb);
            }
            ia.cmp(&ib)
        }
        // 2..=5: Reference, Closure, Port, Pid
        2..=5 => a.0.cmp(&b.0),
        // 6: Tuple (`{}` = arity 0, `TAG_TUPLE` = arity N; ordered by arity first, then elements!)
        6 => {
            if a.0 == EMPTY_TUPLE_RAW {
                return Ordering::Less;
            }
            if b.0 == EMPTY_TUPLE_RAW {
                return Ordering::Greater;
            }
            let sa = read.space_slice(a.0);
            let sb = read.space_slice(b.0);
            let (ia, ib) = (a.ptr_index(), b.ptr_index());
            let aa = sa
                .get(ia)
                .map(|h| RawWord::header_payload(h.0))
                .unwrap_or(0);
            let ab = sb
                .get(ib)
                .map(|h| RawWord::header_payload(h.0))
                .unwrap_or(0);
            if aa != ab {
                return aa.cmp(&ab);
            }
            for k in 1..=aa {
                let c = term_cmp_erlang(read, atoms, sa[ia + k], sb[ib + k]);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        }
        // 7: Map (ordered by size, then sorted keys in exact/map-key order, then values!)
        7 => {
            let mut pa = collect_map_pairs(read, a);
            let mut pb = collect_map_pairs(read, b);
            if pa.len() != pb.len() {
                return pa.len().cmp(&pb.len());
            }
            pa.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, atoms, *ka, *kb));
            pb.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, atoms, *ka, *kb));
            for ((ka_i, _), (kb_i, _)) in pa.iter().zip(pb.iter()) {
                let kc = map_key_cmp(read, atoms, *ka_i, *kb_i);
                if kc != Ordering::Equal {
                    return kc;
                }
            }
            for ((_, va_i), (_, vb_i)) in pa.iter().zip(pb.iter()) {
                let vc = term_cmp_erlang(read, atoms, *va_i, *vb_i);
                if vc != Ordering::Equal {
                    return vc;
                }
            }
            Ordering::Equal
        }
        // 8: Nil (`a == b` already handled above)
        8 => Ordering::Equal,
        // 9: Cons list (lexicographical element-by-element + tail)
        9 => {
            let mut ca = a;
            let mut cb = b;
            while ca.tag() == TAG_CONS && cb.tag() == TAG_CONS {
                let (Some((ha, ta)), Some((hb, tb))) = (
                    read.as_cons(BrandWord::from_raw_unchecked_brand(ca)),
                    read.as_cons(BrandWord::from_raw_unchecked_brand(cb)),
                ) else {
                    break;
                };
                let hc = term_cmp_erlang(read, atoms, ha.raw(), hb.raw());
                if hc != Ordering::Equal {
                    return hc;
                }
                ca = ta.raw();
                cb = tb.raw();
                if ca == cb {
                    return Ordering::Equal;
                }
            }
            term_cmp_erlang(read, atoms, ca, cb)
        }
        // 10: Binary / Bitstring
        _ => {
            let ba = read_binary(read, BrandWord::from_raw_unchecked_brand(a));
            let bb = read_binary(read, BrandWord::from_raw_unchecked_brand(b));
            if let (Some(va), Some(vb)) = (ba, bb) {
                return va.as_slice().cmp(vb.as_slice());
            }
            a.0.cmp(&b.0)
        }
    }
}

/// OTP map-key order (`Integer < Float` instead of numeric coercion!).
pub fn map_key_cmp<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    match (as_num(read, a), as_num(read, b)) {
        (Some(NumVal::Int(ia)), Some(NumVal::Int(ib))) => ia.cmp(&ib),
        (Some(NumVal::Int(_)), Some(NumVal::Float(_))) => Ordering::Less,
        (Some(NumVal::Float(_)), Some(NumVal::Int(_))) => Ordering::Greater,
        (Some(NumVal::Float(fa)), Some(NumVal::Float(fb))) => fa.total_cmp(&fb),
        _ => term_cmp_erlang(read, atoms, a, b),
    }
}

#[derive(Clone, Copy)]
enum NumVal {
    Int(i64),
    Float(f64),
}

#[inline(always)]
fn as_num(read: &TurnRead<'_, '_>, w: RawWord) -> Option<NumVal> {
    if let Some(i) = w.as_small() {
        return Some(NumVal::Int(i));
    }
    read.as_float(BrandWord::from_raw_unchecked_brand(w))
        .map(NumVal::Float)
}

#[inline(always)]
fn num_cmp(a: NumVal, b: NumVal) -> Ordering {
    match (a, b) {
        (NumVal::Int(ia), NumVal::Int(ib)) => ia.cmp(&ib),
        (NumVal::Float(fa), NumVal::Float(fb)) => {
            if fa == fb {
                Ordering::Equal
            } else if fa < fb {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (NumVal::Int(i), NumVal::Float(f)) => cmp_i64_f64(i, f),
        (NumVal::Float(f), NumVal::Int(i)) => cmp_i64_f64(i, f).reverse(),
    }
}

fn term_order_rank(read: &TurnRead<'_, '_>, w: RawWord) -> u8 {
    if w.as_small().is_some() {
        return 0;
    }
    if w.0 == NIL_RAW {
        return 8;
    }
    if w.0 == EMPTY_TUPLE_RAW || w.tag() == TAG_TUPLE {
        return 6;
    }
    if w.tag() == TAG_CONS {
        return 9;
    }
    match w.0 & IMM_BYTE_MASK {
        IMM_ATOM_TAG => return 1,
        IMM_PORT_TAG => return 4,
        IMM_PID_TAG => return 5,
        _ => {}
    }
    if w.tag() == TAG_BOXED
        && let Some(hdr) = read.space_slice(w.0).get(w.ptr_index())
    {
        return match hdr.0 & HDR_SUBTAG_MASK {
            HDR_FLOAT => 0,
            HDR_LOCAL_REF => 2,
            HDR_CLOSURE => 3,
            HDR_FLATMAP | HDR_HAMT_NODE => 7,
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => 10,
            _ => 11,
        };
    }
    11
}

fn boxed_eq<'a, 'turn>(read: &'a TurnRead<'a, 'turn>, a: RawWord, b: RawWord, exact: bool) -> bool {
    let sa = read.space_slice(a.0);
    let sb = read.space_slice(b.0);
    let (ia, ib) = (a.ptr_index(), b.ptr_index());
    let (Some(&ha), Some(&hb)) = (sa.get(ia), sb.get(ib)) else {
        return false;
    };
    let sub_a = ha.0 & HDR_SUBTAG_MASK;
    let sub_b = hb.0 & HDR_SUBTAG_MASK;

    if sub_a == HDR_FLOAT && sub_b == HDR_FLOAT {
        let (Some(&ba), Some(&bb)) = (sa.get(ia + 1), sb.get(ib + 1)) else {
            return false;
        };
        return if exact {
            ba.0 == bb.0
        } else {
            f64::from_bits(ba.0) == f64::from_bits(bb.0)
        };
    }

    if matches!(sub_a, HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN)
        && matches!(sub_b, HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN)
    {
        let va = read_binary(read, BrandWord::from_raw_unchecked_brand(a));
        let vb = read_binary(read, BrandWord::from_raw_unchecked_brand(b));
        if let (Some(ba), Some(bb)) = (va, vb) {
            return ba.as_slice() == bb.as_slice();
        }
        return false;
    }

    if matches!(sub_a, HDR_FLATMAP | HDR_HAMT_NODE) && matches!(sub_b, HDR_FLATMAP | HDR_HAMT_NODE)
    {
        let mut pa = collect_map_pairs(read, a);
        let mut pb = collect_map_pairs(read, b);
        if pa.len() != pb.len() {
            return false;
        }
        pa.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, None, *ka, *kb));
        pb.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, None, *ka, *kb));
        if exact {
            return pa.iter().zip(pb.iter()).all(|((ka, va), (kb, vb))| {
                term_eq_exact(read, *ka, *kb) && term_eq_exact(read, *va, *vb)
            });
        } else {
            // In OTP 29 (`erts_cmp_compound`), map keys are ALWAYS matched by exact identity
            // (`#{1 => a} == #{1.0 => a}` is `false`, `#{0.0 => a} == #{-0.0 => a}` is `false`),
            // while corresponding map values are compared with arithmetic equality (`==`).
            return pa.iter().zip(pb.iter()).all(|((ka, va), (kb, vb))| {
                term_eq_exact(read, *ka, *kb) && term_eq_arith(read, *va, *vb)
            });
        }
    }

    if sub_a == HDR_CLOSURE && sub_b == HDR_CLOSURE {
        let len_a = RawWord::header_payload(ha.0);
        let len_b = RawWord::header_payload(hb.0);
        if len_a != len_b || ((ha.0 >> 7) & 0xFF) != ((hb.0 >> 7) & 0xFF) {
            return false;
        }
        if sa.get(ia + 1) != sb.get(ib + 1) {
            return false;
        }
        for k in 0..len_a {
            let ok = if exact {
                term_eq_exact(read, sa[ia + 2 + k], sb[ib + 2 + k])
            } else {
                term_eq_arith(read, sa[ia + 2 + k], sb[ib + 2 + k])
            };
            if !ok {
                return false;
            }
        }
        return true;
    }

    if sub_a == HDR_LOCAL_REF && sub_b == HDR_LOCAL_REF {
        return sa.get(ia + 1) == sb.get(ib + 1);
    }

    false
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
