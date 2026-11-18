//! OTP 29 total term ordering (`<`, `=<`, `>`, `>=`) and exact/arithmetic equality
//! (`=:=`, `==`) over `TurnRead<'_, '_>`:
//! - Global type rank: `Number < Atom < Reference < Fun < Port < Pid < Tuple < Map < Nil < Cons < Bitstring`
//! - Exact OTP 27+/29 `+0.0 =/= -0.0` (`=:=` & map-key order) vs `+0.0 == -0.0` (`==` & arithmetic order)
//! - Lossless `Small` (`i61`) / `BigInt` (`HDR_BIG_INT`) <-> `f64` comparison without `2^53` rounding loss
//! - Bit-level MSB-first `HeapBin` / `RefcBin` / `SubBin` comparison (`<<1:3>> > <<1:4>>`)
//! - Iterative explicit work-stack for arbitrarily deep lists, tuples, and maps (zero stack overflow)

use core::cmp::Ordering;

use dreamvm_core_word::{
    AtomTable, BrandWord, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, HDR_TUPLE, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW,
    RawWord, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_TUPLE,
};

use crate::bigint::{cmp_bigint_f64, cmp_i64_f64_lossless, cmp_int_slices};
use crate::region::TurnRead;

// ============================================================================
// Public Entry Points & `--emit=asm` Codegen Probe
// ============================================================================

/// Exact structural equality (`=:=`), preserving `1 =/= 1.0` and `+0.0 =/= -0.0` (OTP 27+/29).
#[inline(always)]
pub fn beam_eq_exact(read: TurnRead<'_, '_>, a: RawWord, b: RawWord) -> bool {
    if a.0 == b.0 {
        return true;
    }
    if (a.0 & TAG_MASK) != (b.0 & TAG_MASK) || !a.is_direct_ptr() {
        return false;
    }
    beam_eq_exact_slow(read, a, b)
}

/// Exported `--emit=asm` verification seam for `beam_eq_exact` fast-path codegen.
#[inline(never)]
pub fn beam_eq_exact_probe(read: TurnRead<'_, '_>, a: RawWord, b: RawWord) -> bool {
    beam_eq_exact(read, a, b)
}

/// Arithmetic-coercing structural equality (`==`), where `1 == 1.0` and `+0.0 == -0.0`.
#[inline]
pub fn beam_eq_arith(read: TurnRead<'_, '_>, a: RawWord, b: RawWord) -> bool {
    beam_cmp(read, a, b, false) == Ordering::Equal
}

/// Total OTP 29 term comparison (`exact == true` for `=:=` / map-key order where
/// `Integer < Float` and `-0.0 < +0.0`; `exact == false` for `<`, `=<`, `>`, `>=`, `==`).
pub fn beam_cmp(read: TurnRead<'_, '_>, a: RawWord, b: RawWord, exact: bool) -> Ordering {
    beam_cmp_core(&read, a, b, exact, None)
}

/// Total OTP 29 term comparison resolving atom indices via `resolve_atom` to UTF-8 order.
pub fn beam_cmp_with_atoms<'s>(
    read: TurnRead<'_, '_>,
    a: RawWord,
    b: RawWord,
    exact: bool,
    resolve_atom: &dyn Fn(u32) -> &'s str,
) -> Ordering {
    beam_cmp_core(&read, a, b, exact, Some(resolve_atom))
}

/// Total OTP 29 term comparison resolving atoms via an optional `AtomTable`.
pub fn beam_cmp_with_atom_table(
    read: TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
    exact: bool,
) -> Ordering {
    match atoms {
        Some(tbl) => tbl.with_read_slice(|slice| {
            let resolver = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
            beam_cmp_core(&read, a, b, exact, Some(&resolver))
        }),
        None => beam_cmp_core(&read, a, b, exact, None),
    }
}

// ============================================================================
// Iterative `beam_eq_exact_slow` (Zero Recursion Stack Overflow)
// ============================================================================

#[inline(never)]
#[cold]
fn beam_eq_exact_slow(read: TurnRead<'_, '_>, a: RawWord, b: RawWord) -> bool {
    let mut stack: Vec<(RawWord, RawWord)> = Vec::new();
    let mut cur_a = a;
    let mut cur_b = b;

    loop {
        if cur_a.0 == cur_b.0 {
            match stack.pop() {
                Some((na, nb)) => {
                    cur_a = na;
                    cur_b = nb;
                    continue;
                }
                None => return true,
            }
        }
        if (cur_a.0 & TAG_MASK) != (cur_b.0 & TAG_MASK) || !cur_a.is_direct_ptr() {
            return false;
        }

        match cur_a.tag() {
            TAG_CONS => {
                // Fast linear walk down list tails without growing `stack` for flat lists.
                loop {
                    let (Some((ha, ta)), Some((hb, tb))) = (
                        read.as_cons(BrandWord::from_raw_unchecked_brand(cur_a)),
                        read.as_cons(BrandWord::from_raw_unchecked_brand(cur_b)),
                    ) else {
                        return false;
                    };
                    let (ha, ta, hb, tb) = (ha.raw(), ta.raw(), hb.raw(), tb.raw());
                    if ha.0 == hb.0 {
                        if ta.0 == tb.0 {
                            break;
                        }
                        if ta.tag() == TAG_CONS && tb.tag() == TAG_CONS {
                            cur_a = ta;
                            cur_b = tb;
                            continue;
                        }
                        cur_a = ta;
                        cur_b = tb;
                        break;
                    }
                    if ta.0 != tb.0 {
                        stack.push((ta, tb));
                    }
                    cur_a = ha;
                    cur_b = hb;
                    break;
                }
                if cur_a.0 == cur_b.0 {
                    continue;
                }
                // Fall into next iteration with `(cur_a, cur_b)` set.
                continue;
            }
            TAG_TUPLE => {
                let sa = read.space_slice(cur_a.0);
                let sb = read.space_slice(cur_b.0);
                let (ia, ib) = (cur_a.ptr_index(), cur_b.ptr_index());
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
                let mut first_diff: Option<(RawWord, RawWord)> = None;
                for i in (0..arity).rev() {
                    if ea[i].0 != eb[i].0 {
                        if let Some(prev) = first_diff {
                            stack.push(prev);
                        }
                        first_diff = Some((ea[i], eb[i]));
                    }
                }
                match first_diff {
                    Some((na, nb)) => {
                        cur_a = na;
                        cur_b = nb;
                        continue;
                    }
                    None => match stack.pop() {
                        Some((na, nb)) => {
                            cur_a = na;
                            cur_b = nb;
                            continue;
                        }
                        None => return true,
                    },
                }
            }
            _ => {
                // Both are `TAG_BOXED`.
                let sa = read.space_slice(cur_a.0);
                let sb = read.space_slice(cur_b.0);
                let (ia, ib) = (cur_a.ptr_index(), cur_b.ptr_index());
                let (Some(&ha), Some(&hb)) = (sa.get(ia), sb.get(ib)) else {
                    return false;
                };
                let sub_a = ha.0 & HDR_SUBTAG_MASK;
                let sub_b = hb.0 & HDR_SUBTAG_MASK;

                match (sub_a, sub_b) {
                    (HDR_FLOAT, HDR_FLOAT) => {
                        let (Some(&ba), Some(&bb)) = (sa.get(ia + 1), sb.get(ib + 1)) else {
                            return false;
                        };
                        if ba.0 != bb.0 {
                            return false;
                        }
                    }
                    (HDR_BIG_INT, HDR_BIG_INT) => {
                        if ha.0 != hb.0 {
                            return false;
                        }
                        let len = RawWord::header_payload(ha.0);
                        let (Some(la), Some(lb)) =
                            (sa.get(ia + 1..ia + 1 + len), sb.get(ib + 1..ib + 1 + len))
                        else {
                            return false;
                        };
                        if la != lb {
                            return false;
                        }
                    }
                    (
                        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN,
                        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN,
                    ) => {
                        let (Some(ba), Some(bb)) = (
                            extract_bitstring(&read, cur_a),
                            extract_bitstring(&read, cur_b),
                        ) else {
                            return false;
                        };
                        if !ba.eq_exact(&bb) {
                            return false;
                        }
                    }
                    (HDR_FLATMAP | HDR_HAMT_NODE, HDR_FLATMAP | HDR_HAMT_NODE) => {
                        let mut pa = collect_map_pairs(&read, cur_a);
                        let mut pb = collect_map_pairs(&read, cur_b);
                        if pa.len() != pb.len() {
                            return false;
                        }
                        if !pa.is_empty() {
                            pa.sort_by(|(ka, _), (kb, _)| {
                                beam_cmp_core(&read, *ka, *kb, true, None)
                            });
                            pb.sort_by(|(ka, _), (kb, _)| {
                                beam_cmp_core(&read, *ka, *kb, true, None)
                            });
                            for ((ka, va), (kb, vb)) in pa.into_iter().zip(pb).rev() {
                                if va.0 != vb.0 {
                                    stack.push((va, vb));
                                }
                                if ka.0 != kb.0 {
                                    stack.push((ka, kb));
                                }
                            }
                        }
                    }
                    (HDR_CLOSURE, HDR_CLOSURE) => {
                        if ha.0 != hb.0 || sa.get(ia + 1) != sb.get(ib + 1) {
                            return false;
                        }
                        let len = RawWord::header_payload(ha.0);
                        for k in (0..len).rev() {
                            let (Some(&ea), Some(&eb)) = (sa.get(ia + 2 + k), sb.get(ib + 2 + k))
                            else {
                                return false;
                            };
                            if ea.0 != eb.0 {
                                stack.push((ea, eb));
                            }
                        }
                    }
                    (HDR_LOCAL_REF, HDR_LOCAL_REF) => {
                        if sa.get(ia + 1) != sb.get(ib + 1) {
                            return false;
                        }
                    }
                    _ => return false,
                }

                match stack.pop() {
                    Some((na, nb)) => {
                        cur_a = na;
                        cur_b = nb;
                    }
                    None => return true,
                }
            }
        }
    }
}

// ============================================================================
// Iterative `beam_cmp_core` (Exact OTP 29 Total & Arithmetic Term Ordering)
// ============================================================================

fn beam_cmp_core<'s>(
    read: &TurnRead<'_, '_>,
    a: RawWord,
    b: RawWord,
    exact: bool,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
) -> Ordering {
    let mut stack: Vec<(RawWord, RawWord, bool)> = Vec::new();
    let mut cur_a = a;
    let mut cur_b = b;
    let mut cur_exact = exact;

    loop {
        if cur_a.0 == cur_b.0 {
            match stack.pop() {
                Some((na, nb, ex)) => {
                    cur_a = na;
                    cur_b = nb;
                    cur_exact = ex;
                    continue;
                }
                None => return Ordering::Equal,
            }
        }

        let ra = term_order_rank(read, cur_a);
        let rb = term_order_rank(read, cur_b);
        if ra != rb {
            return ra.cmp(&rb);
        }

        let step_ord = match ra {
            // 0: Number (`Small` | `BigInt` | `Float`)
            0 => cmp_numbers(read, cur_a, cur_b, cur_exact),
            // 1: Atom (UTF-8 codepoint order when resolver is supplied)
            1 => {
                let ia = cur_a.as_atom().unwrap_or(0);
                let ib = cur_b.as_atom().unwrap_or(0);
                if let Some(res) = resolve_atom {
                    res(ia).cmp(res(ib))
                } else {
                    ia.cmp(&ib)
                }
            }
            // 2..=5: Reference, Fun, Port, Pid
            2..=5 => cur_a.0.cmp(&cur_b.0),
            // 6: Tuple (arity first, then elements 0..arity)
            6 => {
                if cur_a.0 == EMPTY_TUPLE_RAW {
                    Ordering::Less
                } else if cur_b.0 == EMPTY_TUPLE_RAW {
                    Ordering::Greater
                } else {
                    let sa = read.space_slice(cur_a.0);
                    let sb = read.space_slice(cur_b.0);
                    let (ia, ib) = (cur_a.ptr_index(), cur_b.ptr_index());
                    let aa = sa.get(ia).map_or(0, |h| RawWord::header_payload(h.0));
                    let ab = sb.get(ib).map_or(0, |h| RawWord::header_payload(h.0));
                    if aa != ab {
                        aa.cmp(&ab)
                    } else if aa == 0 {
                        Ordering::Equal
                    } else {
                        let (Some(ea), Some(eb)) =
                            (sa.get(ia + 1..ia + 1 + aa), sb.get(ib + 1..ib + 1 + ab))
                        else {
                            return cur_a.0.cmp(&cur_b.0);
                        };
                        for k in (1..aa).rev() {
                            if ea[k].0 != eb[k].0 {
                                stack.push((ea[k], eb[k], cur_exact));
                            }
                        }
                        cur_a = ea[0];
                        cur_b = eb[0];
                        continue;
                    }
                }
            }
            // 7: Map (size first, then keys in `exact == true` map-key order, then values in `cur_exact`)
            7 => {
                let mut pa = collect_map_pairs(read, cur_a);
                let mut pb = collect_map_pairs(read, cur_b);
                if pa.len() != pb.len() {
                    pa.len().cmp(&pb.len())
                } else if pa.is_empty() {
                    Ordering::Equal
                } else {
                    pa.sort_by(|(ka, _), (kb, _)| {
                        beam_cmp_core(read, *ka, *kb, true, resolve_atom)
                    });
                    pb.sort_by(|(ka, _), (kb, _)| {
                        beam_cmp_core(read, *ka, *kb, true, resolve_atom)
                    });
                    let mut key_ord = Ordering::Equal;
                    for ((ka, _), (kb, _)) in pa.iter().zip(pb.iter()) {
                        if ka.0 != kb.0 {
                            let c = beam_cmp_core(read, *ka, *kb, true, resolve_atom);
                            if c != Ordering::Equal {
                                key_ord = c;
                                break;
                            }
                        }
                    }
                    if key_ord != Ordering::Equal {
                        key_ord
                    } else {
                        for i in (1..pa.len()).rev() {
                            let va = pa[i].1;
                            let vb = pb[i].1;
                            if va.0 != vb.0 {
                                stack.push((va, vb, cur_exact));
                            }
                        }
                        cur_a = pa[0].1;
                        cur_b = pb[0].1;
                        continue;
                    }
                }
            }
            // 8: Nil
            8 => Ordering::Equal,
            // 9: Cons list (lexicographical elements + improper tail)
            9 => {
                let mut ca = cur_a;
                let mut cb = cur_b;
                let mut stepped_pair = false;
                while ca.tag() == TAG_CONS && cb.tag() == TAG_CONS {
                    if ca.0 == cb.0 {
                        break;
                    }
                    let (Some((ha, ta)), Some((hb, tb))) = (
                        read.as_cons(BrandWord::from_raw_unchecked_brand(ca)),
                        read.as_cons(BrandWord::from_raw_unchecked_brand(cb)),
                    ) else {
                        break;
                    };
                    let (ha, ta, hb, tb) = (ha.raw(), ta.raw(), hb.raw(), tb.raw());
                    if ha.0 == hb.0 {
                        ca = ta;
                        cb = tb;
                        continue;
                    }
                    if ta.0 != tb.0 {
                        stack.push((ta, tb, cur_exact));
                    }
                    cur_a = ha;
                    cur_b = hb;
                    stepped_pair = true;
                    break;
                }
                if stepped_pair {
                    continue;
                }
                if ca.0 != cb.0 {
                    cur_a = ca;
                    cur_b = cb;
                    continue;
                }
                Ordering::Equal
            }
            // 10: Bitstring / Binary (`HeapBin` / `RefcBin` / `SubBin`)
            10 => {
                if let (Some(ba), Some(bb)) = (
                    extract_bitstring(read, cur_a),
                    extract_bitstring(read, cur_b),
                ) {
                    ba.cmp(&bb)
                } else {
                    cur_a.0.cmp(&cur_b.0)
                }
            }
            _ => cur_a.0.cmp(&cur_b.0),
        };

        if step_ord != Ordering::Equal {
            return step_ord;
        }
        match stack.pop() {
            Some((na, nb, ex)) => {
                cur_a = na;
                cur_b = nb;
                cur_exact = ex;
            }
            None => return Ordering::Equal,
        }
    }
}

/// Global Erlang type rank:
/// `Number(0) < Atom(1) < Reference(2) < Fun(3) < Port(4) < Pid(5) < Tuple(6) < Map(7) < Nil(8) < Cons(9) < Bitstring(10)`.
#[inline]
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
            HDR_BIG_INT | HDR_FLOAT => 0,
            HDR_LOCAL_REF => 2,
            HDR_CLOSURE => 3,
            HDR_FLATMAP | HDR_HAMT_NODE => 7,
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => 10,
            _ => 11,
        };
    }
    11
}

// ============================================================================
// Exact Number Comparison (`Small` / `BigInt` / `Float`)
// ============================================================================

#[derive(Clone, Copy)]
enum NumRef<'a> {
    Small(i64),
    Big { neg: bool, limbs: &'a [RawWord] },
    Float(f64),
}

#[inline]
fn as_num<'a>(read: &'a TurnRead<'a, '_>, w: RawWord) -> Option<NumRef<'a>> {
    if let Some(i) = w.as_small() {
        return Some(NumRef::Small(i));
    }
    if w.tag() != TAG_BOXED {
        return None;
    }
    let tail = read.space_slice(w.0).get(w.ptr_index()..)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLOAT => Some(NumRef::Float(f64::from_bits(tail.get(1)?.0))),
        HDR_BIG_INT => {
            let len = RawWord::header_payload(hdr);
            let limbs = tail.get(1..1 + len)?;
            Some(NumRef::Big {
                neg: RawWord::big_int_is_negative(hdr),
                limbs,
            })
        }
        _ => None,
    }
}

#[inline]
fn cmp_numbers(read: &TurnRead<'_, '_>, a: RawWord, b: RawWord, exact: bool) -> Ordering {
    let (Some(na), Some(nb)) = (as_num(read, a), as_num(read, b)) else {
        return a.0.cmp(&b.0);
    };
    match (na, nb) {
        (NumRef::Small(ia), NumRef::Small(ib)) => ia.cmp(&ib),
        // Canonical invariant: every `BigInt` lies strictly outside `SMALL_MIN..=SMALL_MAX`.
        (NumRef::Small(_), NumRef::Big { neg, .. }) => {
            if neg {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (NumRef::Big { neg, .. }, NumRef::Small(_)) => {
            if neg {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (NumRef::Big { neg: na, limbs: la }, NumRef::Big { neg: nb, limbs: lb }) => {
            cmp_int_slices(na, la, nb, lb)
        }
        (NumRef::Float(fa), NumRef::Float(fb)) => {
            if exact {
                fa.total_cmp(&fb)
            } else if fa == fb {
                Ordering::Equal
            } else if fa < fb {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (NumRef::Small(_) | NumRef::Big { .. }, NumRef::Float(_)) if exact => Ordering::Less,
        (NumRef::Float(_), NumRef::Small(_) | NumRef::Big { .. }) if exact => Ordering::Greater,
        (NumRef::Small(i), NumRef::Float(f)) => cmp_i64_f64_lossless(i, f),
        (NumRef::Float(f), NumRef::Small(i)) => cmp_i64_f64_lossless(i, f).reverse(),
        (NumRef::Big { neg, limbs }, NumRef::Float(f)) => cmp_bigint_f64(neg, limbs, f),
        (NumRef::Float(f), NumRef::Big { neg, limbs }) => cmp_bigint_f64(neg, limbs, f).reverse(),
    }
}

// ============================================================================
// Zero-Allocation Bit-Level Bitstring Comparison (`HeapBin` / `RefcBin` / `SubBin`)
// ============================================================================

#[derive(Clone, Copy)]
enum BitBacking<'a> {
    HeapBin {
        words: &'a [RawWord],
        total_bytes: usize,
    },
    RefcBin(&'a [u8]),
}

struct BitSlice<'a> {
    backing: BitBacking<'a>,
    bit_offset: usize,
    bit_len: usize,
}

impl<'a> BitSlice<'a> {
    #[inline(always)]
    fn byte_at(&self, byte_idx: usize) -> u8 {
        match self.backing {
            BitBacking::HeapBin { words, total_bytes } => {
                if byte_idx >= total_bytes {
                    return 0;
                }
                let w = words.get(byte_idx >> 3).map_or(0, |rw| rw.0);
                ((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8
            }
            BitBacking::RefcBin(slice) => slice.get(byte_idx).copied().unwrap_or(0),
        }
    }

    #[inline(always)]
    fn bit_at(&self, rel_bit: usize) -> u8 {
        let abs = self.bit_offset + rel_bit;
        let byte = self.byte_at(abs >> 3);
        (byte >> (7 - (abs & 7))) & 1
    }

    /// Reads `count` bits (`1..=64`) starting at `rel_bit`, left-aligned at bit 63 (`MSB`).
    #[inline]
    fn read_bits_msb(&self, rel_bit: usize, count: usize) -> u64 {
        let mut acc = 0u64;
        for i in 0..count {
            acc = (acc << 1) | (self.bit_at(rel_bit + i) as u64);
        }
        acc << (64 - count)
    }

    fn cmp(&self, other: &Self) -> Ordering {
        let common_bits = self.bit_len.min(other.bit_len);
        if (self.bit_offset & 7) == 0 && (other.bit_offset & 7) == 0 {
            let base_a = self.bit_offset >> 3;
            let base_b = other.bit_offset >> 3;
            let common_bytes = common_bits >> 3;
            match (self.backing, other.backing) {
                (BitBacking::RefcBin(sa), BitBacking::RefcBin(sb)) => {
                    let ord =
                        sa[base_a..base_a + common_bytes].cmp(&sb[base_b..base_b + common_bytes]);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                _ => {
                    for i in 0..common_bytes {
                        let ba = self.byte_at(base_a + i);
                        let bb = other.byte_at(base_b + i);
                        if ba != bb {
                            return ba.cmp(&bb);
                        }
                    }
                }
            }
            let tail_start = common_bytes * 8;
            for bit in tail_start..common_bits {
                let ba = self.bit_at(bit);
                let bb = other.bit_at(bit);
                if ba != bb {
                    return ba.cmp(&bb);
                }
            }
            return self.bit_len.cmp(&other.bit_len);
        }

        let mut pos = 0usize;
        while pos < common_bits {
            let chunk = (common_bits - pos).min(64);
            let va = self.read_bits_msb(pos, chunk);
            let vb = other.read_bits_msb(pos, chunk);
            if va != vb {
                return va.cmp(&vb);
            }
            pos += chunk;
        }
        self.bit_len.cmp(&other.bit_len)
    }

    fn eq_exact(&self, other: &Self) -> bool {
        self.bit_len == other.bit_len && self.cmp(other) == Ordering::Equal
    }
}

fn extract_bitstring<'a>(read: &'a TurnRead<'a, '_>, w: RawWord) -> Option<BitSlice<'a>> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    let tail = read.space_slice(w.0).get(w.ptr_index()..)?;
    let hdr = tail.first()?.0;
    let (orig_tail, bit_offset, bit_len) = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (tail, 0usize, RawWord::header_payload(hdr) * 8),
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            if orig.tag() != TAG_BOXED {
                return None;
            }
            let orig_tail = read.space_slice(orig.0).get(orig.ptr_index()..)?;
            let bit_off = (sub[2].0 as usize) * 8 + (bit_off_rem as usize);
            let bit_len = (sub[3].0 as usize) * 8 + (bit_len_rem as usize);
            (orig_tail, bit_off, bit_len)
        }
        _ => return None,
    };

    let orig_hdr = orig_tail.first()?.0;
    let backing = match orig_hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let total_bytes = RawWord::header_payload(orig_hdr);
            let data_words = total_bytes.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            BitBacking::HeapBin { words, total_bytes }
        }
        HDR_REFC_BIN => {
            let total_bytes = RawWord::header_payload(orig_hdr);
            let bin_id = orig_tail.get(1)?.0 as u32;
            BitBacking::RefcBin(read.bins().get_slice(bin_id, total_bytes)?)
        }
        _ => return None,
    };

    Some(BitSlice {
        backing,
        bit_offset,
        bit_len,
    })
}

// ============================================================================
// Iterative Map Pair Collection (`FlatMap` & 32-Way `HAMT`)
// ============================================================================

fn collect_map_pairs(read: &TurnRead<'_, '_>, map: RawWord) -> Vec<(RawWord, RawWord)> {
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
                out.reserve(arity);
                for (&k, &v) in keys.iter().zip(vals.iter()) {
                    out.push((k, v));
                }
            }
        }
        HDR_HAMT_NODE => {
            let mut nodes = vec![map];
            while let Some(node) = nodes.pop() {
                if node.tag() != TAG_BOXED {
                    continue;
                }
                let ns = read.space_slice(node.0);
                let nidx = node.ptr_index();
                let Some(&nhdr) = ns.get(nidx) else {
                    continue;
                };
                if (nhdr.0 & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
                    continue;
                }
                let len = RawWord::hamt_child_len(nhdr.0);
                let Some(children) = ns.get(nidx + 1..nidx + 1 + len) else {
                    continue;
                };
                for &c in children {
                    if c.tag() == TAG_CONS {
                        if let Some((k, v)) = read.as_cons(BrandWord::from_raw_unchecked_brand(c)) {
                            out.push((k.raw(), v.raw()));
                        }
                    } else {
                        nodes.push(c);
                    }
                }
            }
        }
        _ => {}
    }
    out
}
