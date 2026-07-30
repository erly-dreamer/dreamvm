//! Erlang standard term ordering for [`Term`].
//!
//! [`compare_terms`] implements the total order that `erlang:'<'/2`,
//! `lists:sort/1`, and `ordered_set` ETS / Mnesia tables use. It is the
//! canonical comparator for the workspace: callers that need
//! Erlang-order sorting (`erly-io-lib`'s `~k` map printing --- `~K`,
//! the custom-ordering-fun form, is out of scope there and is not
//! backed by this comparator; `erly-mnesia`'s `ordered_set` key
//! order) call it rather than re-deriving the rules.
//!
//! # Why a free function and not `impl Ord`
//!
//! [`Term`] carries an `f64` (via [`crate::EtfFloat`]), and committing
//! `Term: Ord` is a pre-1.0 public-API decision (ADR 0007) that belongs
//! to the 1.0 review, not here. A free function gives callers the
//! Erlang order without freezing a blanket `Ord` impl whose semantics
//! (NaN, int/float equality) would be surprising for a general `Ord`.
//!
//! # Cross-type order
//!
//! Ascending (smallest first), per the Erlang Reference Manual "Term
//! Comparisons" and OTP `erts/emulator/beam/erl_term.h`'s `*_DEF`
//! constants (cross-type order is by *descending* `_DEF` value, applied
//! via `j = b_tag - a_tag` in `erts_cmp_compound`,
//! `erts/emulator/beam/utils.c`):
//!
//! ```text
//! number < atom < reference < fun < port < pid
//!        < tuple < record < map < nil < list < bitstring
//! ```
//!
//! The `record` slot (between `tuple` and `map`) is the OTP-29
//! `RECORD_EXT` native record (`RECORD_DEF = 0x04`, between
//! `TUPLE_DEF = 0x05` and `MAP_DEF = 0x03`).
//!
//! # Within-type rules
//!
//! - **Numbers** compare by value across integer and float types
//!   (`1 < 2.0 < 3`). In *standard* order (the top-level order this
//!   function computes) an integer and a float of equal numeric value
//!   compare [`Equal`](Ordering::Equal): OTP's `erts_float_comp`
//!   returns 0 for them when the comparison is non-exact
//!   (`utils.c` `FLOAT_SMALL`/`SMALL_FLOAT`/`BIG_FLOAT`/`FLOAT_BIG`
//!   branches take the non-`exact` path). Bignums compare by value.
//! - **Atoms** compare by Unicode code-point order of the name
//!   (`erly_symbols::Atom` derives `Ord` over its `Arc<str>`, whose
//!   ordering is UTF-8 byte order == code-point order).
//! - **Tuples** compare by arity first, then element-by-element.
//! - **Lists** compare element-by-element (head then tail); a shorter
//!   proper list that is a prefix is less (its `nil` tail sorts before
//!   the longer list's next cons). Improper lists compare the tail term
//!   once the elements are exhausted.
//! - **Maps** compare by size first, then by keys in term order, then
//!   by the corresponding values. Map *keys* are compared in *exact*
//!   mode (where an integer key and a float key of equal value are
//!   distinct, integer ordered first); *values* inherit the ambient
//!   (standard) mode. See the exact-mode note below.
//! - **Bitstrings** (binaries and bit-shaped binaries) compare
//!   bit-by-bit, then by total bit length.
//!
//! # Exact mode (map keys)
//!
//! When comparing two maps, OTP compares their keys with an internal
//! `exact` flag set (`utils.c`, the flatmap `FLATMAP_*`/`SWITCH_EXACT_OFF_OP`
//! machinery): keys are compared exactly, values with the ambient flag.
//! In exact mode an integer and a float *never* compare equal -- an
//! integer always sorts before a float regardless of value
//! (`utils.c`'s `exact_fall_through: j = b_tag - a_tag`, and
//! `SMALL_DEF`/`BIG_DEF` > `FLOAT_DEF`). Every other type's ordering is
//! identical in the two modes, so `exact` only changes integer-vs-float
//! comparisons. The flag threads through the whole recursion because a
//! map key can be a compound term containing numbers.
//!
//! # Not oracle-verified (runtime-state / non-source-expressible)
//!
//! Pids, ports, references, funs (`Export` / `NewFun`), and native
//! records cannot be written as stable Erlang source, so the
//! differential oracle (`tests/order_oracle.rs`) cannot cover their
//! ordering -- mirroring the exclusion the ETF encode oracle already
//! makes. Their ordering here is implemented structurally from the OTP
//! `utils.c` field order and is a genuine total order, but it is
//! exercised only by the in-crate unit tests, not against a live BEAM:
//!
//! - **Pid / Port** use `erly_symbols`' derived `Ord` (node atom, then
//!   the numeric id fields). OTP's runtime pid/port order additionally
//!   folds in node creation in ways that depend on distribution state;
//!   the structural order here is stable and total but is not claimed
//!   to be byte-identical to a specific running node.
//! - **Reference** compares node, then creation, then the id words.
//! - **Fun**: external funs (`Export`) compare by module, function,
//!   arity; local funs (`NewFun`) by module, index, `old_uniq`, then
//!   free-variable count and the free variables; an external fun sorts
//!   greater than a local one (`utils.c`:
//!   "External funs compare greater than local ones").
//! - **Native record** compares module, name, `is_exported`
//!   (`false < true`), field arity, then field keys, then field values
//!   (`utils.c` `RECORD` branch).

use core::cmp::Ordering;

use crate::term::{BigInt, Export, NativeRecord, NewFun, Sign, Term};

/// Compare two [`Term`]s in Erlang standard term order.
///
/// This is the order used by `erlang:'<'/2`, `lists:sort/1`, and
/// `ordered_set` tables. It is a total order over every [`Term`]
/// variant: it never panics and returns [`Ordering::Equal`] exactly
/// when the two terms occupy the same position in the standard order
/// (which, for numbers, means equal *value* -- an integer and a float
/// of equal value compare `Equal` even though they are not `=:=`).
///
/// # Examples
///
/// ```
/// use core::cmp::Ordering;
/// use erly_etf::{compare_terms, EtfFloat, Term};
/// use erly_symbols::Atom;
///
/// // number < atom (cross-type order)
/// assert_eq!(
///     compare_terms(&Term::SmallInteger(1), &Term::Atom(Atom::known("a"))),
///     Ordering::Less
/// );
///
/// // integer and float of equal value compare Equal in standard order
/// let one_i = Term::SmallInteger(1);
/// let one_f = Term::Float(EtfFloat::try_from(1.0).unwrap());
/// assert_eq!(compare_terms(&one_i, &one_f), Ordering::Equal);
///
/// // 1 < 2.0 < 3 across integer/float types
/// let two_f = Term::Float(EtfFloat::try_from(2.0).unwrap());
/// assert_eq!(compare_terms(&one_i, &two_f), Ordering::Less);
/// assert_eq!(compare_terms(&two_f, &Term::SmallInteger(3)), Ordering::Less);
/// ```
///
/// # Limitation: atom-keyed map ordering
///
/// Map keys here are compared in standard term order, so atom keys sort
/// by their *name* (Unicode code-point order). A live BEAM node orders
/// the keys of a *flatmap* (a small map, `map_size =< 32`) by the atom
/// *table index* --- a runtime-assigned value that is not recoverable
/// from the term alone. For a map whose atom keys' index order differs
/// from their name order, this comparator therefore disagrees with a
/// running node on the internal key order (and hence on the pairwise
/// comparison of two such maps). Name order is the only stable,
/// reproducible choice for a table-less, data-model comparator, so it
/// is deliberate --- but it is exactly the corner the differential
/// oracle (`tests/order_oracle.rs`) cannot cover, because the atom
/// index is not expressible in Erlang source. Callers that need
/// byte-identical agreement with a specific node on atom-keyed-map
/// order cannot get it from a term-only comparator.
pub fn compare_terms(a: &Term, b: &Term) -> Ordering {
    cmp(a, b, false)
}

/// Cross-type rank: ascending Erlang standard order. Terms of different
/// rank order by rank; terms of equal rank fall to the within-type
/// rules.
fn type_rank(t: &Term) -> u8 {
    match t {
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) | Term::Float(_) => 0,
        Term::Atom(_) => 1,
        Term::Reference(_) => 2,
        Term::Export(_) | Term::NewFun(_) => 3,
        Term::Port(_) => 4,
        Term::Pid(_) => 5,
        Term::Tuple(_) => 6,
        Term::NativeRecord(_) => 7,
        Term::Map(_) => 8,
        Term::Nil => 9,
        Term::List { .. } => 10,
        Term::Binary(_) | Term::BitBinary(_) => 11,
    }
}

/// The full recursive comparator. `exact` selects OTP's exact number
/// ordering (used for map keys); see the module docs.
fn cmp(a: &Term, b: &Term, exact: bool) -> Ordering {
    let ra = type_rank(a);
    let rb = type_rank(b);
    if ra != rb {
        return ra.cmp(&rb);
    }

    match (a, b) {
        // Numbers (rank 0): any pair of integer/float variants.
        _ if ra == 0 => cmp_numbers(a, b, exact),

        (Term::Atom(x), Term::Atom(y)) => x.cmp(y),

        (Term::Reference(x), Term::Reference(y)) => x
            .node()
            .cmp(y.node())
            .then_with(|| x.creation().cmp(&y.creation()))
            .then_with(|| x.ids().cmp(y.ids())),

        // Funs (rank 3): Export and/or NewFun.
        _ if ra == 3 => cmp_fun(a, b, exact),

        (Term::Port(x), Term::Port(y)) => x.cmp(y),
        (Term::Pid(x), Term::Pid(y)) => x.cmp(y),

        (Term::Tuple(x), Term::Tuple(y)) => {
            x.len().cmp(&y.len()).then_with(|| cmp_elems(x, y, exact))
        }

        (Term::NativeRecord(x), Term::NativeRecord(y)) => cmp_record(x, y, exact),

        (Term::Map(x), Term::Map(y)) => cmp_map(x, y, exact),

        (Term::Nil, Term::Nil) => Ordering::Equal,

        (Term::List { .. }, Term::List { .. }) => cmp_list(a, b, exact),

        // Bitstrings (rank 11): Binary and/or BitBinary.
        _ if ra == 11 => cmp_bitstring(a, b),

        // Every same-rank case is enumerated above.
        _ => unreachable!("same-rank terms not covered: {ra}"),
    }
}

/// Element-by-element comparison of two slices, then by length.
fn cmp_elems(a: &[Term], b: &[Term], exact: bool) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let c = cmp(x, y, exact);
        if c != Ordering::Equal {
            return c;
        }
    }
    a.len().cmp(&b.len())
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

fn float_value(t: &Term) -> Option<f64> {
    match t {
        Term::Float(f) => Some(f.value()),
        _ => None,
    }
}

fn cmp_numbers(a: &Term, b: &Term, exact: bool) -> Ordering {
    match (float_value(a), float_value(b)) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        (None, None) => {
            let (an, am) = int_sign_mag(a);
            let (bn, bm) = int_sign_mag(b);
            cmp_int_int(an, am.as_slice(), bn, bm.as_slice())
        }
        (None, Some(y)) => {
            if exact {
                // Exact mode: an integer always sorts before a float.
                Ordering::Less
            } else {
                let (an, am) = int_sign_mag(a);
                cmp_int_float(an, am.as_slice(), y)
            }
        }
        (Some(x), None) => {
            if exact {
                Ordering::Greater
            } else {
                let (bn, bm) = int_sign_mag(b);
                cmp_int_float(bn, bm.as_slice(), x).reverse()
            }
        }
    }
}

enum IntegerMagnitude<'a> {
    Inline([u8; 8]),
    Borrowed(&'a [u8]),
}

impl IntegerMagnitude<'_> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline(bytes) => trim(bytes),
            Self::Borrowed(bytes) => trim(bytes),
        }
    }
}

/// Normalize an integer-valued term to `(negative, little-endian
/// magnitude)`. The magnitude has no high-order zero bytes; a zero
/// value is `(false, [])`.
fn int_sign_mag(t: &Term) -> (bool, IntegerMagnitude<'_>) {
    let (negative, magnitude) = match t {
        Term::SmallInteger(v) => {
            let mut bytes = [0_u8; 8];
            bytes[0] = *v;
            (false, IntegerMagnitude::Inline(bytes))
        }
        Term::Integer(v) => (
            *v < 0,
            IntegerMagnitude::Inline((*v as i64).unsigned_abs().to_le_bytes()),
        ),
        Term::BigInt(BigInt { sign, digits }) => (
            matches!(sign, Sign::Negative),
            IntegerMagnitude::Borrowed(digits),
        ),
        _ => unreachable!("int_sign_mag on non-integer term"),
    };
    if magnitude.as_slice().is_empty() {
        (false, magnitude)
    } else {
        (negative, magnitude)
    }
}

fn cmp_int_int(an: bool, am: &[u8], bn: bool, bm: &[u8]) -> Ordering {
    match (an, bn) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => cmp_mag(am, bm),
        (true, true) => cmp_mag(am, bm).reverse(),
    }
}

/// Compare two little-endian magnitudes by value. Tolerates
/// non-normalized inputs (trims high-order zeros first).
fn cmp_mag(a: &[u8], b: &[u8]) -> Ordering {
    let a = trim(a);
    let b = trim(b);
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn trim(mut m: &[u8]) -> &[u8] {
    while let Some((&0, rest)) = m.split_last() {
        m = rest;
    }
    m
}

/// Compare an integer (sign + little-endian magnitude) to a finite
/// float, exactly (no precision loss for large magnitudes).
fn cmp_int_float(int_neg: bool, int_mag: &[u8], f: f64) -> Ordering {
    if f == 0.0 {
        return if int_mag.is_empty() {
            Ordering::Equal
        } else if int_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if int_mag.is_empty() {
        // Integer is zero, float is non-zero.
        return if f > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    let (fneg, mant, exp) = decompose_f64(f);
    if int_neg != fneg {
        return if int_neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    // Same sign: compare magnitudes |int| vs mant * 2^exp exactly by
    // shifting both to a common integer scale.
    //   |int| * 2^s  vs  mant * 2^t,  where s = max(0,-exp), t = max(0,exp).
    let s = if exp < 0 { (-exp) as u32 } else { 0 };
    let t = if exp >= 0 { exp as u32 } else { 0 };
    let mantissa = mant.to_le_bytes();
    let mc = cmp_shifted_mag(int_mag, s, &mantissa, t);
    if int_neg { mc.reverse() } else { mc }
}

/// Decompose a finite, non-zero `f64` into `(negative, mantissa, exp)`
/// such that the value equals `(-1)^negative * mantissa * 2^exp`, with
/// `mantissa` an exact integer.
fn decompose_f64(f: f64) -> (bool, u64, i32) {
    let bits = f.to_bits();
    let neg = (bits >> 63) & 1 == 1;
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    if raw_exp == 0 {
        // Subnormal: value = frac * 2^(-1074).
        (neg, frac, -1074)
    } else {
        // Normal: value = (2^52 + frac) * 2^(raw_exp - 1075).
        (neg, frac | (1 << 52), raw_exp - 1075)
    }
}

/// Compare two little-endian magnitudes after independently multiplying them
/// by powers of two. Shifted bytes are projected directly from the input
/// slices so mixed integer/float comparison does not allocate normalization
/// buffers.
fn cmp_shifted_mag(a: &[u8], a_shift: u32, b: &[u8], b_shift: u32) -> Ordering {
    let a = trim(a);
    let b = trim(b);
    let a_bits = magnitude_bit_len(a) + a_shift as usize;
    let b_bits = magnitude_bit_len(b) + b_shift as usize;
    let bit_len_order = a_bits.cmp(&b_bits);
    if bit_len_order != Ordering::Equal {
        return bit_len_order;
    }

    let byte_len = a_bits.div_ceil(8);
    for index in (0..byte_len).rev() {
        let order = shifted_magnitude_byte(a, a_shift, index)
            .cmp(&shifted_magnitude_byte(b, b_shift, index));
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

fn magnitude_bit_len(mag: &[u8]) -> usize {
    let mag = trim(mag);
    if mag.is_empty() {
        return 0;
    }
    let high = *mag.last().expect("non-empty after trim");
    (mag.len() - 1) * 8 + (8 - high.leading_zeros() as usize)
}

fn shifted_magnitude_byte(mag: &[u8], shift: u32, index: usize) -> u8 {
    let byte_shift = (shift / 8) as usize;
    if index < byte_shift {
        return 0;
    }
    let bit_shift = shift % 8;
    let source = index - byte_shift;
    let low = mag.get(source).copied().unwrap_or(0) << bit_shift;
    let carry = if bit_shift == 0 || source == 0 {
        0
    } else {
        mag.get(source - 1).copied().unwrap_or(0) >> (8 - bit_shift)
    };
    low | carry
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

struct ListCursor<'a> {
    elements: &'a [Term],
    index: usize,
    tail: &'a Term,
}

impl<'a> ListCursor<'a> {
    fn new(term: &'a Term) -> Self {
        let Term::List { elements, tail } = term else {
            unreachable!("ListCursor requires a list term");
        };
        Self {
            elements,
            index: 0,
            tail,
        }
    }

    /// Advance through list-valued tails after the current compact segment is
    /// exhausted. ETF represents each segment as a vector, but its tail can
    /// itself be another list term.
    fn normalize(&mut self) {
        while self.index == self.elements.len() {
            let Term::List { elements, tail } = self.tail else {
                break;
            };
            self.elements = elements;
            self.index = 0;
            self.tail = tail;
        }
    }

    fn head(&self) -> Option<&'a Term> {
        self.elements.get(self.index)
    }

    fn advance(&mut self) {
        self.index += 1;
    }
}

fn cmp_list(a: &Term, b: &Term, exact: bool) -> Ordering {
    let mut a = ListCursor::new(a);
    let mut b = ListCursor::new(b);
    loop {
        a.normalize();
        b.normalize();
        match (a.head(), b.head()) {
            (Some(a_head), Some(b_head)) => {
                let c = cmp(a_head, b_head, exact);
                if c != Ordering::Equal {
                    return c;
                }
                a.advance();
                b.advance();
            }
            (None, None) => return cmp(a.tail, b.tail, exact),
            // `normalize` consumed every list-valued tail, so the exhausted
            // side is a non-list tail while the other side remains a cons.
            // Their cross-type rank decides the order without reconstructing
            // and deep-cloning the remaining list suffix.
            (None, Some(_)) => return type_rank(a.tail).cmp(&10),
            (Some(_), None) => return 10.cmp(&type_rank(b.tail)),
        }
    }
}

// ---------------------------------------------------------------------------
// Maps
// ---------------------------------------------------------------------------

const FLATMAP_LIMIT: usize = 32;

fn cmp_map(a: &[(Term, Term)], b: &[(Term, Term)], exact: bool) -> Ordering {
    match a.len().cmp(&b.len()) {
        Ordering::Equal => {}
        other => return other,
    }
    if a.is_empty() {
        return Ordering::Equal;
    }

    if a.len() <= FLATMAP_LIMIT {
        let mut ai = [0; FLATMAP_LIMIT];
        let mut bi = [0; FLATMAP_LIMIT];
        for (index, slot) in ai[..a.len()].iter_mut().enumerate() {
            *slot = index;
        }
        for (index, slot) in bi[..b.len()].iter_mut().enumerate() {
            *slot = index;
        }
        return cmp_map_in_key_order(a, b, &mut ai[..a.len()], &mut bi[..b.len()], exact);
    }

    let mut indices = Vec::with_capacity(a.len().saturating_mul(2));
    indices.extend(0..a.len());
    indices.extend(0..b.len());
    let (ai, bi) = indices.split_at_mut(a.len());
    cmp_map_in_key_order(a, b, ai, bi, exact)
}

fn cmp_map_in_key_order(
    a: &[(Term, Term)],
    b: &[(Term, Term)],
    ai: &mut [usize],
    bi: &mut [usize],
    exact: bool,
) -> Ordering {
    // Keys are compared in exact order; sort each map's pairs by key
    // into that order first. Map keys are unique (the decoder rejects
    // duplicates), so the sort is unambiguous.
    ai.sort_unstable_by(|&p, &q| cmp(&a[p].0, &a[q].0, true));
    bi.sort_unstable_by(|&p, &q| cmp(&b[p].0, &b[q].0, true));

    // Keys first (exact), then values (ambient mode) -- matching OTP's
    // two-phase flatmap comparison.
    for (&pa, &pb) in ai.iter().zip(bi.iter()) {
        let c = cmp(&a[pa].0, &b[pb].0, true);
        if c != Ordering::Equal {
            return c;
        }
    }
    for (&pa, &pb) in ai.iter().zip(bi.iter()) {
        let c = cmp(&a[pa].1, &b[pb].1, exact);
        if c != Ordering::Equal {
            return c;
        }
    }
    Ordering::Equal
}

// ---------------------------------------------------------------------------
// Bitstrings
// ---------------------------------------------------------------------------

/// A bitstring's bytes and its total significant bit length.
fn bitstring_bits(t: &Term) -> (&[u8], usize) {
    match t {
        Term::Binary(b) => (b, b.len() * 8),
        Term::BitBinary(bb) => {
            let bytes = bb.bytes();
            let bits = if bytes.is_empty() {
                0
            } else {
                (bytes.len() - 1) * 8 + bb.bits_in_last_byte() as usize
            };
            (bytes, bits)
        }
        _ => unreachable!("bitstring_bits on non-bitstring term"),
    }
}

fn cmp_bitstring(a: &Term, b: &Term) -> Ordering {
    let (ab, abits) = bitstring_bits(a);
    let (bb, bbits) = bitstring_bits(b);
    let common = abits.min(bbits);
    let full_bytes = common / 8;

    // Fast path: compare the fully-shared whole bytes lexicographically.
    let c = ab[..full_bytes].cmp(&bb[..full_bytes]);
    if c != Ordering::Equal {
        return c;
    }

    // Compare the remaining shared bits in the next byte, MSB-first
    // (BIT_BINARY_EXT carries significant bits in the high positions).
    let rem = common % 8;
    if rem > 0 {
        let abyte = ab.get(full_bytes).copied().unwrap_or(0);
        let bbyte = bb.get(full_bytes).copied().unwrap_or(0);
        for k in 0..rem {
            let mask = 1u8 << (7 - k);
            let abit = abyte & mask;
            let bbit = bbyte & mask;
            if abit != bbit {
                return if abit == 0 {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
        }
    }

    // All shared bits equal: the shorter bitstring is less.
    abits.cmp(&bbits)
}

// ---------------------------------------------------------------------------
// Funs and native records (structural; not oracle-verified)
// ---------------------------------------------------------------------------

fn cmp_fun(a: &Term, b: &Term, exact: bool) -> Ordering {
    match (a, b) {
        (Term::Export(x), Term::Export(y)) => cmp_export(x, y),
        (Term::NewFun(x), Term::NewFun(y)) => cmp_newfun(x, y, exact),
        // External funs (Export) compare greater than local ones (NewFun).
        (Term::Export(_), Term::NewFun(_)) => Ordering::Greater,
        (Term::NewFun(_), Term::Export(_)) => Ordering::Less,
        _ => unreachable!("cmp_fun on non-fun terms"),
    }
}

fn cmp_export(x: &Export, y: &Export) -> Ordering {
    x.module
        .cmp(&y.module)
        .then_with(|| x.function.cmp(&y.function))
        .then_with(|| x.arity.cmp(&y.arity))
}

fn cmp_newfun(x: &NewFun, y: &NewFun, exact: bool) -> Ordering {
    x.module
        .cmp(&y.module)
        .then_with(|| x.index.cmp(&y.index))
        .then_with(|| x.old_uniq.cmp(&y.old_uniq))
        .then_with(|| x.free_vars.len().cmp(&y.free_vars.len()))
        .then_with(|| cmp_elems(&x.free_vars, &y.free_vars, exact))
}

fn cmp_record(x: &NativeRecord, y: &NativeRecord, exact: bool) -> Ordering {
    x.module
        .cmp(&y.module)
        .then_with(|| x.name.cmp(&y.name))
        .then_with(|| x.is_exported.cmp(&y.is_exported))
        .then_with(|| x.fields.len().cmp(&y.fields.len()))
        .then_with(|| {
            // Field keys (atoms) first, then field values.
            for (fa, fb) in x.fields.iter().zip(&y.fields) {
                let c = fa.0.cmp(&fb.0);
                if c != Ordering::Equal {
                    return c;
                }
            }
            for (fa, fb) in x.fields.iter().zip(&y.fields) {
                let c = cmp(&fa.1, &fb.1, exact);
                if c != Ordering::Equal {
                    return c;
                }
            }
            Ordering::Equal
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{BitBinary, EtfFloat};
    use erly_symbols::Atom;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    fn float(v: f64) -> Term {
        Term::Float(EtfFloat::try_from(v).unwrap())
    }

    fn lt(a: &Term, b: &Term) {
        assert_eq!(compare_terms(a, b), Ordering::Less, "{a:?} < {b:?}");
        assert_eq!(compare_terms(b, a), Ordering::Greater, "{b:?} > {a:?}");
    }

    fn eq(a: &Term, b: &Term) {
        assert_eq!(compare_terms(a, b), Ordering::Equal, "{a:?} == {b:?}");
        assert_eq!(compare_terms(b, a), Ordering::Equal, "{b:?} == {a:?}");
    }

    #[test]
    fn cross_type_order() {
        // number < atom < tuple < map < nil < list < bitstring
        let number = Term::SmallInteger(1);
        let at = atom("z");
        let tuple = Term::Tuple(vec![Term::SmallInteger(1)]);
        let map = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(1))]);
        let nil = Term::Nil;
        let list = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        let bin = Term::Binary(vec![0]);

        lt(&number, &at);
        lt(&at, &tuple);
        lt(&tuple, &map);
        lt(&map, &nil);
        lt(&nil, &list);
        lt(&list, &bin);
        // number sorts below everything else too.
        lt(&number, &bin);
    }

    #[test]
    fn numbers_by_value_across_types() {
        // 1 < 2.0 < 3
        lt(&Term::SmallInteger(1), &float(2.0));
        lt(&float(2.0), &Term::SmallInteger(3));
        // integer and float of equal value compare Equal in standard order.
        eq(&Term::SmallInteger(1), &float(1.0));
        eq(&Term::Integer(-5), &float(-5.0));
        // negative < positive
        lt(&Term::Integer(-1), &Term::SmallInteger(0));
        // large-magnitude integer vs float, exact.
        let big = Term::BigInt(BigInt {
            sign: Sign::Positive,
            // 2^64 in little-endian base-256: 1 followed by eight zero bytes.
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        lt(&float(1.0e19), &big); // 2^64 ~= 1.8e19 > 1e19

        // Preserve exact ordering around the first integer f64 cannot
        // distinguish from 2^64.
        let two_to_64 = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        let two_to_64_plus_one = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        eq(&two_to_64, &float(18_446_744_073_709_551_616.0));
        lt(&float(18_446_744_073_709_551_616.0), &two_to_64_plus_one);

        // The virtual shift also covers the largest negative exponent.
        lt(&Term::SmallInteger(0), &float(f64::from_bits(1)));
    }

    #[test]
    fn shifted_magnitude_projection_matches_materialized_values() {
        fn shifted(mut magnitude: Vec<u8>, bits: u32) -> Vec<u8> {
            let byte_shift = (bits / 8) as usize;
            let bit_shift = bits % 8;
            let mut out = vec![0_u8; byte_shift];
            let mut carry = 0_u16;
            for byte in magnitude.drain(..) {
                let value = ((byte as u16) << bit_shift) | carry;
                out.push(value as u8);
                carry = value >> 8;
            }
            if carry != 0 {
                out.push(carry as u8);
            }
            out
        }

        let cases = [
            (vec![1], 0),
            (vec![0xff], 1),
            (vec![0x81, 0x7f], 7),
            (vec![1], 8),
            (vec![1, 2, 3], 9),
            (vec![1], 1074),
        ];
        for (a, a_shift) in &cases {
            for (b, b_shift) in &cases {
                assert_eq!(
                    cmp_shifted_mag(a, *a_shift, b, *b_shift),
                    cmp_mag(&shifted(a.clone(), *a_shift), &shifted(b.clone(), *b_shift))
                );
            }
        }
    }

    #[test]
    fn atoms_by_name() {
        lt(&atom("abc"), &atom("abd"));
        lt(&atom("a"), &atom("ab"));
        lt(&atom("Z"), &atom("a")); // 'Z' (0x5A) < 'a' (0x61)
    }

    #[test]
    fn tuples_by_arity_then_elements() {
        let t1 = Term::Tuple(vec![Term::SmallInteger(9)]);
        let t2 = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(1)]);
        lt(&t1, &t2); // arity 1 < arity 2 even though 9 > 1
        let t3 = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        lt(&t2, &t3); // same arity, second element 1 < 2
    }

    #[test]
    fn lists_prefix_and_elements() {
        let short = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        let long = Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        };
        lt(&short, &long); // shorter proper prefix is less
        let other = Term::List {
            elements: vec![Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        };
        lt(&short, &other); // first element 1 < 2
        // Improper list: tail term compared once elements exhausted.
        let improper = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::SmallInteger(2)),
        };
        // [1|2] vs [1] (== [1|[]]): after element 1, the integer tail 2
        // (a number) sorts before the nil tail [], so [1|2] < [1].
        lt(&improper, &short);

        // Compact and nested-tail representations of the same cons sequence
        // compare equally without rebuilding either suffix.
        let nested = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::List {
                elements: vec![Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            }),
        };
        eq(&long, &nested);
    }

    #[test]
    fn nil_vs_cons() {
        let cons = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        lt(&Term::Nil, &cons);
    }

    #[test]
    fn maps_by_size_then_keys_then_values() {
        let m1 = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(1))]);
        let m2 = Term::Map(vec![
            (Term::SmallInteger(1), Term::SmallInteger(1)),
            (Term::SmallInteger(2), Term::SmallInteger(1)),
        ]);
        lt(&m1, &m2); // size 1 < size 2

        // Same size, differ by key.
        let ka = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(9))]);
        let kb = Term::Map(vec![(Term::SmallInteger(2), Term::SmallInteger(0))]);
        lt(&ka, &kb); // key 1 < key 2 wins over value 9 > 0

        // Same size and keys, differ by value.
        let va = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(1))]);
        let vb = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(2))]);
        lt(&va, &vb);

        // Insertion-order-independent: equal maps compare Equal.
        let o1 = Term::Map(vec![
            (Term::SmallInteger(1), atom("a")),
            (Term::SmallInteger(2), atom("b")),
        ]);
        let o2 = Term::Map(vec![
            (Term::SmallInteger(2), atom("b")),
            (Term::SmallInteger(1), atom("a")),
        ]);
        eq(&o1, &o2);

        // Maps above OTP's flatmap limit use the shared heap index buffer.
        let wide_pairs: Vec<_> = (0..=FLATMAP_LIMIT)
            .map(|n| (Term::Integer(n as i32), Term::Integer((n * 2) as i32)))
            .collect();
        let mut wide_reversed = wide_pairs.clone();
        wide_reversed.reverse();
        eq(&Term::Map(wide_pairs), &Term::Map(wide_reversed));
    }

    #[test]
    fn map_keys_use_exact_order() {
        // In exact key mode an integer key sorts before a float key of
        // equal value, so #{1 => a} and #{1.0 => a} are distinct maps
        // (different keys), not equal.
        let mi = Term::Map(vec![(Term::SmallInteger(1), atom("a"))]);
        let mf = Term::Map(vec![(float(1.0), atom("a"))]);
        lt(&mi, &mf);
    }

    #[test]
    fn bitstrings_by_bytes_then_bitlen() {
        lt(&Term::Binary(vec![1, 2]), &Term::Binary(vec![1, 3]));
        lt(&Term::Binary(vec![1]), &Term::Binary(vec![1, 0])); // prefix shorter is less
        // Bit-length tiebreak: <<1:8>> vs <<1:8, 1:1>>.
        let full = Term::Binary(vec![0b1000_0000]);
        let longer = Term::BitBinary(BitBinary::new(vec![0b1000_0000, 0b1000_0000], 1).unwrap());
        lt(&full, &longer);
        // Partial trailing bits: <<0b1000_0000:1>> vs <<0b0000_0000:1>>.
        let one = Term::BitBinary(BitBinary::new(vec![0b1000_0000], 1).unwrap());
        let zero = Term::BitBinary(BitBinary::new(vec![0b0000_0000], 1).unwrap());
        lt(&zero, &one);
    }

    #[test]
    fn reflexive_equal() {
        let t = Term::Tuple(vec![atom("ok"), Term::SmallInteger(42), float(1.5)]);
        eq(&t, &t.clone());
    }
}
