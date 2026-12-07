//! OTP 29 total term ordering (`<`, `=<`, `>`, `>=`) and exact/arithmetic equality
//! (`=:=`, `==`) over `TurnRead<'_, '_>`, `HeapMut<'_>` (including `TAG_OVERFLOW`), and
//! cross-space `SPACE_DETACHED` ETS slabs (`CompareSource`):
//! - Global type rank: `Number < Atom < Reference < Fun < Port < Pid < Tuple < NativeRecord < Map < Nil < Cons < Bitstring`
//! - Exact OTP 27+/29 `+0.0 =/= -0.0` (`=:=` & map-key order) vs `+0.0 == -0.0` (`==` & arithmetic order)
//! - Lossless `Small` (`i61`) / `BigInt` (`HDR_BIG_INT`) <-> `f64` comparison without `2^53` rounding loss
//! - Exact term order ties only on `=:=` terms, and `==` differs from `=:=` only on numbers:
//!   a loaded fun and its decoded copy are one fun, decoded funs with another
//!   `uniq` or arity never tie with it, maps compare by contents whatever order they store
//!   their keys in, and remote references compare by ids whatever id count they carry
//! - Value-based `HDR_LOCAL_REF`, `HDR_CLOSURE` (`LocalFun < ExternalFun`, `M:F/A` & env), `HDR_EXTERNAL_ID`, and `HDR_COLD_HANDLE`
//! - Bit-level MSB-first `HeapBin` / `RefcBin` / `SubBin` comparison (`<<1:3>> > <<1:4>>`)
//! - Iterative explicit work-stack for arbitrarily deep lists, tuples, closures, and map keys/values (`0` recursion on singleton map chains); tuple and map siblings queue on that stack, and sorting a multi-entry map's keys re-enters `beam_cmp` per key pair

use core::cmp::Ordering;
use core::hint::cold_path;

use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_NATIVE_FUN,
    CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW, FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON,
    FunIdentityTable, FunUniq, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID,
    HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord, IMM_ATOM_TAG, IMM_BYTE_MASK,
    IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW, NodeIdentityTable, NodeSlot, RawWord, TAG_BOXED, TAG_CONS,
    TAG_MASK, TAG_OVERFLOW, TAG_TUPLE, local_fun_entry,
};

use crate::bigint::{cmp_bigint_f64, cmp_i64_f64_lossless, cmp_int_slices};
use crate::etf_wire::RawWordSource;
use crate::region::{HeapMut, TurnRead};

// ============================================================================
// Shared Crate-Internal Read-Source Trait (`TurnRead`, `HeapMut`, `DetachedRow`, `EvalSource`)
// ============================================================================

pub(crate) trait CompareSource<'a>: Copy {
    fn ptr_tag(self, w: RawWord) -> Option<u64>;
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]>;
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]>;
}

impl<'a, 'turn> CompareSource<'a> for &'a TurnRead<'a, 'turn> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        self.space_slice(raw.0).get((raw.0 >> 5) as usize..)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins().get_slice(bin_id, byte_len)
    }
}

impl<'a> CompareSource<'a> for &'a HeapMut<'_> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else if t == TAG_OVERFLOW {
            let orig = (w.0 >> 3) & TAG_MASK;
            if matches!(orig, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
                Some(orig)
            } else {
                None
            }
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        HeapMut::object_tail(self, raw, expected_ptr_tag)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins.get_slice(bin_id, byte_len)
    }
}

/// Reads any [`RawWordSource`] (an ETF decode arena, a detached slab) as a [`CompareSource`].
pub(crate) struct WordSrc<'s, S: ?Sized>(pub(crate) &'s S);

impl<S: ?Sized> Clone for WordSrc<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: ?Sized> Copy for WordSrc<'_, S> {}

impl<'s, S: RawWordSource + ?Sized> CompareSource<'s> for WordSrc<'s, S> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = match w.as_overflow_ref() {
            Some((t, _)) => t,
            None => w.0 & TAG_MASK,
        };
        matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED).then_some(t)
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'s [RawWord]> {
        self.0.read_tail(raw, expected_ptr_tag)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'s [u8]> {
        self.0.read_bin_slice(bin_id, byte_len)
    }
}

// ============================================================================
// Public Entry Points & `--emit=asm` Codegen Probes
// ============================================================================
//
// Every entry point takes the VM's `AtomTable`. Its fun table identifies a loaded
// fun with its decoded copy, so `=:=`, `==`, term order and the map hashes agree on
// funs only when every caller passes the table its VM has. Term order also reads
// atom and node names from it; equality never does.

/// Exact structural equality (`=:=`), preserving `1 =/= 1.0` and `+0.0 =/= -0.0` (OTP 27+/29).
#[inline(always)]
pub fn beam_eq_exact(
    read: TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if a.0 == b.0 {
        return true;
    }
    if (a.0 & TAG_MASK) != (b.0 & TAG_MASK) || !a.is_direct_ptr() {
        return false;
    }
    beam_eq_exact_turn_slow(read, a, b, atoms)
}

/// Exported `--emit=asm` verification seam for `beam_eq_exact` fast-path codegen.
#[inline(never)]
pub fn beam_eq_exact_probe(read: TurnRead<'_, '_>, a: RawWord, b: RawWord) -> bool {
    beam_eq_exact(read, None, a, b)
}

/// Arithmetic-coercing structural equality (`==`), where `1 == 1.0` and `+0.0 == -0.0`.
#[inline(always)]
pub fn beam_eq_arith(
    read: TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if a.0 == b.0 {
        return true;
    }
    let ta = a.0 & TAG_MASK;
    let tb = b.0 & TAG_MASK;
    if (ta != TAG_BOXED && tb != TAG_BOXED) && (ta != tb || !a.is_direct_ptr()) {
        return false;
    }
    beam_cmp_turn_slow(read, a, b, false, AtomOrder::Id, atoms) == Ordering::Equal
}

/// Total OTP 29 term comparison (`exact == true` for map-key order, where
/// `Integer < Float` and `-0.0 < +0.0`; `exact == false` for `<`, `=<`, `>`, `>=`, `==`).
/// With `atoms`, atoms and nodes order by name as on OTP; without, by internal id, an
/// internal order that still ties exactly on `=:=` (or `==`) terms.
#[inline]
pub fn beam_cmp(
    read: TurnRead<'_, '_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
    exact: bool,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    if a.0 == b.0 {
        return Ordering::Equal;
    }
    beam_cmp_turn_slow(read, a, b, exact, AtomOrder::from_table(atoms), atoms)
}

/// Exported `--emit=asm` verification seam for `beam_cmp` immediate fast-path codegen.
#[inline(never)]
pub fn beam_cmp_probe(read: TurnRead<'_, '_>, a: RawWord, b: RawWord, exact: bool) -> Ordering {
    beam_cmp(read, None, a, b, exact)
}

/// Exact structural equality (`=:=`) inside a BIF (`HeapMut`), seamlessly traversing
/// `SPACE_YOUNG`, `SPACE_OLD`, `SPACE_LITERAL`, and spilled `TAG_OVERFLOW` objects.
#[inline]
pub fn beam_eq_exact_in_heap(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if a.0 == b.0 {
        return true;
    }
    let pa = heap.ptr_tag(a);
    if pa.is_none() || pa != heap.ptr_tag(b) {
        return false;
    }
    beam_eq_exact_heap_slow(heap, a, b, atoms)
}

/// Arithmetic-coercing structural equality (`==`) inside a BIF (`HeapMut`), including `TAG_OVERFLOW`.
#[inline]
pub fn beam_eq_arith_in_heap(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    if a.0 == b.0 {
        return true;
    }
    beam_cmp_heap_slow(heap, a, b, false, AtomOrder::Id, atoms) == Ordering::Equal
}

/// Total OTP 29 term comparison inside a BIF (`HeapMut`), including `TAG_OVERFLOW` objects.
/// Atoms and nodes order by name with `atoms`, by internal id without (see [`beam_cmp`]).
#[inline]
pub fn beam_cmp_in_heap(
    heap: &HeapMut<'_>,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
    exact: bool,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    if a.0 == b.0 {
        return Ordering::Equal;
    }
    beam_cmp_heap_slow(heap, a, b, exact, AtomOrder::from_table(atoms), atoms)
}

/// Exact structural equality (`=:=`) of two terms in any [`RawWordSource`], such as an ETF
/// decode arena or a detached slab.
pub fn beam_eq_exact_in_source<S: RawWordSource + ?Sized>(
    src: &S,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> bool {
    a == b || beam_eq_exact_generic::<true, _, _>(WordSrc(src), a, WordSrc(src), b, atoms)
}

/// OTP 29 term order of two terms in any [`RawWordSource`]. Atoms and nodes order by
/// name with `atoms`, by internal id without (see [`beam_cmp`]).
pub fn beam_cmp_in_source<S: RawWordSource + ?Sized>(
    src: &S,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
    exact: bool,
) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let src = WordSrc(src);
    beam_cmp_generic::<true, _, _>(src, a, src, b, exact, AtomOrder::from_table(atoms), atoms)
}

/// Crate-internal cross-source exact structural equality (`=:=`) across distinct
/// `DetachedRow` / `HeapMut` / `TurnRead` slabs.
///
/// Atom and node identities compare by id across the two sources, so both slabs must
/// come from one VM's shared atom/node namespace for the result to be meaningful.
#[inline(always)]
pub(crate) fn beam_eq_exact_cross<'a, 'b, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    atoms: Option<&AtomTable>,
) -> bool {
    let pa = sa.ptr_tag(a);
    let pb = sb.ptr_tag(b);
    if pa.is_none() && pb.is_none() {
        return a.0 == b.0;
    }
    if pa != pb {
        return false;
    }
    beam_eq_exact_cross_slow(sa, a, sb, b, atoms)
}

#[cold]
#[inline(never)]
fn beam_eq_exact_cross_slow<'a, 'b, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    tables: Option<&AtomTable>,
) -> bool {
    cold_path();
    beam_eq_exact_generic::<false, SA, SB>(sa, a, sb, b, tables)
}

/// Crate-internal cross-source OTP 29 total term comparison across distinct slabs.
/// Atom and local-fun names resolve only when the caller supplies the VM tables; without
/// them the order falls back to internal ids (see [`beam_cmp`]). Atom and node ids are
/// compared across the two sources as one namespace, which holds when both slabs come
/// from the same VM.
#[inline]
pub(crate) fn beam_cmp_cross<'a, 'b, 's, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
    tables: Option<&AtomTable>,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    let atom_order = match resolve_atom {
        Some(res) => AtomOrder::Resolver(res),
        None => AtomOrder::Id,
    };
    beam_cmp_cross_slow(sa, a, sb, b, exact, atom_order, tables)
}

#[cold]
#[inline(never)]
fn beam_cmp_cross_slow<'a, 'b, 'r, 's, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    atom_order: AtomOrder<'r, 's>,
    tables: Option<&AtomTable>,
) -> Ordering {
    cold_path();
    beam_cmp_generic::<false, SA, SB>(sa, a, sb, b, exact, atom_order, tables)
}

#[cold]
#[inline(never)]
fn beam_eq_exact_turn_slow(
    read: TurnRead<'_, '_>,
    a: RawWord,
    b: RawWord,
    tables: Option<&AtomTable>,
) -> bool {
    cold_path();
    beam_eq_exact_generic::<true, _, _>(&read, a, &read, b, tables)
}

#[cold]
#[inline(never)]
fn beam_eq_exact_heap_slow(
    heap: &HeapMut<'_>,
    a: RawWord,
    b: RawWord,
    tables: Option<&AtomTable>,
) -> bool {
    cold_path();
    beam_eq_exact_generic::<true, _, _>(heap, a, heap, b, tables)
}

#[cold]
#[inline(never)]
fn beam_cmp_turn_slow<'r, 's>(
    read: TurnRead<'_, '_>,
    a: RawWord,
    b: RawWord,
    exact: bool,
    atom_order: AtomOrder<'r, 's>,
    tables: Option<&AtomTable>,
) -> Ordering {
    cold_path();
    beam_cmp_generic::<true, _, _>(&read, a, &read, b, exact, atom_order, tables)
}

#[cold]
#[inline(never)]
fn beam_cmp_heap_slow<'r, 's>(
    heap: &HeapMut<'_>,
    a: RawWord,
    b: RawWord,
    exact: bool,
    atom_order: AtomOrder<'r, 's>,
    tables: Option<&AtomTable>,
) -> Ordering {
    cold_path();
    beam_cmp_generic::<true, _, _>(heap, a, heap, b, exact, atom_order, tables)
}

// ============================================================================
// Iterative `beam_eq_exact_generic` (Zero Recursion Stack Overflow)
// ============================================================================

#[inline(always)]
fn read_cons<'a, S: CompareSource<'a>>(src: S, w: RawWord) -> Option<(RawWord, RawWord)> {
    let pair = src.object_tail(w, TAG_CONS)?.get(..2)?;
    Some((pair[0], pair[1]))
}

#[inline(always)]
fn words_trivially_same<
    'a,
    'b,
    const SAME_SRC: bool,
    SA: CompareSource<'a>,
    SB: CompareSource<'b>,
>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
) -> bool {
    if SAME_SRC {
        a.0 == b.0
    } else {
        a.0 == b.0 && sa.ptr_tag(a).is_none() && sb.ptr_tag(b).is_none()
    }
}

fn beam_eq_exact_generic<
    'a,
    'b,
    const SAME_SRC: bool,
    SA: CompareSource<'a>,
    SB: CompareSource<'b>,
>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    tables: Option<&AtomTable>,
) -> bool {
    let mut stack: Vec<(RawWord, RawWord)> = Vec::new();
    let (mut cur_a, mut cur_b) = (a, b);
    loop {
        if words_trivially_same::<SAME_SRC, SA, SB>(sa, cur_a, sb, cur_b) {
            match stack.pop() {
                Some((na, nb)) => {
                    cur_a = na;
                    cur_b = nb;
                    continue;
                }
                None => return true,
            }
        }
        let (Some(pta), Some(ptb)) = (sa.ptr_tag(cur_a), sb.ptr_tag(cur_b)) else {
            return false;
        };
        if pta != ptb {
            return false;
        }

        match pta {
            TAG_CONS => {
                loop {
                    let (Some((ha, ta)), Some((hb, tb))) =
                        (read_cons(sa, cur_a), read_cons(sb, cur_b))
                    else {
                        return false;
                    };
                    if words_trivially_same::<SAME_SRC, SA, SB>(sa, ha, sb, hb) {
                        if words_trivially_same::<SAME_SRC, SA, SB>(sa, ta, sb, tb) {
                            cur_a = ta;
                            cur_b = tb;
                            break;
                        }
                        if sa.ptr_tag(ta) == Some(TAG_CONS) && sb.ptr_tag(tb) == Some(TAG_CONS) {
                            cur_a = ta;
                            cur_b = tb;
                            continue;
                        }
                        cur_a = ta;
                        cur_b = tb;
                        break;
                    }
                    if !words_trivially_same::<SAME_SRC, SA, SB>(sa, ta, sb, tb) {
                        stack.push((ta, tb));
                    }
                    cur_a = ha;
                    cur_b = hb;
                    break;
                }
                continue;
            }
            TAG_TUPLE => {
                let (Some(ta), Some(tb)) = (
                    sa.object_tail(cur_a, TAG_TUPLE),
                    sb.object_tail(cur_b, TAG_TUPLE),
                ) else {
                    return false;
                };
                let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
                    return false;
                };
                if (ha.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || ha != hb {
                    return false;
                }
                let arity = RawWord::header_payload(ha.0);
                let (Some(ea), Some(eb)) = (ta.get(1..1 + arity), tb.get(1..1 + arity)) else {
                    return false;
                };
                let mut first_diff: Option<(RawWord, RawWord)> = None;
                for (&xa, &xb) in ea.iter().zip(eb.iter()).rev() {
                    if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                        if let Some(prev) = first_diff {
                            stack.push(prev);
                        }
                        first_diff = Some((xa, xb));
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
                let (Some(ta), Some(tb)) = (
                    sa.object_tail(cur_a, TAG_BOXED),
                    sb.object_tail(cur_b, TAG_BOXED),
                ) else {
                    return false;
                };
                let (Some(&ha), Some(&hb)) = (ta.first(), tb.first()) else {
                    return false;
                };
                let sub_a = ha.0 & HDR_SUBTAG_MASK;
                let sub_b = hb.0 & HDR_SUBTAG_MASK;

                match (sub_a, sub_b) {
                    (HDR_FLOAT, HDR_FLOAT) => {
                        let (Some(&ba), Some(&bb)) = (ta.get(1), tb.get(1)) else {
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
                        let (Some(la), Some(lb)) = (ta.get(1..1 + len), tb.get(1..1 + len)) else {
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
                        let (Some(ba), Some(bb)) =
                            (extract_bitstring(sa, cur_a), extract_bitstring(sb, cur_b))
                        else {
                            return false;
                        };
                        if !ba.eq_exact(&bb) {
                            return false;
                        }
                    }
                    (HDR_FLATMAP, HDR_FLATMAP) => {
                        let (Some((all_a, ka, va)), Some((all_b, kb, vb))) = (
                            flatmap_slices_from_tail(sa, ta),
                            flatmap_slices_from_tail(sb, tb),
                        ) else {
                            return false;
                        };
                        if ka.len() != kb.len() {
                            return false;
                        }
                        if all_a && all_b && ka != kb {
                            // Canonically sorted all-atom flatmaps order keys by `RawWord::atom(idx).0`.
                            return false;
                        }
                        if ka.len() == 1 {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, va[0], sb, vb[0]) {
                                stack.push((va[0], vb[0]));
                            }
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, ka[0], sb, kb[0]) {
                                stack.push((ka[0], kb[0]));
                            }
                        } else {
                            // Check keys positionally in `O(N)` with zero sorts and zero allocations;
                            // fall back to sorted term order only when a positional key mismatches.
                            let same_keys = (all_a && all_b)
                                || ka.iter().zip(kb).all(|(&xa, &xb)| {
                                    words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb)
                                        || beam_eq_exact_generic::<SAME_SRC, SA, SB>(
                                            sa, xa, sb, xb, tables,
                                        )
                                });
                            if same_keys {
                                for (&xa, &xb) in va.iter().zip(vb).rev() {
                                    if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                        stack.push((xa, xb));
                                    }
                                }
                            } else if beam_cmp_generic::<SAME_SRC, SA, SB>(
                                sa,
                                cur_a,
                                sb,
                                cur_b,
                                true,
                                AtomOrder::Id,
                                tables,
                            ) != Ordering::Equal
                            {
                                // Equal maps can store their keys in different orders: compare
                                // both in term order, where only `=:=` keys tie.
                                return false;
                            }
                        }
                    }
                    (HDR_FLATMAP | HDR_HAMT_NODE, HDR_FLATMAP | HDR_HAMT_NODE) => {
                        let mut pa = collect_map_pairs(sa, cur_a);
                        let mut pb = collect_map_pairs(sb, cur_b);
                        if pa.len() != pb.len() {
                            return false;
                        }
                        if !pa.is_empty() {
                            if pa.len() > 1 {
                                fn sort_map_keys<'src, S: CompareSource<'src>>(
                                    src: S,
                                    pairs: &mut [(RawWord, RawWord)],
                                    tables: Option<&AtomTable>,
                                ) {
                                    pairs.sort_by(|(ka, _), (kb, _)| {
                                        beam_cmp_generic::<true, S, S>(
                                            src,
                                            *ka,
                                            src,
                                            *kb,
                                            true,
                                            AtomOrder::Id,
                                            tables,
                                        )
                                    });
                                }
                                sort_map_keys(sa, &mut pa, tables);
                                sort_map_keys(sb, &mut pb, tables);
                            }
                            for (&(_, va), &(_, vb)) in pa.iter().zip(pb.iter()).rev() {
                                if !words_trivially_same::<SAME_SRC, SA, SB>(sa, va, sb, vb) {
                                    stack.push((va, vb));
                                }
                            }
                            for (&(ka, _), &(kb, _)) in pa.iter().zip(pb.iter()).rev() {
                                if !words_trivially_same::<SAME_SRC, SA, SB>(sa, ka, sb, kb) {
                                    stack.push((ka, kb));
                                }
                            }
                        }
                    }
                    (HDR_CLOSURE, HDR_CLOSURE) => {
                        // A loaded fun names its fun entry (one per module and MD5) and
                        // a position in that entry's lambda table. Loaded funs of two
                        // entries, or of one position, need no fun table. Positions can
                        // differ for one fun when the loader merged duplicate lambda rows,
                        // so those compare through the table like decoded funs.
                        let loaded = |hdr: RawWord| {
                            HeaderWord(hdr.0).flags()
                                & (CLOSURE_FLAG_HAS_MOD_ID
                                    | CLOSURE_FLAG_WIRE_FUN
                                    | CLOSURE_FLAG_EXT_FUN
                                    | CLOSURE_FLAG_NATIVE_FUN)
                                == CLOSURE_FLAG_HAS_MOD_ID
                        };
                        let packed = |tail: &[RawWord]| tail.get(1).map_or(0, |w| w.0);
                        let (pa, pb) = (packed(ta), packed(tb));
                        let both_loaded = loaded(ha) && loaded(hb);
                        if both_loaded && (ha != hb || pa as u32 != pb as u32) {
                            return false;
                        }
                        let funs = if both_loaded && pa == pb {
                            None
                        } else {
                            tables.and_then(AtomTable::fun_table)
                        };
                        let (ka, kb) = (FunKey::of(sa, ta, funs), FunKey::of(sb, tb, funs));
                        if !ka.same_entry(&kb) {
                            return false;
                        }
                        for (&xa, &xb) in ka.env().iter().zip(kb.env()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                stack.push((xa, xb));
                            }
                        }
                    }
                    (HDR_NATIVE_REC, HDR_NATIVE_REC) => {
                        if ha.0 != hb.0 || ta.get(1) != tb.get(1) {
                            return false;
                        }
                        let len = RawWord::header_payload(ha.0);
                        if len > 0 {
                            let (Some(ka), Some(kb)) = (
                                ta.get(2).and_then(|&kw| sa.object_tail(kw, TAG_TUPLE)),
                                tb.get(2).and_then(|&kw| sb.object_tail(kw, TAG_TUPLE)),
                            ) else {
                                return false;
                            };
                            let (Some(kea), Some(keb)) = (ka.get(1..1 + len), kb.get(1..1 + len))
                            else {
                                return false;
                            };
                            if kea != keb {
                                return false;
                            }
                            let (Some(va), Some(vb)) = (ta.get(3..3 + len), tb.get(3..3 + len))
                            else {
                                return false;
                            };
                            for (&xa, &xb) in va.iter().zip(vb.iter()).rev() {
                                if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                    stack.push((xa, xb));
                                }
                            }
                        } else if ta.get(2) != tb.get(2) {
                            return false;
                        }
                    }
                    (HDR_LOCAL_REF, HDR_LOCAL_REF) | (HDR_COLD_HANDLE, HDR_COLD_HANDLE) => {
                        if ha != hb || ta.get(1) != tb.get(1) {
                            return false;
                        }
                    }
                    (HDR_EXTERNAL_ID, HDR_EXTERNAL_ID) => {
                        if !crate::etf_wire::external_ids_equal(ta, tb) {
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
// Iterative `beam_cmp_generic` (Exact OTP 29 Total & Arithmetic Term Ordering)
// ============================================================================

#[derive(Clone, Copy)]
enum AtomOrder<'r, 's> {
    /// Order by internal atom id (used when no atom table is supplied or only `=:=` matters).
    Id,
    /// Order by atom name lazily via lock-free `AtomTable::with_pair_str`.
    Table(&'r AtomTable),
    /// Order by a caller-provided resolver (`beam_cmp_cross`).
    Resolver(&'r (dyn Fn(u32) -> &'s str + 'r)),
}

impl<'r, 's> AtomOrder<'r, 's> {
    #[inline(always)]
    const fn from_table(atoms: Option<&'r AtomTable>) -> Self {
        match atoms {
            Some(tbl) => Self::Table(tbl),
            None => Self::Id,
        }
    }

    #[inline(always)]
    const fn is_by_id(self) -> bool {
        matches!(self, Self::Id)
    }

    #[inline]
    fn cmp(self, ia: u32, ib: u32) -> Ordering {
        if ia == ib {
            return Ordering::Equal;
        }
        match self {
            Self::Id => ia.cmp(&ib),
            Self::Table(tbl) => tbl
                .with_pair_str(ia, ib, str::cmp)
                .unwrap_or_else(|| ia.cmp(&ib))
                .then_with(|| ia.cmp(&ib)),
            Self::Resolver(res) => res(ia).cmp(res(ib)).then_with(|| ia.cmp(&ib)),
        }
    }
}

fn beam_cmp_generic<
    'a,
    'b,
    'r,
    's,
    const SAME_SRC: bool,
    SA: CompareSource<'a>,
    SB: CompareSource<'b>,
>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    atom_order: AtomOrder<'r, 's>,
    tables: Option<&AtomTable>,
) -> Ordering {
    let mut stack: Vec<(RawWord, RawWord, bool)> = Vec::new();
    let mut cur_a = a;
    let mut cur_b = b;
    let mut cur_exact = exact;

    loop {
        if words_trivially_same::<SAME_SRC, SA, SB>(sa, cur_a, sb, cur_b) {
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

        let ra = term_order_rank(sa, cur_a);
        let rb = term_order_rank(sb, cur_b);
        if ra != rb {
            return ra.cmp(&rb);
        }

        let step_ord = match ra {
            0 => cmp_numbers(sa, cur_a, sb, cur_b, cur_exact),
            1 => {
                let ia = cur_a.as_atom().unwrap_or(0);
                let ib = cur_b.as_atom().unwrap_or(0);
                atom_order.cmp(ia, ib)
            }
            2 => cmp_references(sa, cur_a, sb, cur_b, tables.and_then(AtomTable::node_table)),
            3 => match cmp_closures_head(
                sa,
                cur_a,
                sb,
                cur_b,
                atom_order,
                tables.and_then(AtomTable::fun_table),
            ) {
                ClosureCmp::Done(ord) => ord,
                ClosureCmp::PushEnv(ea, eb) => {
                    for (&xa, &xb) in ea.iter().zip(eb.iter()).rev() {
                        if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                            stack.push((xa, xb, cur_exact));
                        }
                    }
                    Ordering::Equal
                }
            },
            4 | 5 => cmp_port_or_pid(sa, cur_a, sb, cur_b, tables.and_then(AtomTable::node_table)),
            6 => {
                if cur_a.0 == EMPTY_TUPLE_RAW && cur_b.0 == EMPTY_TUPLE_RAW {
                    Ordering::Equal
                } else if cur_a.0 == EMPTY_TUPLE_RAW {
                    Ordering::Less
                } else if cur_b.0 == EMPTY_TUPLE_RAW {
                    Ordering::Greater
                } else {
                    let (Some(ta), Some(tb)) = (
                        sa.object_tail(cur_a, TAG_TUPLE),
                        sb.object_tail(cur_b, TAG_TUPLE),
                    ) else {
                        return cur_a.0.cmp(&cur_b.0);
                    };
                    let aa = ta.first().map_or(0, |h| RawWord::header_payload(h.0));
                    let ab = tb.first().map_or(0, |h| RawWord::header_payload(h.0));
                    if aa != ab {
                        aa.cmp(&ab)
                    } else if aa == 0 {
                        Ordering::Equal
                    } else {
                        let (Some(ea), Some(eb)) = (ta.get(1..1 + aa), tb.get(1..1 + ab)) else {
                            return cur_a.0.cmp(&cur_b.0);
                        };
                        if let (Some((&ea0, ea_rest)), Some((&eb0, eb_rest))) =
                            (ea.split_first(), eb.split_first())
                        {
                            for (&xa, &xb) in ea_rest.iter().zip(eb_rest.iter()).rev() {
                                if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                    stack.push((xa, xb, cur_exact));
                                }
                            }
                            cur_a = ea0;
                            cur_b = eb0;
                            continue;
                        }
                        Ordering::Equal
                    }
                }
            }
            7 => {
                let (Some(ta), Some(tb)) = (
                    sa.object_tail(cur_a, TAG_BOXED),
                    sb.object_tail(cur_b, TAG_BOXED),
                ) else {
                    return cur_a.0.cmp(&cur_b.0);
                };
                let ha = ta.first().map_or(0, |h| h.0);
                let hb = tb.first().map_or(0, |h| h.0);
                let pa = ta.get(1).map_or(0, |w| w.0);
                let pb = tb.get(1).map_or(0, |w| w.0);
                let mod_ord = atom_order
                    .cmp((pa >> 32) as u32, (pb >> 32) as u32)
                    .then_with(|| atom_order.cmp(pa as u32, pb as u32))
                    .then_with(|| {
                        RawWord::native_rec_is_exported(ha)
                            .cmp(&RawWord::native_rec_is_exported(hb))
                    });
                if mod_ord != Ordering::Equal {
                    mod_ord
                } else {
                    let la = RawWord::header_payload(ha);
                    let lb = RawWord::header_payload(hb);
                    if la != lb {
                        la.cmp(&lb)
                    } else {
                        // Canonical native records are coherent: the key tuple at word 2
                        // holds `la` atom keys and the values from word 3 hold the same
                        // arity as the header's field count, so equal field counts slice
                        // both sides identically.
                        let mut key_ord = Ordering::Equal;
                        if la > 0
                            && let (Some(ka), Some(kb)) = (
                                ta.get(2).and_then(|&kw| sa.object_tail(kw, TAG_TUPLE)),
                                tb.get(2).and_then(|&kw| sb.object_tail(kw, TAG_TUPLE)),
                            )
                            && let (Some(kea), Some(keb)) = (ka.get(1..1 + la), kb.get(1..1 + la))
                        {
                            for (&kwa, &kwb) in kea.iter().zip(keb.iter()) {
                                if kwa != kwb {
                                    let ord = atom_order.cmp(
                                        kwa.as_atom().unwrap_or(0),
                                        kwb.as_atom().unwrap_or(0),
                                    );
                                    if ord != Ordering::Equal {
                                        key_ord = ord;
                                        break;
                                    }
                                }
                            }
                        }
                        if key_ord != Ordering::Equal {
                            key_ord
                        } else if let (Some(va), Some(vb)) = (ta.get(3..3 + la), tb.get(3..3 + lb))
                        {
                            for (&xa, &xb) in va.iter().zip(vb.iter()).rev() {
                                if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                    stack.push((xa, xb, cur_exact));
                                }
                            }
                            Ordering::Equal
                        } else {
                            Ordering::Equal
                        }
                    }
                }
            }
            8 => {
                if let (Some((all_a, ka, va)), Some((all_b, kb, vb))) =
                    (flatmap_slices(sa, cur_a), flatmap_slices(sb, cur_b))
                {
                    if ka.len() != kb.len() {
                        ka.len().cmp(&kb.len())
                    } else if ka.is_empty() {
                        Ordering::Equal
                    } else if ka.len() == 1 || (all_a && all_b && atom_order.is_by_id()) {
                        for (&xa, &xb) in va.iter().zip(vb.iter()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                stack.push((xa, xb, cur_exact));
                            }
                        }
                        for (&xa, &xb) in ka.iter().zip(kb.iter()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                stack.push((xa, xb, true));
                            }
                        }
                        Ordering::Equal
                    } else {
                        // Zero-alloc stack sort (`<= 32` entries) into Erlang exact term order.
                        let n = ka.len();
                        let mut pa = [(RawWord::nil(), RawWord::nil()); 32];
                        let mut pb = [(RawWord::nil(), RawWord::nil()); 32];
                        for i in 0..n {
                            pa[i] = (ka[i], va[i]);
                            pb[i] = (kb[i], vb[i]);
                        }
                        let pa_s = &mut pa[..n];
                        let pb_s = &mut pb[..n];
                        pa_s.sort_by(|(x, _), (y, _)| {
                            beam_cmp_generic::<true, SA, SA>(
                                sa, *x, sa, *y, true, atom_order, tables,
                            )
                        });
                        pb_s.sort_by(|(x, _), (y, _)| {
                            beam_cmp_generic::<true, SB, SB>(
                                sb, *x, sb, *y, true, atom_order, tables,
                            )
                        });
                        for (&(_, xa), &(_, xb)) in pa_s.iter().zip(pb_s.iter()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                stack.push((xa, xb, cur_exact));
                            }
                        }
                        for (&(xa, _), &(xb, _)) in pa_s.iter().zip(pb_s.iter()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, xa, sb, xb) {
                                stack.push((xa, xb, true));
                            }
                        }
                        Ordering::Equal
                    }
                } else {
                    let mut pa = collect_map_pairs(sa, cur_a);
                    let mut pb = collect_map_pairs(sb, cur_b);
                    if pa.len() != pb.len() {
                        pa.len().cmp(&pb.len())
                    } else if pa.is_empty() {
                        Ordering::Equal
                    } else {
                        if pa.len() > 1 {
                            pa.sort_by(|(ka, _), (kb, _)| {
                                beam_cmp_generic::<true, SA, SA>(
                                    sa, *ka, sa, *kb, true, atom_order, tables,
                                )
                            });
                            pb.sort_by(|(ka, _), (kb, _)| {
                                beam_cmp_generic::<true, SB, SB>(
                                    sb, *ka, sb, *kb, true, atom_order, tables,
                                )
                            });
                        }
                        for (&(_, va), &(_, vb)) in pa.iter().zip(pb.iter()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, va, sb, vb) {
                                stack.push((va, vb, cur_exact));
                            }
                        }
                        for (&(ka, _), &(kb, _)) in pa.iter().zip(pb.iter()).rev() {
                            if !words_trivially_same::<SAME_SRC, SA, SB>(sa, ka, sb, kb) {
                                stack.push((ka, kb, true));
                            }
                        }
                        Ordering::Equal
                    }
                }
            }
            9 => Ordering::Equal,
            10 => {
                let mut ca = cur_a;
                let mut cb = cur_b;
                let mut stepped_pair = false;
                let mut equal_unreadable = false;
                while sa.ptr_tag(ca) == Some(TAG_CONS) && sb.ptr_tag(cb) == Some(TAG_CONS) {
                    if words_trivially_same::<SAME_SRC, SA, SB>(sa, ca, sb, cb) {
                        break;
                    }
                    let cons_a = read_cons(sa, ca);
                    let cons_b = read_cons(sb, cb);
                    let (Some((ha, ta)), Some((hb, tb))) = (cons_a, cons_b) else {
                        // A tagged cell whose body is unreadable cannot be walked. Two
                        // unreadable cells at different coordinates rank on their raw
                        // words; two at the same coordinate — distinct slabs, equal
                        // coordinates — count as equal here so the queued siblings on
                        // the work stack still decide the comparison.
                        if cons_a.is_none() && cons_b.is_none() {
                            if ca.0 != cb.0 {
                                return ca.0.cmp(&cb.0);
                            }
                            equal_unreadable = true;
                            break;
                        }
                        // An unreadable cell orders below a readable one.
                        return cons_a.is_some().cmp(&cons_b.is_some());
                    };
                    if words_trivially_same::<SAME_SRC, SA, SB>(sa, ha, sb, hb) {
                        ca = ta;
                        cb = tb;
                        continue;
                    }
                    if !words_trivially_same::<SAME_SRC, SA, SB>(sa, ta, sb, tb) {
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
                if !equal_unreadable && !words_trivially_same::<SAME_SRC, SA, SB>(sa, ca, sb, cb) {
                    cur_a = ca;
                    cur_b = cb;
                    continue;
                }
                Ordering::Equal
            }
            11 => {
                if let (Some(ba), Some(bb)) =
                    (extract_bitstring(sa, cur_a), extract_bitstring(sb, cur_b))
                {
                    ba.cmp(&bb)
                } else {
                    cur_a.0.cmp(&cur_b.0)
                }
            }
            12 => {
                if let (Some(ta), Some(tb)) = (
                    sa.object_tail(cur_a, TAG_BOXED),
                    sb.object_tail(cur_b, TAG_BOXED),
                ) {
                    let ha = ta.first().map_or(0, |w| w.0);
                    let hb = tb.first().map_or(0, |w| w.0);
                    ha.cmp(&hb).then_with(|| {
                        ta.get(1)
                            .map_or(0, |w| w.0)
                            .cmp(&tb.get(1).map_or(0, |w| w.0))
                    })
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

enum ClosureCmp<'a, 'b> {
    Done(Ordering),
    PushEnv(&'a [RawWord], &'b [RawWord]),
}

/// What `=:=`, term order and the map and ETS hashes read of a fun, so all of
/// them agree: two funs are `=:=` exactly when their keys are equal and their
/// free variables are `=:=`, and term order ties exactly then.
///
/// A BEAM fun is the same fun in its loaded (`mod_id`) and its decoded
/// (`NEW_FUN_EXT`) form when module, index, `old_uniq`, the 16-byte `uniq`,
/// arity and free variables agree. ERTS keys its fun entries on module, index,
/// arity and `uniq` (`erl_fun.c`, `fun_cmp`) and orders funs by module, index
/// and `old_uniq` (`utils.c`); the key here holds all of them, so term order
/// keeps ERTS's order and ties only on `=:=` funs. Compilers derive `old_uniq`
/// from the module MD5, so only decoded funs with a forged `old_uniq` differ
/// from ERTS, which merges them into one entry.
#[derive(Clone, Copy)]
pub(crate) enum FunKey<'a> {
    /// A DREAM native closure: its handle word, then its captures.
    Native { packed: u64, env: &'a [RawWord] },
    /// A loaded fun whose generation this comparison's fun table does not record.
    Unresolved {
        flags: u8,
        packed: u64,
        env: &'a [RawWord],
    },
    /// A BEAM local fun, loaded or decoded.
    Local {
        module_atom: u32,
        index: i32,
        old_uniq: Option<i32>,
        uniq: Option<[u8; 16]>,
        arity: Option<u8>,
        env: &'a [RawWord],
    },
    /// `fun M:F/A`.
    Export {
        module_atom: u32,
        function_atom: u32,
        arity: RawWord,
    },
}

impl<'a> FunKey<'a> {
    /// The key of the `HDR_CLOSURE` object whose words, from its header, are `tail`.
    pub(crate) fn of<S: CompareSource<'a>>(
        src: S,
        tail: &'a [RawWord],
        funs: Option<&FunIdentityTable>,
    ) -> Self {
        let hdr = tail.first().map_or(0, |w| w.0);
        let flags = HeaderWord(hdr).flags();
        let packed = tail.get(1).map_or(0, |w| w.0);
        let raw_env = || tail.get(2..2 + RawWord::header_payload(hdr)).unwrap_or(&[]);
        if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
            return Self::Export {
                module_atom: (packed >> 32) as u32,
                function_atom: packed as u32,
                arity: tail.get(2).copied().unwrap_or(RawWord(0)),
            };
        }
        if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
            return Self::Native {
                packed,
                env: raw_env(),
            };
        }
        let Some(entry) = local_fun_entry(tail, funs) else {
            return Self::Unresolved {
                flags,
                packed,
                env: raw_env(),
            };
        };
        let uniq = match entry.uniq {
            FunUniq::None => None,
            FunUniq::Bytes(bytes) => Some(bytes),
            FunUniq::Binary(word) => fun_uniq_bytes(src, word),
        };
        Self::Local {
            module_atom: entry.module_atom,
            index: entry.index,
            old_uniq: entry.old_uniq,
            uniq,
            arity: entry.arity,
            env: tail
                .get(entry.env_start..entry.env_start + entry.env_len)
                .unwrap_or(&[]),
        }
    }

    /// The free variables (captures), compared after the key.
    pub(crate) fn env(&self) -> &'a [RawWord] {
        match *self {
            Self::Native { env, .. } | Self::Unresolved { env, .. } | Self::Local { env, .. } => {
                env
            }
            Self::Export { .. } => &[],
        }
    }

    /// Feeds the key's identity to a hash, one word at a time, so equal keys hash alike.
    /// The free variables are the caller's to hash.
    pub(crate) fn hash_words(&self, mut word: impl FnMut(u64)) {
        match *self {
            Self::Native { packed, env } => {
                word(0);
                word(packed);
                word(env.len() as u64);
            }
            Self::Unresolved { flags, packed, env } => {
                word(1);
                word(u64::from(flags));
                word(packed);
                word(env.len() as u64);
            }
            Self::Local {
                module_atom,
                index,
                old_uniq,
                uniq,
                arity,
                env,
            } => {
                word(2);
                word(u64::from(module_atom));
                word(index as u64);
                word(old_uniq.map_or(u64::MAX, |u| u64::from(u as u32)));
                let [lo, hi] = uniq.map_or([u64::MAX; 2], |bytes| {
                    let (lo, hi) = bytes.split_at(8);
                    [lo, hi].map(|half| u64::from_le_bytes(half.try_into().unwrap_or([0; 8])))
                });
                word(lo);
                word(hi);
                word(arity.map_or(u64::MAX, u64::from));
                word(env.len() as u64);
            }
            Self::Export {
                module_atom,
                function_atom,
                arity,
            } => {
                word(3);
                word((u64::from(module_atom) << 32) | u64::from(function_atom));
                word(arity.0);
            }
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Native { .. } => 0,
            Self::Unresolved { .. } => 1,
            Self::Local { .. } => 2,
            Self::Export { .. } => 3,
        }
    }

    /// Whether `self` and `other` name the same fun, before their free variables.
    pub(crate) fn same_entry(&self, other: &FunKey<'_>) -> bool {
        match (*self, *other) {
            (
                Self::Native { packed, env },
                FunKey::Native {
                    packed: packed_b,
                    env: env_b,
                },
            ) => packed == packed_b && env.len() == env_b.len(),
            (
                Self::Unresolved { flags, packed, env },
                FunKey::Unresolved {
                    flags: flags_b,
                    packed: packed_b,
                    env: env_b,
                },
            ) => flags == flags_b && packed == packed_b && env.len() == env_b.len(),
            (
                Self::Local {
                    module_atom,
                    index,
                    old_uniq,
                    uniq,
                    arity,
                    env,
                },
                FunKey::Local {
                    module_atom: module_b,
                    index: index_b,
                    old_uniq: old_uniq_b,
                    uniq: uniq_b,
                    arity: arity_b,
                    env: env_b,
                },
            ) => {
                (module_atom, index, old_uniq, uniq, arity, env.len())
                    == (module_b, index_b, old_uniq_b, uniq_b, arity_b, env_b.len())
            }
            (
                Self::Export {
                    module_atom,
                    function_atom,
                    arity,
                },
                FunKey::Export {
                    module_atom: module_b,
                    function_atom: function_b,
                    arity: arity_b,
                },
            ) => (module_atom, function_atom, arity) == (module_b, function_b, arity_b),
            _ => false,
        }
    }

    /// Term order of `self` and `other` before their free variables. Native funs
    /// sort first, then unresolved loaded funs, then BEAM local funs, then
    /// external funs (`utils.c`: external funs compare greater than local ones).
    /// Local funs follow ERTS: module name, index and `old_uniq`
    /// (`utils.c`, `_TAG_HEADER_FUN`), then the `uniq` and arity ERTS's fun
    /// entry also keys on, so funs that are not `=:=` never tie, then the number
    /// of free variables.
    fn cmp_entry<'r, 's>(&self, other: &FunKey<'_>, atom_order: AtomOrder<'r, 's>) -> Ordering {
        match (*self, *other) {
            (
                Self::Native { packed, env },
                FunKey::Native {
                    packed: packed_b,
                    env: env_b,
                },
            ) => packed.cmp(&packed_b).then(env.len().cmp(&env_b.len())),
            (
                Self::Unresolved { flags, packed, env },
                FunKey::Unresolved {
                    flags: flags_b,
                    packed: packed_b,
                    env: env_b,
                },
            ) => (flags, packed, env.len()).cmp(&(flags_b, packed_b, env_b.len())),
            (
                Self::Local {
                    module_atom,
                    index,
                    old_uniq,
                    uniq,
                    arity,
                    env,
                },
                FunKey::Local {
                    module_atom: module_b,
                    index: index_b,
                    old_uniq: old_uniq_b,
                    uniq: uniq_b,
                    arity: arity_b,
                    env: env_b,
                },
            ) => old_uniq
                .is_some()
                .cmp(&old_uniq_b.is_some())
                .then_with(|| atom_order.cmp(module_atom, module_b))
                .then_with(|| {
                    (index, old_uniq, uniq, arity, env.len()).cmp(&(
                        index_b,
                        old_uniq_b,
                        uniq_b,
                        arity_b,
                        env_b.len(),
                    ))
                }),
            (
                Self::Export {
                    module_atom,
                    function_atom,
                    arity,
                },
                FunKey::Export {
                    module_atom: module_b,
                    function_atom: function_b,
                    arity: arity_b,
                },
            ) => atom_order
                .cmp(module_atom, module_b)
                .then_with(|| atom_order.cmp(function_atom, function_b))
                .then_with(|| arity.as_small().cmp(&arity_b.as_small())),
            (a, b) => a.rank().cmp(&b.rank()),
        }
    }
}

/// The 16 bytes of a decoded fun's `uniq` binary.
fn fun_uniq_bytes<'a, S: CompareSource<'a>>(src: S, word: RawWord) -> Option<[u8; 16]> {
    let bits = extract_bitstring(src, word)?;
    if bits.bit_len != 128 || bits.bit_offset % 8 != 0 {
        return None;
    }
    let base = bits.bit_offset / 8;
    Some(core::array::from_fn(|i| bits.byte_at(base + i)))
}

/// The node a pid, port or reference belongs to: this VM, or a slot of its node table.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityNode {
    Local,
    Remote(NodeSlot),
}

#[inline]
fn flatmap_slices<'a, S: CompareSource<'a>>(
    src: S,
    map: RawWord,
) -> Option<(bool, &'a [RawWord], &'a [RawWord])> {
    let tail = src.object_tail(map, TAG_BOXED)?;
    flatmap_slices_from_tail(src, tail)
}

#[inline]
fn flatmap_slices_from_tail<'a, S: CompareSource<'a>>(
    src: S,
    tail: &'a [RawWord],
) -> Option<(bool, &'a [RawWord], &'a [RawWord])> {
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_FLATMAP {
        return None;
    }
    let arity = RawWord::header_payload(hdr);
    if arity > 32 {
        return None;
    }
    const ALL_ATOMS_CANON: u8 = FLATMAP_FLAG_ALL_ATOMS | FLATMAP_FLAG_SORTED_CANON;
    let all_atoms = (HeaderWord(hdr).flags() & ALL_ATOMS_CANON) == ALL_ATOMS_CANON;
    if arity == 0 {
        return Some((true, &[], &[]));
    }
    let kt_word = *tail.get(1)?;
    let ks_tail = src.object_tail(kt_word, TAG_TUPLE)?;
    let kt_hdr = ks_tail.first()?.0;
    if (kt_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(kt_hdr) != arity {
        return None;
    }
    let keys = ks_tail.get(1..1 + arity)?;
    let vals = tail.get(2..2 + arity)?;
    Some((all_atoms, keys, vals))
}

/// OTP's `CMP_NODES` (`erts/emulator/beam/utils.c`): equal nodes compare equal, others by
/// name as atoms compare (their text), then by creation. Without a node table, this VM's
/// node sorts first and remote nodes by slot.
///
/// The name order (and the raw-immediate fallback) assumes one shared atom and node
/// namespace — the single VM's tables, which ordinary in-VM detached comparison supplies.
/// Comparing raw words across independent VMs is out of scope.
pub(crate) fn cmp_identity_nodes(
    nodes: Option<&NodeIdentityTable>,
    a: IdentityNode,
    b: IdentityNode,
) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    if let Some(table) = nodes {
        let resolve = |node: IdentityNode| -> Option<(std::borrow::Cow<'static, str>, u32)> {
            match node {
                IdentityNode::Local => match table.local() {
                    Some((name, cr)) => Some((std::borrow::Cow::Owned(name), cr)),
                    None => Some((std::borrow::Cow::Borrowed("nonode@nohost"), 0)),
                },
                IdentityNode::Remote(slot) => table
                    .resolve(slot)
                    .map(|(name, cr)| (std::borrow::Cow::Owned(name), cr)),
            }
        };
        if let (Some((name_a, creation_a)), Some((name_b, creation_b))) = (resolve(a), resolve(b)) {
            return name_a
                .as_bytes()
                .cmp(name_b.as_bytes())
                .then(creation_a.cmp(&creation_b));
        }
    }
    match (a, b) {
        (IdentityNode::Local, _) => Ordering::Less,
        (_, IdentityNode::Local) => Ordering::Greater,
        (IdentityNode::Remote(sa), IdentityNode::Remote(sb)) => sa.0.cmp(&sb.0),
    }
}

/// `(serial, number, node)` of a pid, in the numbers its wire form carries: a local pid
/// travels as `NEW_PID_EXT` with its slot id as the number and its scheduler home and
/// generation as the serial. `tail` is the boxed object of an external pid.
pub(crate) fn pid_cmp_key(
    word: RawWord,
    tail: Option<&[RawWord]>,
) -> Option<(u32, u32, IdentityNode)> {
    if let Some((sched_home, generation, local_id)) = word.as_pid() {
        let serial = ((u32::from(sched_home) & 0x3FF) << 14) | (u32::from(generation) & 0x3FFF);
        return Some((serial, local_id, IdentityNode::Local));
    }
    let tail = tail?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID || HeaderWord(hdr).flags() & 0b11 != 0 {
        return None;
    }
    let w1 = tail.get(1)?.0;
    let slot = NodeSlot(RawWord::header_payload(hdr) as u32);
    Some(((w1 >> 32) as u32, w1 as u32, IdentityNode::Remote(slot)))
}

/// `(node, number)` of a port, the number as its `V4_PORT_EXT` wire form carries it.
pub(crate) fn port_cmp_key(word: RawWord, tail: Option<&[RawWord]>) -> Option<(IdentityNode, u64)> {
    if let Some(number) = word.as_port_number() {
        return Some((IdentityNode::Local, number));
    }
    let tail = tail?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID || HeaderWord(hdr).flags() & 0b11 != 1 {
        return None;
    }
    let slot = NodeSlot(RawWord::header_payload(hdr) as u32);
    Some((IdentityNode::Remote(slot), tail.get(1)?.0))
}

/// `(node, ids)` of a reference, its ids zero-padded to five and most significant first, as
/// OTP compares them (`ref_common`: missing high words are zero).
pub(crate) fn ref_cmp_key(tail: &[RawWord]) -> Option<(IdentityNode, [u32; 5])> {
    let hdr = tail.first()?.0;
    let w1 = tail.get(1)?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_LOCAL_REF | HDR_COLD_HANDLE => {
            let [id0, id1, id2] = crate::etf_wire::local_ref_wire_numbers(hdr, w1);
            Some((IdentityNode::Local, [0, 0, id2, id1, id0]))
        }
        HDR_EXTERNAL_ID => {
            let (slot, ids, _) = dreamvm_core_word::erly_bridge::external_ref_parts(tail)?;
            Some((
                IdentityNode::Remote(slot),
                [ids[4], ids[3], ids[2], ids[1], ids[0]],
            ))
        }
        _ => None,
    }
}

/// OTP's reference order: node, then ids from the most significant down.
#[inline]
fn cmp_references<'a, 'b, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    nodes: Option<&NodeIdentityTable>,
) -> Ordering {
    let key_a = sa.object_tail(a, TAG_BOXED).and_then(ref_cmp_key);
    let key_b = sb.object_tail(b, TAG_BOXED).and_then(ref_cmp_key);
    let (Some((node_a, ids_a)), Some((node_b, ids_b))) = (key_a, key_b) else {
        return a.0.cmp(&b.0);
    };
    cmp_identity_nodes(nodes, node_a, node_b).then_with(|| ids_a.cmp(&ids_b))
}

/// OTP's pid and port order (`erts/emulator/beam/utils.c` `erts_cmp`). Pids compare serial,
/// then number, then node, whichever node they live on. Ports compare number between two
/// local ports, node alone between a local and a remote one, and node then number between
/// two remote ones.
#[inline]
fn cmp_port_or_pid<'a, 'b, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    nodes: Option<&NodeIdentityTable>,
) -> Ordering {
    let tail_a = sa.object_tail(a, TAG_BOXED);
    let tail_b = sb.object_tail(b, TAG_BOXED);
    if let (Some(pa), Some(pb)) = (pid_cmp_key(a, tail_a), pid_cmp_key(b, tail_b)) {
        return pa
            .0
            .cmp(&pb.0)
            .then(pa.1.cmp(&pb.1))
            .then_with(|| cmp_identity_nodes(nodes, pa.2, pb.2));
    }
    if let (Some((node_a, num_a)), Some((node_b, num_b))) =
        (port_cmp_key(a, tail_a), port_cmp_key(b, tail_b))
    {
        // Between a local and a remote port the nodes always differ, so only they decide.
        return cmp_identity_nodes(nodes, node_a, node_b).then(num_a.cmp(&num_b));
    }
    a.0.cmp(&b.0)
}

#[inline]
fn cmp_closures_head<'a, 'b, 'r, 's, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    atom_order: AtomOrder<'r, 's>,
    funs: Option<&FunIdentityTable>,
) -> ClosureCmp<'a, 'b> {
    let (Some(ta), Some(tb)) = (sa.object_tail(a, TAG_BOXED), sb.object_tail(b, TAG_BOXED)) else {
        return ClosureCmp::Done(a.0.cmp(&b.0));
    };
    let (ka, kb) = (FunKey::of(sa, ta, funs), FunKey::of(sb, tb, funs));
    let ord = ka.cmp_entry(&kb, atom_order);
    if ord != Ordering::Equal || ka.env().is_empty() {
        return ClosureCmp::Done(ord);
    }
    ClosureCmp::PushEnv(ka.env(), kb.env())
}

/// Global Erlang type rank:
/// `Number(0) < Atom(1) < Reference(2) < Fun(3) < Port(4) < Pid(5) < Tuple(6) < NativeRecord(7) < Map(8) < Nil(9) < Cons(10) < Bitstring(11)`.
#[inline]
fn term_order_rank<'a, S: CompareSource<'a>>(src: S, w: RawWord) -> u8 {
    if w.as_small().is_some() {
        return 0;
    }
    if w.0 == NIL_RAW {
        return 9;
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return 6;
    }
    match w.0 & IMM_BYTE_MASK {
        IMM_ATOM_TAG => return 1,
        IMM_PORT_TAG => return 4,
        IMM_PID_TAG => return 5,
        _ => {}
    }
    match src.ptr_tag(w) {
        Some(TAG_TUPLE) => 6,
        Some(TAG_CONS) => 10,
        Some(TAG_BOXED) => {
            if let Some(hdr) = src.object_tail(w, TAG_BOXED).and_then(|s| s.first()) {
                match hdr.0 & HDR_SUBTAG_MASK {
                    HDR_BIG_INT | HDR_FLOAT => 0,
                    HDR_LOCAL_REF => 2,
                    HDR_CLOSURE => 3,
                    HDR_NATIVE_REC => 7,
                    HDR_FLATMAP | HDR_HAMT_NODE => 8,
                    HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => 11,
                    HDR_COLD_HANDLE => 2,
                    HDR_EXTERNAL_ID => match (hdr.0 >> 7) & 0b11 {
                        0 => 5,
                        1 => 4,
                        2 => 2,
                        _ => 12,
                    },
                    _ => 12,
                }
            } else {
                12
            }
        }
        _ => 12,
    }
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
fn as_num<'a, S: CompareSource<'a>>(src: S, w: RawWord) -> Option<NumRef<'a>> {
    if let Some(i) = w.as_small() {
        return Some(NumRef::Small(i));
    }
    let tail = src.object_tail(w, TAG_BOXED)?;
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
fn cmp_numbers<'a, 'b, SA: CompareSource<'a>, SB: CompareSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
) -> Ordering {
    let (Some(na), Some(nb)) = (as_num(sa, a), as_num(sb, b)) else {
        return a.0.cmp(&b.0);
    };
    match (na, nb) {
        (NumRef::Small(ia), NumRef::Small(ib)) => ia.cmp(&ib),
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
            // Heap floats are finite by admission (ETF decoding, the native encoders and
            // the Rustler bridge all reject non-finite values), so `exact` orders with
            // `total_cmp` and the arithmetic branches compare admitted finite values; a
            // raw non-finite bit pattern that bypassed admission has no order here.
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
pub(crate) enum BitBacking<'a> {
    HeapBin {
        words: &'a [RawWord],
        total_bytes: usize,
    },
    RefcBin(&'a [u8]),
}

pub(crate) struct BitSlice<'a> {
    pub backing: BitBacking<'a>,
    pub bit_offset: usize,
    pub bit_len: usize,
}

impl<'a> BitSlice<'a> {
    /// The `bit_len` bits from `rel_bit` on, which must lie inside this slice.
    fn slice(&self, rel_bit: usize, bit_len: usize) -> Self {
        Self {
            backing: self.backing,
            bit_offset: self.bit_offset + rel_bit,
            bit_len,
        }
    }

    #[inline(always)]
    pub(crate) fn byte_at(&self, byte_idx: usize) -> u8 {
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
    pub(crate) fn bit_at(&self, rel_bit: usize) -> u8 {
        let abs = self.bit_offset + rel_bit;
        let byte = self.byte_at(abs >> 3);
        (byte >> (7 - (abs & 7))) & 1
    }

    /// Reads `count` bits (`1..=64`) starting at `rel_bit`, left-aligned at bit 63 (`MSB`).
    #[inline]
    pub(crate) fn read_bits_msb(&self, rel_bit: usize, count: usize) -> u64 {
        let mut acc = 0u64;
        for i in 0..count {
            acc = (acc << 1) | (self.bit_at(rel_bit + i) as u64);
        }
        acc << (64 - count)
    }

    pub(crate) fn cmp(&self, other: &Self) -> Ordering {
        let common_bits = self.bit_len.min(other.bit_len);
        if (self.bit_offset & 7) == 0 && (other.bit_offset & 7) == 0 {
            let base_a = self.bit_offset >> 3;
            let base_b = other.bit_offset >> 3;
            let common_bytes = common_bits >> 3;
            match (self.backing, other.backing) {
                (BitBacking::RefcBin(sa), BitBacking::RefcBin(sb)) => {
                    if let (Some(wa), Some(wb)) = (
                        sa.get(base_a..base_a + common_bytes),
                        sb.get(base_b..base_b + common_bytes),
                    ) {
                        let ord = wa.cmp(wb);
                        if ord != Ordering::Equal {
                            return ord;
                        }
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

    pub(crate) fn eq_exact(&self, other: &Self) -> bool {
        self.bit_len == other.bit_len && self.cmp(other) == Ordering::Equal
    }
}

pub(crate) fn extract_bitstring<'a, S: CompareSource<'a>>(
    src: S,
    w: RawWord,
) -> Option<BitSlice<'a>> {
    let tail = src.object_tail(w, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let (orig_word, orig_tail, bit_offset, bit_len) = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (
            w,
            tail,
            0usize,
            RawWord::header_payload(hdr).checked_mul(8)?,
        ),
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            let orig_tail = src.object_tail(orig, TAG_BOXED)?;
            let bit_off = (sub[2].0 as usize)
                .checked_mul(8)?
                .checked_add(bit_off_rem as usize)?;
            let bit_len = (sub[3].0 as usize)
                .checked_mul(8)?
                .checked_add(bit_len_rem as usize)?;
            (orig, orig_tail, bit_off, bit_len)
        }
        _ => return None,
    };

    let orig_hdr = orig_tail.first()?.0;
    let total_bytes = RawWord::header_payload(orig_hdr);
    let total_bits = total_bytes.checked_mul(8)?;
    if bit_offset.checked_add(bit_len)? > total_bits {
        return None;
    }

    let backing = match orig_hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let data_words = total_bytes.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            BitBacking::HeapBin { words, total_bytes }
        }
        HDR_REFC_BIN => {
            let bin_id = orig_tail.get(1)?.0 as u32;
            BitBacking::RefcBin(src.refc_slice(orig_word, bin_id, total_bytes)?)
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
// Iterative Map Pair Collection (`FlatMap` and large-map trie)
// ============================================================================

/// The `(key, value)` pairs of the map at `map` in iteration order, read from any
/// [`TermSource`](crate::ets_full::TermSource), including overflow-region terms.
///
/// Precondition: `map` is a canonical map whose words live in `src`; the returned pairs
/// are raw coordinates meaningful only in that source. Passing a word that is absent or
/// not a map returns an empty `Vec` (malformed maps have no partial-read guarantee).
pub fn map_pairs_in_source<'a, S: crate::ets_full::TermSource<'a>>(
    src: S,
    map: RawWord,
) -> Vec<(RawWord, RawWord)> {
    collect_map_pairs(crate::ets_full::CmpSrc(src), map)
}

pub(crate) fn collect_map_pairs<'a, S: CompareSource<'a>>(
    src: S,
    map: RawWord,
) -> Vec<(RawWord, RawWord)> {
    let mut out = Vec::new();
    let Some(s) = src.object_tail(map, TAG_BOXED) else {
        return out;
    };
    let Some(&hdr) = s.first() else {
        return out;
    };
    match hdr.0 & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr.0);
            if arity == 0 {
                return out;
            }
            let Some(&kt_word) = s.get(1) else {
                return out;
            };
            let Some(ks_tail) = src.object_tail(kt_word, TAG_TUPLE) else {
                return out;
            };
            let Some(&kt_hdr) = ks_tail.first() else {
                return out;
            };
            if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return out;
            }
            if let (Some(keys), Some(vals)) = (ks_tail.get(1..1 + arity), s.get(2..2 + arity)) {
                out.reserve(arity);
                for (&k, &v) in keys.iter().zip(vals.iter()) {
                    out.push((k, v));
                }
            }
        }
        HDR_HAMT_NODE => {
            let mut nodes = vec![map];
            while let Some(node) = nodes.pop() {
                let Some(ns) = src.object_tail(node, TAG_BOXED) else {
                    continue;
                };
                match crate::hamt::decode_hamt_node(ns) {
                    Some(crate::hamt::HamtNodeView::Champ {
                        inline_kvs,
                        subnodes,
                        ..
                    }) => {
                        let (pairs, _) = inline_kvs.as_chunks::<2>();
                        for &[k, v] in pairs {
                            out.push((k, v));
                        }
                        nodes.extend(subnodes.iter().rev().copied());
                    }
                    Some(crate::hamt::HamtNodeView::Collision { inline_kvs, .. }) => {
                        let (pairs, _) = inline_kvs.as_chunks::<2>();
                        for &[k, v] in pairs {
                            out.push((k, v));
                        }
                    }
                    None => {}
                }
            }
        }
        _ => {}
    }
    out
}

// ============================================================================
// Cooperative Term Order (`BeamCmpCursor`) for Suspendable Encoders
// ============================================================================

/// Bits of two binaries compared per unit of [`BeamCmpCursor`] fuel (`4 KiB`).
const CMP_SLICE_BITS: usize = 4096 * 8;

/// The most bits of two binaries to compare in one step with `byte_fuel` left.
fn cmp_slice_bits(byte_fuel: usize) -> usize {
    byte_fuel.saturating_mul(8).min(CMP_SLICE_BITS)
}

/// Pairs moved per unit of fuel once one side of a merge has run out.
const MERGE_COPY_PAIRS: usize = 64;

/// Collects a map's pairs one trie node at a time, in iteration order.
///
/// Holds raw words of the source heap, which a collection between steps relocates
/// through [`Self::visit_roots`].
#[derive(Default)]
pub struct MapPairsCursor {
    nodes: Vec<RawWord>,
    pairs: Vec<RawWord>,
    len: usize,
}

impl MapPairsCursor {
    /// Starts on `map`; `None` when it is not a well-formed map. A flatmap's pairs are
    /// collected at once, so its cursor starts out done.
    pub fn new<S: RawWordSource + ?Sized>(src: &S, map: RawWord) -> Option<Self> {
        if let Some((_, keys, vals)) = flatmap_slices(WordSrc(src), map) {
            let mut pairs = Vec::with_capacity(2 * keys.len());
            for (&key, &val) in keys.iter().zip(vals) {
                pairs.extend([key, val]);
            }
            return Some(Self {
                nodes: Vec::new(),
                len: keys.len(),
                pairs,
            });
        }
        let len = crate::hamt::hamt_head_size(src.read_tail(map, TAG_BOXED)?)?;
        Some(Self {
            nodes: vec![map],
            pairs: Vec::with_capacity(len.checked_mul(2)?),
            len,
        })
    }

    /// The map's size.
    #[must_use]
    pub fn size(&self) -> usize {
        self.len
    }

    /// The keys collected so far.
    pub fn keys(&self) -> impl Iterator<Item = RawWord> + '_ {
        self.pairs.iter().step_by(2).copied()
    }

    /// Whether every pair is collected.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Reads one trie node. `None` when the trie is malformed or does not hold
    /// [`Self::size`] pairs.
    pub fn step<S: RawWordSource + ?Sized>(&mut self, src: &S) -> Option<()> {
        if let Some(node) = self.nodes.pop() {
            match crate::hamt::decode_hamt_node(src.read_tail(node, TAG_BOXED)?)? {
                crate::hamt::HamtNodeView::Champ {
                    inline_kvs,
                    subnodes,
                    ..
                } => {
                    self.pairs.extend_from_slice(inline_kvs);
                    self.nodes.extend(subnodes.iter().rev());
                }
                crate::hamt::HamtNodeView::Collision { inline_kvs, .. } => {
                    self.pairs.extend_from_slice(inline_kvs);
                }
            }
        }
        let wanted = 2 * self.len;
        let fits = if self.nodes.is_empty() {
            self.pairs.len() == wanted
        } else {
            self.pairs.len() <= wanted
        };
        fits.then_some(())
    }

    /// The collected pairs: `[K0, V0, K1, V1, ...]`.
    #[must_use]
    pub fn into_pairs(self) -> Vec<RawWord> {
        self.pairs
    }

    /// Visits every heap word held here.
    pub fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        self.nodes.iter_mut().for_each(&mut *visit);
        self.pairs.iter_mut().for_each(visit);
    }
}

/// A bottom-up merge sort of one map's pairs by key, which stops at each key comparison.
#[derive(Default)]
struct MapSort {
    source: MapPairsCursor,
    /// The merged runs of the current pass.
    merged: Vec<RawWord>,
    /// Pairs in each sorted run.
    width: usize,
    /// First pair of the two runs being merged.
    lo: usize,
    /// Next pair of the left and of the right run.
    left: usize,
    right: usize,
    /// The keys at `left` and `right` are being compared.
    comparing: bool,
}

enum SortStep {
    Working,
    Compare(RawWord, RawWord),
    Done,
}

impl MapSort {
    fn new(source: MapPairsCursor) -> Self {
        Self {
            source,
            width: 1,
            right: 1,
            ..Self::default()
        }
    }

    /// Works up to the next two keys to compare. Small integers compare right here, for
    /// one `fuel` each after the first.
    fn step<S: RawWordSource + ?Sized>(&mut self, src: &S, fuel: &mut usize) -> SortStep {
        if !self.source.is_done() {
            if self.source.step(src).is_none() {
                // Malformed maps have no order; end the walk.
                self.source = MapPairsCursor::default();
            }
            return SortStep::Working;
        }
        let pairs = &self.source.pairs;
        let len = pairs.len() / 2;
        if self.width >= len {
            return SortStep::Done;
        }
        if self.merged.is_empty() {
            self.merged.reserve(pairs.len());
        }
        let mid = (self.lo + self.width).min(len);
        let hi = (mid + self.width).min(len);
        while self.left < mid && self.right < hi {
            let pairs = &self.source.pairs;
            let (a, b) = (pairs[2 * self.left], pairs[2 * self.right]);
            let (Some(int_a), Some(int_b)) = (a.as_small(), b.as_small()) else {
                return SortStep::Compare(a, b);
            };
            self.settle(int_a.cmp(&int_b));
            if *fuel == 0 {
                return SortStep::Working;
            }
            *fuel -= 1;
        }
        let pairs = &self.source.pairs;
        let (rest, end) = if self.left < mid {
            (&mut self.left, mid)
        } else {
            (&mut self.right, hi)
        };
        let stop = end.min(*rest + MERGE_COPY_PAIRS);
        self.merged.extend_from_slice(&pairs[2 * *rest..2 * stop]);
        *rest = stop;
        if stop == end {
            self.lo = hi;
            if hi == len {
                core::mem::swap(&mut self.source.pairs, &mut self.merged);
                self.merged.clear();
                self.width *= 2;
                self.lo = 0;
            }
            self.left = self.lo;
            self.right = (self.lo + self.width).min(len);
        }
        SortStep::Working
    }

    /// Moves on the smaller of the two compared pairs.
    fn settle(&mut self, ord: Ordering) {
        let next = if ord == Ordering::Greater {
            &mut self.right
        } else {
            &mut self.left
        };
        self.merged
            .extend_from_slice(&self.source.pairs[2 * *next..2 * *next + 2]);
        *next += 1;
        self.comparing = false;
    }
}

#[derive(Clone, Copy)]
enum CmpKind {
    /// The terms `a` and `b`.
    Terms { exact: bool },
    /// The lists from the cells (or tails) `a` and `b` on.
    List { exact: bool },
    /// Words `next..end` of the objects `a` and `b`.
    Fields {
        tag: u64,
        next: usize,
        end: usize,
        exact: bool,
    },
    /// The bitstrings `a` and `b` from bit `next` on.
    Bits { next: usize },
    /// The last two of [`BeamCmpCursor::maps`], once sorted: their keys, then their values.
    Map { next: usize, exact: bool },
    /// Sorts `maps[map]`. An order found above this frame is the order of two of its keys.
    Sort { map: usize },
}

struct CmpFrame {
    a: RawWord,
    b: RawWord,
    kind: CmpKind,
}

/// [`beam_cmp_in_source`] in slices, for terms too large to compare in one turn.
///
/// A unit of fuel pays for one list cell, tuple element, record field or map step, or
/// for up to 4 KiB of two binaries, whose bytes are paid for as well. Comparing two
/// numbers, atoms, identities, fun heads or record heads is one step whatever their
/// size.
///
/// The cursor holds raw words of the source heap, which a collection between steps
/// relocates through [`Self::visit_roots`].
#[derive(Default)]
pub struct BeamCmpCursor {
    frames: Vec<CmpFrame>,
    maps: Vec<MapSort>,
}

impl BeamCmpCursor {
    /// Starts comparing `a` with `b`, dropping any unfinished work.
    pub fn start_cmp(&mut self, a: RawWord, b: RawWord, exact: bool) {
        self.maps.clear();
        self.frames.clear();
        self.push(a, b, CmpKind::Terms { exact });
    }

    /// Starts sorting the pairs of `map` by key in exact term order, dropping any
    /// unfinished work. Once [`Self::step`] returns an order, [`Self::take_sorted`]
    /// has the pairs.
    pub fn start_sort(&mut self, map: MapPairsCursor) {
        self.maps.clear();
        self.frames.clear();
        self.push_sort(map);
    }

    /// The pairs [`Self::start_sort`] sorted: `[K0, V0, K1, V1, ...]`.
    #[must_use]
    pub fn take_sorted(&mut self) -> Vec<RawWord> {
        self.maps
            .pop()
            .map_or_else(Vec::new, |sort| sort.source.pairs)
    }

    /// Runs until the order is known, or until `fuel` or `byte_fuel` runs out (`None`).
    /// Binary payload takes a byte of `byte_fuel` for each byte compared, never more
    /// than is left.
    pub fn step<S: RawWordSource + ?Sized>(
        &mut self,
        src: &S,
        atoms: Option<&AtomTable>,
        fuel: &mut usize,
        byte_fuel: &mut usize,
    ) -> Option<Ordering> {
        while !self.frames.is_empty() {
            if *byte_fuel == 0 {
                return None;
            }
            *fuel = fuel.checked_sub(1)?;
            let ord = self.advance(src, atoms, fuel, byte_fuel);
            if ord != Ordering::Equal && !self.settle_keys(ord) {
                return Some(ord);
            }
        }
        Some(Ordering::Equal)
    }

    /// Visits every heap word held here.
    pub fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        for frame in &mut self.frames {
            visit(&mut frame.a);
            visit(&mut frame.b);
        }
        for sort in &mut self.maps {
            sort.source.visit_roots(visit);
            sort.merged.iter_mut().for_each(&mut *visit);
        }
    }

    fn push(&mut self, a: RawWord, b: RawWord, kind: CmpKind) {
        self.frames.push(CmpFrame { a, b, kind });
    }

    fn push_sort(&mut self, map: MapPairsCursor) {
        let kind = CmpKind::Sort {
            map: self.maps.len(),
        };
        self.maps.push(MapSort::new(map));
        self.push(RawWord::nil(), RawWord::nil(), kind);
    }

    /// Hands an order to the innermost sort, dropping the frames that found it. False
    /// when no sort is open, so it is the order of the whole comparison.
    fn settle_keys(&mut self, ord: Ordering) -> bool {
        while let Some(frame) = self.frames.last() {
            match frame.kind {
                CmpKind::Sort { map } => {
                    self.maps[map].settle(ord);
                    return true;
                }
                CmpKind::Map { .. } => self.maps.truncate(self.maps.len() - 2),
                _ => {}
            }
            self.frames.pop();
        }
        false
    }

    /// Takes one step of the top frame. `Equal` means nothing decided yet.
    fn advance<S: RawWordSource + ?Sized>(
        &mut self,
        src: &S,
        atoms: Option<&AtomTable>,
        fuel: &mut usize,
        byte_fuel: &mut usize,
    ) -> Ordering {
        let Some(frame) = self.frames.last_mut() else {
            return Ordering::Equal;
        };
        let (a, b) = (frame.a, frame.b);
        let (x, y, exact) = match &mut frame.kind {
            CmpKind::Terms { exact } => {
                let exact = *exact;
                self.frames.pop();
                (a, b, exact)
            }
            CmpKind::List { exact } => {
                let exact = *exact;
                match (read_cons(WordSrc(src), a), read_cons(WordSrc(src), b)) {
                    (Some((head_a, tail_a)), Some((head_b, tail_b))) if a != b => {
                        frame.a = tail_a;
                        frame.b = tail_b;
                        (head_a, head_b, exact)
                    }
                    _ => {
                        self.frames.pop();
                        (a, b, exact)
                    }
                }
            }
            CmpKind::Fields {
                tag,
                next,
                end,
                exact,
            } => {
                let (at, exact) = (*next, *exact);
                let fields = (at < *end)
                    .then(|| {
                        Some((
                            *src.read_tail(a, *tag)?.get(at)?,
                            *src.read_tail(b, *tag)?.get(at)?,
                        ))
                    })
                    .flatten();
                *next += 1;
                let Some((x, y)) = fields else {
                    self.frames.pop();
                    return Ordering::Equal;
                };
                (x, y, exact)
            }
            CmpKind::Bits { next } => {
                let (Some(bits_a), Some(bits_b)) = (
                    extract_bitstring(WordSrc(src), a),
                    extract_bitstring(WordSrc(src), b),
                ) else {
                    return a.0.cmp(&b.0);
                };
                let at = *next;
                let common = bits_a.bit_len.min(bits_b.bit_len);
                if at >= common {
                    self.frames.pop();
                    return bits_a.bit_len.cmp(&bits_b.bit_len);
                }
                let bit_len = (common - at).min(cmp_slice_bits(*byte_fuel));
                *next += bit_len;
                *byte_fuel -= bit_len.div_ceil(8);
                return bits_a.slice(at, bit_len).cmp(&bits_b.slice(at, bit_len));
            }
            CmpKind::Map { next, exact } => {
                let (at, exact) = (*next, *exact);
                *next += 1;
                let [.., map_a, map_b] = self.maps.as_slice() else {
                    return Ordering::Equal;
                };
                let (pairs_a, pairs_b) = (&map_a.source.pairs, &map_b.source.pairs);
                let len = pairs_a.len() / 2;
                let is_key = at < len;
                let word = if is_key { 2 * at } else { 2 * (at - len) + 1 };
                let (Some(&x), Some(&y)) = (pairs_a.get(word), pairs_b.get(word)) else {
                    self.maps.truncate(self.maps.len() - 2);
                    self.frames.pop();
                    return Ordering::Equal;
                };
                (x, y, is_key || exact)
            }
            CmpKind::Sort { map } => {
                let sort = &mut self.maps[*map];
                if sort.comparing {
                    // The frames above ended without finding a difference.
                    sort.settle(Ordering::Equal);
                }
                match sort.step(src, fuel) {
                    SortStep::Working => return Ordering::Equal,
                    SortStep::Done => {
                        self.frames.pop();
                        return Ordering::Equal;
                    }
                    SortStep::Compare(x, y) => {
                        sort.comparing = true;
                        (x, y, true)
                    }
                }
            }
        };
        self.compare_heads(src, atoms, (x, y, exact), byte_fuel)
    }

    /// The order of `a` and `b` as far as their heads tell it. What is left to compare
    /// goes on the frame stack.
    fn compare_heads<S: RawWordSource + ?Sized>(
        &mut self,
        src: &S,
        atoms: Option<&AtomTable>,
        (a, b, exact): (RawWord, RawWord, bool),
        byte_fuel: &mut usize,
    ) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        let words = WordSrc(src);
        let rank = term_order_rank(words, a);
        let rank_b = term_order_rank(words, b);
        if rank != rank_b {
            return rank.cmp(&rank_b);
        }
        let atom_order = AtomOrder::from_table(atoms);
        let nodes = atoms.and_then(AtomTable::node_table);
        let raw_order = a.0.cmp(&b.0);
        match rank {
            0 => cmp_numbers(words, a, words, b, exact),
            1 => atom_order.cmp(a.as_atom().unwrap_or(0), b.as_atom().unwrap_or(0)),
            2 => cmp_references(words, a, words, b, nodes),
            3 => {
                let funs = atoms.and_then(AtomTable::fun_table);
                match cmp_closures_head(words, a, words, b, atom_order, funs) {
                    ClosureCmp::Done(ord) => ord,
                    ClosureCmp::PushEnv(env_a, env_b) => {
                        for (&x, &y) in env_a.iter().zip(env_b).rev() {
                            self.push(x, y, CmpKind::Terms { exact });
                        }
                        Ordering::Equal
                    }
                }
            }
            4 | 5 => cmp_port_or_pid(words, a, words, b, nodes),
            6 => {
                let arity = |w: RawWord| {
                    if w.0 == EMPTY_TUPLE_RAW {
                        return Some(0);
                    }
                    Some(RawWord::header_payload(
                        src.read_tail(w, TAG_TUPLE)?.first()?.0,
                    ))
                };
                let (Some(len), Some(len_b)) = (arity(a), arity(b)) else {
                    return raw_order;
                };
                if len == len_b {
                    let kind = CmpKind::Fields {
                        tag: TAG_TUPLE,
                        next: 1,
                        end: 1 + len,
                        exact,
                    };
                    self.push(a, b, kind);
                }
                len.cmp(&len_b)
            }
            7 => {
                let (Some(rec_a), Some(rec_b)) =
                    (src.read_tail(a, TAG_BOXED), src.read_tail(b, TAG_BOXED))
                else {
                    return raw_order;
                };
                let (Some(&[hdr_a, name_a, keys_a]), Some(&[hdr_b, name_b, keys_b])) =
                    (rec_a.first_chunk::<3>(), rec_b.first_chunk::<3>())
                else {
                    return raw_order;
                };
                let len = RawWord::header_payload(hdr_a.0);
                let keys = |w: RawWord| {
                    src.read_tail(w, TAG_TUPLE)
                        .and_then(|t| t.get(1..1 + len))
                        .unwrap_or_default()
                };
                let ord = atom_order
                    .cmp((name_a.0 >> 32) as u32, (name_b.0 >> 32) as u32)
                    .then_with(|| atom_order.cmp(name_a.0 as u32, name_b.0 as u32))
                    .then_with(|| {
                        RawWord::native_rec_is_exported(hdr_a.0)
                            .cmp(&RawWord::native_rec_is_exported(hdr_b.0))
                    })
                    .then_with(|| len.cmp(&RawWord::header_payload(hdr_b.0)))
                    .then_with(|| {
                        if keys_a == keys_b {
                            return Ordering::Equal;
                        }
                        keys(keys_a)
                            .iter()
                            .zip(keys(keys_b))
                            .map(|(x, y)| {
                                atom_order.cmp(x.as_atom().unwrap_or(0), y.as_atom().unwrap_or(0))
                            })
                            .find(|ord| ord.is_ne())
                            .unwrap_or(Ordering::Equal)
                    });
                if ord == Ordering::Equal {
                    let kind = CmpKind::Fields {
                        tag: TAG_BOXED,
                        next: 3,
                        end: 3 + len,
                        exact,
                    };
                    self.push(a, b, kind);
                }
                ord
            }
            8 => {
                let (Some(map_a), Some(map_b)) =
                    (MapPairsCursor::new(src, a), MapPairsCursor::new(src, b))
                else {
                    return raw_order;
                };
                let ord = map_a.size().cmp(&map_b.size());
                if ord == Ordering::Equal && map_a.size() > 0 {
                    self.push(a, b, CmpKind::Map { next: 0, exact });
                    self.push_sort(map_a);
                    self.push_sort(map_b);
                }
                ord
            }
            9 => Ordering::Equal,
            10 => {
                match (read_cons(words, a).is_some(), read_cons(words, b).is_some()) {
                    (true, true) => {
                        self.push(a, b, CmpKind::List { exact });
                        Ordering::Equal
                    }
                    (false, false) => raw_order,
                    // An unreadable cell orders below a readable one.
                    (readable_a, readable_b) => readable_a.cmp(&readable_b),
                }
            }
            11 => {
                let (Some(bits_a), Some(bits_b)) =
                    (extract_bitstring(words, a), extract_bitstring(words, b))
                else {
                    return raw_order;
                };
                let common = bits_a.bit_len.min(bits_b.bit_len);
                if common > cmp_slice_bits(*byte_fuel) {
                    self.push(a, b, CmpKind::Bits { next: 0 });
                    return Ordering::Equal;
                }
                *byte_fuel -= common.div_ceil(8);
                bits_a.cmp(&bits_b)
            }
            _ => {
                let head = |w: RawWord| {
                    let tail = src.read_tail(w, TAG_BOXED)?;
                    Some((tail.first()?.0, tail.get(1)?.0))
                };
                match (head(a), head(b)) {
                    (Some(head_a), Some(head_b)) => head_a.cmp(&head_b),
                    _ => raw_order,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use dreamvm_core_word::{ATOM_OK, SPACE_DETACHED, TAG_BOXED, TAG_TUPLE};

    use crate::ets_full::{DetachedRow, EtsBinVec, EtsColdVec, EtsWordVec, term_eq_exact_cross};
    use crate::origin_alloc::OriginAlloc;

    /// Builds a detached row holding `#{Key => Value}` whose key tuple sits at
    /// the same word coordinates in every row this helper produces
    /// (`[hdr, keys_tuple, value]`, keys tuple and key tuple after the value).
    fn row_with_tuple_key(key: (i64, i64), value: u32) -> DetachedRow {
        let mut words: EtsWordVec = Vec::new_in(OriginAlloc::new());
        words.push(RawWord::flatmap_header(1, 0));
        words.push(RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 4));
        words.push(RawWord::atom(value));
        words.push(RawWord::nil());
        words.push(RawWord::tuple_header(1));
        words.push(RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 6));
        words.push(RawWord::tuple_header(2));
        words.push(RawWord::small(key.0));
        words.push(RawWord::small(key.1));
        row(words)
    }

    #[test]
    fn detached_flatmaps_with_raw_equal_but_distinct_tuple_keys_differ() {
        // Both rows lay their key tuple out at the same slab words, so the key
        // words are raw-equal pointers into different sources. `=:=` must still
        // dereference each key through its own source.
        let a = row_with_tuple_key((1, 2), ATOM_OK);
        let b = row_with_tuple_key((3, 4), ATOM_OK);
        assert!(!term_eq_exact_cross(&a, a.root, &b, b.root, None));

        // Multi-key maps take the positional walk for the non-atom keys.
        let mixed = |key: (i64, i64)| {
            let mut words: EtsWordVec = Vec::new_in(OriginAlloc::new());
            words.push(RawWord::flatmap_header(2, 0));
            words.push(RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 5));
            words.push(RawWord::atom(ATOM_OK));
            words.push(RawWord::atom(ATOM_OK));
            words.push(RawWord::nil());
            words.push(RawWord::tuple_header(2));
            words.push(RawWord::small(1));
            words.push(RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 8));
            words.push(RawWord::tuple_header(2));
            words.push(RawWord::small(key.0));
            words.push(RawWord::small(key.1));
            row(words)
        };
        assert!(!term_eq_exact_cross(
            &mixed((2, 3)),
            mixed((2, 3)).root,
            &mixed((4, 5)),
            mixed((4, 5)).root,
            None
        ));

        // Identical content across distinct rows still compares equal.
        let same_a = row_with_tuple_key((1, 2), ATOM_OK);
        let same_b = row_with_tuple_key((1, 2), ATOM_OK);
        assert!(term_eq_exact_cross(
            &same_a,
            same_a.root,
            &same_b,
            same_b.root,
            None
        ));
    }

    #[test]
    fn detached_ordering_dereferences_tuple_keys_through_their_own_sources() {
        use crate::ets_full::CmpSrc;

        // Both rows lay their key tuples out at the same slab coordinates, so the key
        // words are raw-equal pointers into different sources. Total order must still
        // dereference each key through its own row: `#{(1, 2) => ok}` sorts below
        // `#{(3, 4) => ok}` by key, not equal by coordinate.
        let a = row_with_tuple_key((1, 2), ATOM_OK);
        let b = row_with_tuple_key((3, 4), ATOM_OK);
        assert_eq!(
            beam_cmp_cross(CmpSrc(&a), a.root, CmpSrc(&b), b.root, true, None, None),
            Ordering::Less
        );
        assert_eq!(
            beam_cmp_cross(CmpSrc(&b), b.root, CmpSrc(&a), a.root, true, None, None),
            Ordering::Greater
        );

        // Identical content in distinct rows still orders Equal.
        let same = row_with_tuple_key((1, 2), ATOM_OK);
        assert_eq!(
            beam_cmp_cross(
                CmpSrc(&a),
                a.root,
                CmpSrc(&same),
                same.root,
                true,
                None,
                None
            ),
            Ordering::Equal
        );
    }

    #[test]
    fn ordering_of_unreadable_cons_cells_terminates_on_the_raw_fallback() {
        use dreamvm_core_word::{SPACE_YOUNG, TAG_CONS};

        use crate::region::RegionOwner;

        let mut owner = RegionOwner::with_capacity(8, 0);
        owner
            .with_heap_mut(|heap| {
                // Two readable cons cells whose tails are cons-tagged words pointing past
                // the initialized prefix: not producible from validated bytecode, but the
                // order walk must terminate on them the way the equality walk does.
                let cell_a = heap.young_top;
                let cell_b = cell_a + 2;
                heap.young[cell_a] = RawWord::small(1);
                heap.young[cell_a + 1] = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_b + 2);
                heap.young[cell_b] = RawWord::small(1);
                heap.young[cell_b + 1] = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_b + 3);
                heap.young_top = cell_b + 2;
                let list_a = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_a);
                let list_b = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_b);
                assert_eq!(
                    beam_cmp_in_heap(heap, None, list_a, list_b, false),
                    Ordering::Less
                );
                assert!(!beam_eq_exact_in_heap(heap, None, list_a, list_b));

                // The unreadable pair alone also ranks on the raw fallback.
                let dangle_a = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_b + 2);
                let dangle_b = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_b + 3);
                assert_eq!(
                    beam_cmp_in_heap(heap, None, dangle_a, dangle_b, false),
                    Ordering::Less
                );
            })
            .unwrap();

        // Equal unreadable coordinates across two slabs must not decide the whole
        // comparison: `{dangling, 1}` still orders below `{dangling, 2}` through the
        // tuple sibling the work stack holds while the spine pair compares equal.
        use crate::ets_full::CmpSrc;

        let row_with_dangling_pair = |value: i64| {
            let mut words: EtsWordVec = Vec::new_in(OriginAlloc::new());
            words.push(RawWord::tuple_header(2));
            words.push(RawWord::direct(TAG_CONS, SPACE_DETACHED, 2));
            words.push(RawWord::small(value));
            let bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
            let cold: EtsColdVec = Vec::new_in(OriginAlloc::new());
            DetachedRow::from_parts(
                words,
                bins,
                cold,
                RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
            )
        };
        let da = row_with_dangling_pair(1);
        let db = row_with_dangling_pair(2);
        assert_eq!(
            beam_cmp_cross(CmpSrc(&da), da.root, CmpSrc(&db), db.root, true, None, None),
            Ordering::Less
        );
        assert_eq!(
            beam_cmp_cross(CmpSrc(&db), db.root, CmpSrc(&da), da.root, true, None, None),
            Ordering::Greater
        );
        let dsame = row_with_dangling_pair(1);
        assert_eq!(
            beam_cmp_cross(
                CmpSrc(&da),
                da.root,
                CmpSrc(&dsame),
                dsame.root,
                true,
                None,
                None
            ),
            Ordering::Equal
        );
    }

    #[test]
    fn the_cooperative_order_puts_unreadable_cons_cells_first() {
        use dreamvm_core_word::{SPACE_YOUNG, TAG_CONS};

        use crate::region::RegionOwner;

        let mut owner = RegionOwner::with_capacity(16, 0);
        owner
            .with_heap_mut(|heap| {
                let cell = heap.alloc_cons(RawWord::small(2), RawWord::nil());
                // Past the initialized words, so its raw word is above `cell`.
                let dangling = RawWord::direct(TAG_CONS, SPACE_YOUNG, 14);
                let dangling_next = RawWord::direct(TAG_CONS, SPACE_YOUNG, 15);
                assert!(dangling.0 > cell.0);
                let [readable, unreadable, unreadable_next] = [cell, dangling, dangling_next]
                    .map(|tail| heap.alloc_cons(RawWord::small(1), tail));
                for (a, b, want) in [
                    (dangling, cell, Ordering::Less),
                    (cell, dangling, Ordering::Greater),
                    (dangling, dangling_next, Ordering::Less),
                    // After an equal first element.
                    (unreadable, readable, Ordering::Less),
                    (readable, unreadable, Ordering::Greater),
                    (unreadable_next, unreadable, Ordering::Greater),
                ] {
                    assert_eq!(beam_cmp_in_source(&*heap, None, a, b, true), want);
                    let mut cursor = BeamCmpCursor::default();
                    cursor.start_cmp(a, b, true);
                    let got = cursor.step(&*heap, None, &mut 10, &mut 10);
                    assert_eq!(got, Some(want), "{a:?} {b:?}");
                }
            })
            .unwrap();
    }

    #[test]
    fn wire_and_native_funs_order_transitively_by_kind() {
        use crate::region::RegionOwner;
        use dreamvm_core_word::{
            CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_WIRE_FUN, FunIdentity, FunIdentityTable,
            FunLambda,
        };
        use std::sync::Arc;

        let mut owner = RegionOwner::with_capacity(256, 0);
        let atoms = AtomTable::new();
        let mod_atom = atoms.intern("b95_fun_mod");
        let funs = Arc::new(FunIdentityTable::default());
        funs.record(
            1,
            FunIdentity {
                module_atom: mod_atom,
                uniq: [7; 16],
                lambdas: Box::new([FunLambda {
                    index: 0,
                    old_uniq: 10,
                    arity: 0,
                }]),
            },
        );
        atoms.attach_fun_table(funs);

        owner
            .with_heap_mut(|heap| {
                // Two wire funs of the same module and index, ordered by `old_uniq`:
                // `[hdr, (index << 32) | module, (arity << 32) | old_index, old_uniq,
                //       uniq, creator, free variables...]`.
                // Captures are chosen (`list` on w1, `number` on w2, `ref` on native)
                // so `w2_cap < native_cap < w1_cap` would close `w1 < w2 < native < w1`
                // if native funs were not partitioned ahead of BEAM/wire funs.
                let list_cap = heap.alloc_cons(RawWord::small(1), RawWord::nil());
                let w1 = heap.alloc_closure(
                    CLOSURE_FLAG_WIRE_FUN,
                    u64::from(mod_atom),
                    &[
                        RawWord::small(0),
                        RawWord::small(1),
                        RawWord::nil(),
                        RawWord::nil(),
                        list_cap,
                    ],
                );
                let w2 = heap.alloc_closure(
                    CLOSURE_FLAG_WIRE_FUN,
                    u64::from(mod_atom),
                    &[
                        RawWord::small(0),
                        RawWord::small(2),
                        RawWord::nil(),
                        RawWord::nil(),
                        RawWord::small(1),
                    ],
                );
                let reference = heap.alloc_local_ref(99);
                let native = heap.alloc_closure(
                    CLOSURE_FLAG_NATIVE_FUN,
                    u64::from(mod_atom) << 32,
                    &[reference],
                );
                assert_eq!(beam_cmp_in_heap(heap, None, w1, w2, true), Ordering::Less);
                assert_eq!(
                    beam_cmp_in_heap(heap, None, w2, native, true),
                    Ordering::Greater
                );
                assert_eq!(
                    beam_cmp_in_heap(heap, None, native, w1, true),
                    Ordering::Less
                );
                assert_eq!(
                    beam_cmp_in_heap(heap, None, native, w2, true),
                    Ordering::Less
                );
                assert!(!beam_eq_exact_in_heap(heap, None, native, w1));

                // Partial fun-table coverage: generation 1 is recorded (`resolved`),
                // generation 2 is absent (`unresolved`). Native < unresolved < resolved.
                let resolved = heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, 1, &[]);
                let unresolved = heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, 2, &[]);
                assert_eq!(
                    beam_cmp_in_heap(heap, Some(&atoms), native, unresolved, true),
                    Ordering::Less
                );
                assert_eq!(
                    beam_cmp_in_heap(heap, Some(&atoms), unresolved, resolved, true),
                    Ordering::Less
                );
                assert_eq!(
                    beam_cmp_in_heap(heap, Some(&atoms), native, resolved, true),
                    Ordering::Less
                );
                assert_eq!(
                    beam_cmp_in_heap(heap, Some(&atoms), resolved, native, true),
                    Ordering::Greater
                );
            })
            .unwrap();
    }

    fn row(words: EtsWordVec) -> DetachedRow {
        let bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
        let cold: EtsColdVec = Vec::new_in(OriginAlloc::new());
        DetachedRow::from_parts(
            words,
            bins,
            cold,
            RawWord::direct(TAG_BOXED, SPACE_DETACHED, 0),
        )
    }

    /// Appends a pseudo-random term to `out` as ETF.
    fn random_term(next: &mut impl FnMut(u32) -> u32, depth: u32, out: &mut Vec<u8>) {
        match next(if depth == 0 { 7 } else { 14 }) {
            0 | 1 => out.extend([97, next(4) as u8]),
            2 => {
                out.push(70);
                out.extend(f64::to_be_bytes([0.0, -0.0, 1.0, 2.5][next(4) as usize]));
            }
            3 => {
                out.extend([110, 9, next(2) as u8]);
                out.extend([next(2) as u8, 0, 0, 0, 0, 0, 0, 0, 1]);
            }
            4 => out.extend([119, 1, b'a' + next(4) as u8]),
            5 => {
                // Long enough for several slices, differing late or only in length.
                let len = [0, 3, 9_000, 9_001][next(4) as usize];
                let mut bytes = vec![7u8; len as usize];
                if let Some(last) = bytes.last_mut() {
                    *last = next(2) as u8;
                }
                out.push(109);
                out.extend(u32::to_be_bytes(len));
                out.extend(bytes);
            }
            6 => {
                out.extend([77, 0, 0, 0, 2, 1 + next(7) as u8]);
                out.extend([next(2) as u8, 0xFF]);
            }
            7 | 8 => {
                let arity = next(4);
                out.extend([104, arity as u8]);
                (0..arity).for_each(|_| random_term(next, depth - 1, out));
            }
            9..=11 => {
                let len = 1 + next(3);
                out.push(108);
                out.extend(len.to_be_bytes());
                (0..len).for_each(|_| random_term(next, depth - 1, out));
                if next(4) == 0 {
                    random_term(next, depth - 1, out);
                } else {
                    out.push(106);
                }
            }
            _ => {
                // Small maps, and large ones that differ in one value.
                let len = [0, 1, 2, 3, 40][next(5) as usize];
                out.push(116);
                out.extend(u32::to_be_bytes(len));
                let odd = next(len.max(1));
                for i in 0..len {
                    out.extend([104, 2, 97, i as u8]);
                    if len == 40 {
                        out.extend([106, 97, u8::from(i == odd)]);
                    } else {
                        random_term(next, depth - 1, out);
                        random_term(next, depth - 1, out);
                    }
                }
            }
        }
    }

    #[test]
    fn the_cooperative_order_is_the_direct_order_however_it_is_sliced() {
        use crate::etf_wire::{EtfDecodeOpts, VmIdentity, decode_etf_v131_to_detached_into};

        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ((state >> 33) % u64::from(below)) as u32
        };
        let mut slab = crate::etf_wire::DetachedEtfSlab::new();
        let terms: Vec<RawWord> = (0..260)
            .map(|_| {
                let mut bytes = vec![131];
                random_term(&mut next, 3, &mut bytes);
                let opts = EtfDecodeOpts::default();
                decode_etf_v131_to_detached_into(
                    &bytes, &mut slab, &atoms, &nodes, &local_id, None, opts,
                )
                .expect("well-formed term")
                .root
            })
            .collect();
        let read = slab.as_turn_read();
        let mut cursor = BeamCmpCursor::default();
        let mut pauses = 0usize;
        for &a in &terms {
            for &b in &terms {
                for exact in [false, true] {
                    let want = beam_cmp_in_source(&read, Some(&atoms), a, b, exact);
                    cursor.start_cmp(a, b, exact);
                    let got = loop {
                        let (mut fuel, mut byte_fuel) = (3, 2_500);
                        let ord = cursor.step(&read, Some(&atoms), &mut fuel, &mut byte_fuel);
                        if let Some(ord) = ord {
                            break ord;
                        }
                        assert!(fuel == 0 || byte_fuel == 0);
                        pauses += 1;
                    };
                    assert_eq!(got, want, "{a:?} {b:?} exact={exact}");
                }
            }
        }
        assert!(pauses > 1_000, "{pauses}");
    }
}
