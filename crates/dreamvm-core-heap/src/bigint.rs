//! Inline generational `BigInt` (`HDR_BIG_INT`: `0` `ColdSlot`s) with mandatory OTP
//! canonical `Small` (`i61`) normalization, base-`2^64` arithmetic, Erlang truncated
//! `div`/`rem`, infinite sign-extended two's-complement bitwise ops, and exact IEEE-754
//! `f64` conversion.

use core::cmp::Ordering;
use core::hint::cold_path;

use dreamvm_core_word::{
    BrandWord, ERR_SENTINEL_TAG, HDR_BIG_INT, HDR_SUBTAG_MASK, RawWord, SMALL_MAX, SMALL_MIN,
    SPACE_YOUNG, TAG_BOXED, TAG_MASK,
};

use crate::region::{HeapErr, HeapMut, TurnRead};

/// Upper bound on allocated `BigInt` limb count (~128 MiB) matching OTP `system_limit`.
const MAX_BIGINT_LIMBS: usize = 1 << 24;

/// Zero-copy read view of an `HDR_BIG_INT` object (`[header, limb_0..limb_{n-1}]`).
#[derive(Clone, Copy, Debug)]
pub struct BigIntView<'a> {
    pub is_negative: bool,
    raw_limbs: &'a [RawWord],
}

impl<'a> BigIntView<'a> {
    #[inline(always)]
    pub fn limb_count(&self) -> usize {
        self.raw_limbs.len()
    }

    #[inline(always)]
    pub fn limb(&self, idx: usize) -> u64 {
        self.raw_limbs[idx].0
    }

    #[inline(always)]
    pub fn raw_limbs(&self) -> &'a [RawWord] {
        self.raw_limbs
    }

    #[inline]
    pub fn limbs(&self) -> impl ExactSizeIterator<Item = u64> + DoubleEndedIterator + 'a {
        self.raw_limbs.iter().map(|w| w.0)
    }

    pub fn to_limbs_vec(&self) -> Vec<u64> {
        self.raw_limbs.iter().map(|w| w.0).collect()
    }

    #[inline]
    pub fn bit_len(&self) -> usize {
        let n = self.raw_limbs.len();
        if n == 0 {
            return 0;
        }
        (n - 1) * 64 + (64 - self.raw_limbs[n - 1].0.leading_zeros() as usize)
    }
}

/// Reads a `BigIntView<'a>` from `TurnRead` if `word` points to a valid `HDR_BIG_INT`.
#[inline]
pub fn read_bigint_view<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Option<BigIntView<'a>> {
    let w = word.raw().0;
    if (w & TAG_MASK) != TAG_BOXED {
        return None;
    }
    let idx = (w >> 5) as usize;
    let tail = read.space_slice(w).get(idx..)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let limb_count = RawWord::header_payload(hdr);
    if limb_count == 0 {
        return None;
    }
    let limbs = tail.get(1..1 + limb_count)?;
    if limbs.last()?.0 == 0 {
        return None;
    }
    Some(BigIntView {
        is_negative: RawWord::big_int_is_negative(hdr),
        raw_limbs: limbs,
    })
}

/// Reads `(is_negative, limbs)` from `TurnRead` as an owned `Vec<u64>`.
pub fn read_bigint_limbs<'turn>(
    read: &TurnRead<'_, 'turn>,
    word: BrandWord<'turn>,
) -> Option<(bool, Vec<u64>)> {
    let view = read_bigint_view(read, word)?;
    Some((view.is_negative, view.to_limbs_vec()))
}

#[derive(Clone, Copy)]
pub(crate) enum IntSource<'a> {
    Small { neg: bool, mag: u64 },
    Big { neg: bool, limbs: &'a [RawWord] },
    Limbs { neg: bool, limbs: &'a [u64] },
}

impl<'a> IntSource<'a> {
    #[inline(always)]
    pub(crate) fn is_negative(self) -> bool {
        match self {
            Self::Small { neg, .. } | Self::Big { neg, .. } | Self::Limbs { neg, .. } => neg,
        }
    }

    #[inline(always)]
    pub(crate) fn is_zero(self) -> bool {
        match self {
            Self::Small { mag, .. } => mag == 0,
            Self::Big { limbs, .. } => limbs.is_empty(),
            Self::Limbs { limbs, .. } => limbs.is_empty(),
        }
    }

    #[inline(always)]
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Small { mag, .. } => usize::from(mag != 0),
            Self::Big { limbs, .. } => limbs.len(),
            Self::Limbs { limbs, .. } => limbs.len(),
        }
    }

    #[inline(always)]
    pub(crate) fn limb(self, idx: usize) -> u64 {
        match self {
            Self::Small { mag, .. } => {
                if idx == 0 {
                    mag
                } else {
                    0
                }
            }
            Self::Big { limbs, .. } => limbs.get(idx).map_or(0, |w| w.0),
            Self::Limbs { limbs, .. } => limbs.get(idx).copied().unwrap_or(0),
        }
    }

    pub(crate) fn to_vec(self) -> Vec<u64> {
        match self {
            Self::Small { mag: 0, .. } => Vec::new(),
            Self::Small { mag, .. } => vec![mag],
            Self::Big { limbs, .. } => limbs.iter().map(|w| w.0).collect(),
            Self::Limbs { limbs, .. } => limbs.to_vec(),
        }
    }
}

#[inline(always)]
fn read_int_in_heap<'h>(heap: &'h HeapMut<'_>, raw: RawWord) -> Result<IntSource<'h>, HeapErr> {
    if let Some(v) = raw.as_small() {
        return Ok(IntSource::Small {
            neg: v < 0,
            mag: v.unsigned_abs(),
        });
    }
    let Some(tail) = heap.object_tail(raw, TAG_BOXED) else {
        return Err(HeapErr::BadArg);
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(HeapErr::BadArg);
    };
    let hdr = hdr_w.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return Err(HeapErr::BadArg);
    }
    let limb_count = RawWord::header_payload(hdr);
    if limb_count == 0 {
        return Err(HeapErr::BadArg);
    }
    let Some(limbs) = tail.get(1..1 + limb_count) else {
        return Err(HeapErr::BadArg);
    };
    if limbs.last().is_none_or(|w| w.0 == 0) {
        return Err(HeapErr::BadArg);
    }
    Ok(IntSource::Big {
        neg: RawWord::big_int_is_negative(hdr),
        limbs,
    })
}

/// Allocates a canonical integer (`RawWord::small` if within `i61`, otherwise `HDR_BIG_INT`).
#[inline]
pub fn from_sign_and_limbs(heap: &mut HeapMut<'_>, is_negative: bool, limbs: &[u64]) -> RawWord {
    let mut len = limbs.len();
    while len > 0 && limbs[len - 1] == 0 {
        len -= 1;
    }
    if len == 0 {
        return RawWord::small(0);
    }
    let trimmed = &limbs[..len];
    if len == 1 {
        let mag = trimmed[0];
        if !is_negative && mag <= SMALL_MAX as u64 {
            return RawWord::small(mag as i64);
        }
        if is_negative && mag <= SMALL_MIN.unsigned_abs() {
            return RawWord::small((mag as i64).wrapping_neg());
        }
    }
    alloc_bigint_raw(heap, is_negative, trimmed)
}

#[inline(always)]
fn alloc_bigint_raw(heap: &mut HeapMut<'_>, is_negative: bool, limbs: &[u64]) -> RawWord {
    let total = 1 + limbs.len();
    let top = heap.young_top;
    if let Some(end) = top.checked_add(total)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::big_int_header(is_negative, limbs.len());
        for (slot, &limb) in dst[1..].iter_mut().zip(limbs.iter()) {
            *slot = RawWord(limb);
        }
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_big_int(is_negative, limbs)
}

/// Encodes an `i64` into canonical `Small` or 1-limb `HDR_BIG_INT`.
#[inline]
pub fn from_i64(heap: &mut HeapMut<'_>, val: i64) -> RawWord {
    if (SMALL_MIN..=SMALL_MAX).contains(&val) {
        return RawWord::small(val);
    }
    alloc_bigint_raw(heap, val < 0, &[val.unsigned_abs()])
}

/// Encodes a `u64` into canonical `Small` or 1-limb `HDR_BIG_INT`.
#[inline]
pub fn from_u64(heap: &mut HeapMut<'_>, val: u64) -> RawWord {
    if val <= SMALL_MAX as u64 {
        return RawWord::small(val as i64);
    }
    alloc_bigint_raw(heap, false, &[val])
}

/// Encodes an `i128` into canonical `Small` or `HDR_BIG_INT`.
#[inline]
pub fn from_i128(heap: &mut HeapMut<'_>, val: i128) -> RawWord {
    if val >= SMALL_MIN as i128 && val <= SMALL_MAX as i128 {
        return RawWord::small(val as i64);
    }
    let mag = val.unsigned_abs();
    let lo = mag as u64;
    let hi = (mag >> 64) as u64;
    if hi == 0 {
        alloc_bigint_raw(heap, val < 0, &[lo])
    } else {
        alloc_bigint_raw(heap, val < 0, &[lo, hi])
    }
}

/// Encodes a `u128` into canonical `Small` or `HDR_BIG_INT`.
#[inline]
pub fn from_u128(heap: &mut HeapMut<'_>, val: u128) -> RawWord {
    if val <= SMALL_MAX as u128 {
        return RawWord::small(val as i64);
    }
    let lo = val as u64;
    let hi = (val >> 64) as u64;
    if hi == 0 {
        alloc_bigint_raw(heap, false, &[lo])
    } else {
        alloc_bigint_raw(heap, false, &[lo, hi])
    }
}

/// Returns `true` if `raw` is a valid `Small` or `HDR_BIG_INT`.
pub fn is_integer_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> bool {
    read_int_in_heap(heap, raw).is_ok()
}

/// Extracts an `i64` from `Small` or 1-limb `BigInt` if it fits in `i64`.
pub fn to_i64_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<i64> {
    let src = read_int_in_heap(heap, raw).ok()?;
    if src.is_zero() {
        return Some(0);
    }
    if src.len() != 1 {
        return None;
    }
    let mag = src.limb(0);
    if src.is_negative() {
        if mag <= (i64::MAX as u64) + 1 {
            Some((mag as i64).wrapping_neg())
        } else {
            None
        }
    } else {
        i64::try_from(mag).ok()
    }
}

/// Extracts an `i128` from `Small` or `<= 2`-limb `BigInt` if it fits in `i128`.
pub fn to_i128_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<i128> {
    let src = read_int_in_heap(heap, raw).ok()?;
    if src.is_zero() {
        return Some(0);
    }
    if src.len() > 2 {
        return None;
    }
    let lo = src.limb(0) as u128;
    let hi = (src.limb(1) as u128) << 64;
    let mag = lo | hi;
    if src.is_negative() {
        if mag <= (i128::MAX as u128) + 1 {
            Some((mag as i128).wrapping_neg())
        } else {
            None
        }
    } else {
        i128::try_from(mag).ok()
    }
}

// ============================================================================
// Magnitude Comparison & Addition / Subtraction / Multiplication / Division
// ============================================================================

/// Compares two unsigned little-endian `u64` limb slices.
#[inline]
pub fn cmp_mag_u64(a: &[u64], b: &[u64]) -> Ordering {
    let mut alen = a.len();
    while alen > 0 && a[alen - 1] == 0 {
        alen -= 1;
    }
    let mut blen = b.len();
    while blen > 0 && b[blen - 1] == 0 {
        blen -= 1;
    }
    if alen != blen {
        return alen.cmp(&blen);
    }
    for i in (0..alen).rev() {
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

#[inline]
fn cmp_mag_sources(a: IntSource<'_>, b: IntSource<'_>) -> Ordering {
    let alen = a.len();
    let blen = b.len();
    if alen != blen {
        return alen.cmp(&blen);
    }
    for i in (0..alen).rev() {
        let la = a.limb(i);
        let lb = b.limb(i);
        if la != lb {
            return la.cmp(&lb);
        }
    }
    Ordering::Equal
}

/// Compares two normalized `HDR_BIG_INT` values represented by `(neg, raw_limbs)`.
#[inline]
pub(crate) fn cmp_int_slices(
    neg_a: bool,
    limbs_a: &[RawWord],
    neg_b: bool,
    limbs_b: &[RawWord],
) -> Ordering {
    if neg_a != neg_b {
        return if neg_a {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let mag_ord = if limbs_a.len() != limbs_b.len() {
        limbs_a.len().cmp(&limbs_b.len())
    } else {
        let mut ord = Ordering::Equal;
        for i in (0..limbs_a.len()).rev() {
            if limbs_a[i].0 != limbs_b[i].0 {
                ord = limbs_a[i].0.cmp(&limbs_b[i].0);
                break;
            }
        }
        ord
    };
    if neg_a { mag_ord.reverse() } else { mag_ord }
}

fn add_mag_sources(a: IntSource<'_>, b: IntSource<'_>) -> Vec<u64> {
    let len = a.len().max(b.len());
    let mut out = Vec::with_capacity(len + 1);
    let mut carry = 0u64;
    for i in 0..len {
        let (s1, c1) = a.limb(i).overflowing_add(b.limb(i));
        let (s2, c2) = s1.overflowing_add(carry);
        out.push(s2);
        carry = u64::from(c1) + u64::from(c2);
    }
    if carry != 0 {
        out.push(carry);
    }
    out
}

/// Precondition: `|a| >= |b|`.
fn sub_mag_sources(a: IntSource<'_>, b: IntSource<'_>) -> Vec<u64> {
    let len = a.len();
    let mut out = Vec::with_capacity(len);
    let mut borrow = 0u64;
    for i in 0..len {
        let (d1, b1) = a.limb(i).overflowing_sub(b.limb(i));
        let (d2, b2) = d1.overflowing_sub(borrow);
        out.push(d2);
        borrow = u64::from(b1) + u64::from(b2);
    }
    debug_assert_eq!(borrow, 0);
    out
}

fn add_signed_sources(
    neg_a: bool,
    a: IntSource<'_>,
    neg_b: bool,
    b: IntSource<'_>,
) -> (bool, Vec<u64>) {
    if neg_a == neg_b {
        return (neg_a, add_mag_sources(a, b));
    }
    match cmp_mag_sources(a, b) {
        Ordering::Equal => (false, Vec::new()),
        Ordering::Greater => (neg_a, sub_mag_sources(a, b)),
        Ordering::Less => (neg_b, sub_mag_sources(b, a)),
    }
}

/// Packs `Result<RawWord, HeapErr>` into a single `u64` register (`rax`) via `ERR_SENTINEL_TAG`
/// (`0x7D`), matching `BifRet<'call>` so cold slow-path calls never spill a `Result` `sret` slot.
#[inline(always)]
const fn pack_sentinel_res(res: Result<RawWord, HeapErr>) -> u64 {
    match res {
        Ok(w) => w.0,
        Err(e) => ((e as u64) << 8) | ERR_SENTINEL_TAG,
    }
}

#[inline(always)]
const fn unpack_sentinel_res(raw: u64) -> Result<RawWord, HeapErr> {
    if (raw & 0xFF) == ERR_SENTINEL_TAG {
        let err = match ((raw >> 8) & 0xFF) as u8 {
            2 => HeapErr::BadArity,
            3 => HeapErr::BadMap,
            4 => HeapErr::BadKey,
            5 => HeapErr::SystemLimit,
            _ => HeapErr::BadArg,
        };
        Err(err)
    } else {
        Ok(RawWord(raw))
    }
}

/// Exact integer addition (`a + b`) with automatic `Small <-> BigInt` normalization.
#[inline(always)]
pub fn bigint_add(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        // `SMALL_MIN..=SMALL_MAX` sum fits comfortably in `i64` (`±2^61`).
        let sum = ((a.0 as i64) >> 3) + ((b.0 as i64) >> 3);
        if (SMALL_MIN..=SMALL_MAX).contains(&sum) {
            return Ok(RawWord::small(sum));
        }
    }
    unpack_sentinel_res(bigint_add_slow(heap, a, b))
}

/// Exported `--emit=asm` verification seam returning `BifRet`-compatible `u64` in `rax` (`0` `sret`).
#[inline(never)]
pub fn bigint_add_probe(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        let sum = ((a.0 as i64) >> 3) + ((b.0 as i64) >> 3);
        if (SMALL_MIN..=SMALL_MAX).contains(&sum) {
            return RawWord::small(sum).0;
        }
    }
    bigint_add_slow(heap, a, b)
}

#[cold]
#[inline(never)]
fn bigint_add_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        if let (Some(va), Some(vb)) = (a.as_small(), b.as_small()) {
            return Ok(from_i64(heap, va + vb));
        }
        let (neg, limbs) = {
            let sa = read_int_in_heap(heap, a)?;
            let sb = read_int_in_heap(heap, b)?;
            add_signed_sources(sa.is_negative(), sa, sb.is_negative(), sb)
        };
        if limbs.len() > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        Ok(from_sign_and_limbs(heap, neg, &limbs))
    })())
}

/// Exact integer subtraction (`a - b`) with automatic `Small <-> BigInt` normalization.
#[inline(always)]
pub fn bigint_sub(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        let diff = ((a.0 as i64) >> 3) - ((b.0 as i64) >> 3);
        if (SMALL_MIN..=SMALL_MAX).contains(&diff) {
            return Ok(RawWord::small(diff));
        }
    }
    unpack_sentinel_res(bigint_sub_slow(heap, a, b))
}

#[cold]
#[inline(never)]
fn bigint_sub_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        if let (Some(va), Some(vb)) = (a.as_small(), b.as_small()) {
            return Ok(from_i64(heap, va - vb));
        }
        let (neg, limbs) = {
            let sa = read_int_in_heap(heap, a)?;
            let sb = read_int_in_heap(heap, b)?;
            add_signed_sources(sa.is_negative(), sa, !sb.is_negative(), sb)
        };
        if limbs.len() > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        Ok(from_sign_and_limbs(heap, neg, &limbs))
    })())
}

/// Exact integer negation (`-a`) with automatic `Small <-> BigInt` normalization.
#[inline(always)]
pub fn bigint_neg(heap: &mut HeapMut<'_>, a: RawWord) -> Result<RawWord, HeapErr> {
    if (a.0 & TAG_MASK) == 0 {
        let va = (a.0 as i64) >> 3;
        if va != SMALL_MIN {
            return Ok(RawWord::small(-va));
        }
    }
    unpack_sentinel_res(bigint_neg_slow(heap, a))
}

#[cold]
#[inline(never)]
fn bigint_neg_slow(heap: &mut HeapMut<'_>, a: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        if let Some(va) = a.as_small() {
            return Ok(from_i64(heap, -va));
        }
        let sa = read_int_in_heap(heap, a)?;
        let limbs = sa.to_vec();
        Ok(from_sign_and_limbs(heap, !sa.is_negative(), &limbs))
    })())
}

/// Exact integer absolute value (`abs(a)`) with automatic `Small <-> BigInt` normalization.
#[inline(always)]
pub fn bigint_abs(heap: &mut HeapMut<'_>, a: RawWord) -> Result<RawWord, HeapErr> {
    if (a.0 & TAG_MASK) == 0 {
        let va = (a.0 as i64) >> 3;
        if va != SMALL_MIN {
            return Ok(RawWord::small(va.abs()));
        }
    }
    unpack_sentinel_res(bigint_abs_slow(heap, a))
}

#[cold]
#[inline(never)]
fn bigint_abs_slow(heap: &mut HeapMut<'_>, a: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        if let Some(va) = a.as_small() {
            return Ok(from_i64(heap, va.abs()));
        }
        let sa = read_int_in_heap(heap, a)?;
        if !sa.is_negative() {
            return Ok(a);
        }
        let limbs = sa.to_vec();
        Ok(from_sign_and_limbs(heap, false, &limbs))
    })())
}

/// Exact integer multiplication (`a * b`) with automatic `Small <-> BigInt` normalization.
#[inline(always)]
pub fn bigint_mul(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        let va = (a.0 as i64) >> 3;
        let vb = (b.0 as i64) >> 3;
        if let Some(prod) = va.checked_mul(vb)
            && (SMALL_MIN..=SMALL_MAX).contains(&prod)
        {
            return Ok(RawWord::small(prod));
        }
    }
    unpack_sentinel_res(bigint_mul_slow(heap, a, b))
}

/// Threshold (in `u64` limbs of the shorter operand) above which `bigint_mul` switches from
/// slice schoolbook multiplication to balanced Karatsuba multiplication (`P10`).
const KARATSUBA_THRESHOLD: usize = 40;

#[cold]
#[inline(never)]
fn bigint_mul_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        if let (Some(va), Some(vb)) = (a.as_small(), b.as_small()) {
            // `(±2^60) * (±2^60) = ±2^120`, strictly inside `i128`.
            return Ok(from_i128(heap, (va as i128) * (vb as i128)));
        }
        let sa = read_int_in_heap(heap, a)?;
        let sb = read_int_in_heap(heap, b)?;
        if sa.is_zero() || sb.is_zero() {
            return Ok(RawWord::small(0));
        }
        let neg = sa.is_negative() ^ sb.is_negative();
        let alen = sa.len();
        let blen = sb.len();
        if alen.saturating_add(blen) > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }

        // Dedicated 1-limb scalar fast path (`BigInt * Small` / `BigInt * 1-limb BigInt`):
        // writes directly into `heap.young` with zero intermediate `Vec<u64>` allocations.
        if blen == 1 {
            return mul_bigint_by_u64_in_place(heap, neg, a, alen, sb.limb(0));
        }
        if alen == 1 {
            return mul_bigint_by_u64_in_place(heap, neg, b, blen, sa.limb(0));
        }

        let prod = match (sa, sb) {
            (IntSource::Big { limbs: la, .. }, IntSource::Big { limbs: lb, .. }) => {
                let (long, short) = if la.len() >= lb.len() {
                    (la, lb)
                } else {
                    (lb, la)
                };
                if short.len() < KARATSUBA_THRESHOLD {
                    mul_schoolbook_raw(long, short)
                } else {
                    let av: Vec<u64> = long.iter().map(|w| w.0).collect();
                    let bv: Vec<u64> = short.iter().map(|w| w.0).collect();
                    mul_karatsuba(&av, &bv)
                }
            }
            _ => {
                let av = sa.to_vec();
                let bv = sb.to_vec();
                if av.len() >= bv.len() {
                    mul_mag_u64(&av, &bv)
                } else {
                    mul_mag_u64(&bv, &av)
                }
            }
        };
        Ok(from_sign_and_limbs(heap, neg, &prod))
    })())
}

/// Multiplies a `BigInt` (`a_raw`, `alen` limbs) by a non-zero `u64` scalar, writing limbs
/// directly into `heap.young` when headroom permits (`0` `Vec<u64>` allocs).
fn mul_bigint_by_u64_in_place(
    heap: &mut HeapMut<'_>,
    neg: bool,
    a_raw: RawWord,
    alen: usize,
    scalar: u64,
) -> Result<RawWord, HeapErr> {
    let top = heap.young_top;
    let max_words = 1 + alen + 1;
    if a_raw.is_direct_ptr()
        && let Some(end) = top.checked_add(max_words)
        && end <= heap.young.len()
    {
        let (young_init, young_free) = heap.young.split_at_mut(top);
        let src_space: &[RawWord] = match a_raw.ptr_space() {
            dreamvm_core_word::SPACE_YOUNG => young_init,
            dreamvm_core_word::SPACE_OLD => &*heap.old,
            dreamvm_core_word::SPACE_LITERAL => heap.lit,
            _ => &[],
        };
        let a_idx = a_raw.ptr_index();
        if let Some(a_limbs) = src_space.get(a_idx + 1..a_idx + 1 + alen) {
            let s128 = scalar as u128;
            let mut carry = 0u128;
            for (dst_slot, &a_w) in young_free[1..1 + alen].iter_mut().zip(a_limbs.iter()) {
                let prod = (a_w.0 as u128) * s128 + carry;
                *dst_slot = RawWord(prod as u64);
                carry = prod >> 64;
            }
            let out_len = if carry != 0 {
                young_free[1 + alen] = RawWord(carry as u64);
                alen + 1
            } else {
                alen
            };
            // Edge case: `+(1 << 60) * -1 == SMALL_MIN` must normalize back to `Small`.
            if out_len == 1 {
                let mag = young_free[1].0;
                if !neg && mag <= SMALL_MAX as u64 {
                    return Ok(RawWord::small(mag as i64));
                }
                if neg && mag <= SMALL_MIN.unsigned_abs() {
                    return Ok(RawWord::small((mag as i64).wrapping_neg()));
                }
            }
            young_free[0] = RawWord::big_int_header(neg, out_len);
            heap.young_top = top + 1 + out_len;
            return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
        }
    }

    // Fallback when `young` lacks headroom or `a_raw` sits in `OverflowScratch`.
    let prod = {
        let sa = read_int_in_heap(heap, a_raw)?;
        let mut out = Vec::with_capacity(alen + 1);
        let s128 = scalar as u128;
        let mut carry = 0u128;
        for i in 0..alen {
            let p = (sa.limb(i) as u128) * s128 + carry;
            out.push(p as u64);
            carry = p >> 64;
        }
        if carry != 0 {
            out.push(carry as u64);
        }
        out
    };
    Ok(from_sign_and_limbs(heap, neg, &prod))
}

/// Schoolbook multiplication over raw heap limb slices (`long.len() >= short.len()`).
fn mul_schoolbook_raw(long: &[RawWord], short: &[RawWord]) -> Vec<u64> {
    let alen = long.len();
    let blen = short.len();
    let mut prod = vec![0u64; alen + blen];
    for (j, &bw) in short.iter().enumerate() {
        let bj = bw.0 as u128;
        if bj == 0 {
            continue;
        }
        let mut carry = 0u128;
        let dst = &mut prod[j..j + alen];
        for (slot, &aw) in dst.iter_mut().zip(long.iter()) {
            let acc = (aw.0 as u128) * bj + (*slot as u128) + carry;
            *slot = acc as u64;
            carry = acc >> 64;
        }
        prod[j + alen] = carry as u64;
    }
    prod
}

fn mul_schoolbook_u64(long: &[u64], short: &[u64]) -> Vec<u64> {
    let alen = long.len();
    let blen = short.len();
    let mut prod = vec![0u64; alen + blen];
    for (j, &bj_u) in short.iter().enumerate() {
        let bj = bj_u as u128;
        if bj == 0 {
            continue;
        }
        let mut carry = 0u128;
        let dst = &mut prod[j..j + alen];
        for (slot, &au) in dst.iter_mut().zip(long.iter()) {
            let acc = (au as u128) * bj + (*slot as u128) + carry;
            *slot = acc as u64;
            carry = acc >> 64;
        }
        prod[j + alen] = carry as u64;
    }
    prod
}

fn trim_u64(mut s: &[u64]) -> &[u64] {
    while let Some((&0, rest)) = s.split_last() {
        s = rest;
    }
    s
}

fn add_slices_u64(a: &[u64], b: &[u64]) -> Vec<u64> {
    let len = a.len().max(b.len());
    let mut out = Vec::with_capacity(len + 1);
    let mut carry = 0u64;
    for i in 0..len {
        let la = a.get(i).copied().unwrap_or(0);
        let lb = b.get(i).copied().unwrap_or(0);
        let (s1, c1) = la.overflowing_add(lb);
        let (s2, c2) = s1.overflowing_add(carry);
        out.push(s2);
        carry = u64::from(c1) + u64::from(c2);
    }
    if carry != 0 {
        out.push(carry);
    }
    out
}

fn add_at_offset_u64(dst: &mut [u64], src: &[u64], offset: usize) {
    let mut carry = 0u64;
    for (i, &val) in src.iter().enumerate() {
        let (s1, c1) = dst[offset + i].overflowing_add(val);
        let (s2, c2) = s1.overflowing_add(carry);
        dst[offset + i] = s2;
        carry = u64::from(c1) + u64::from(c2);
    }
    let mut idx = offset + src.len();
    while carry != 0 {
        let (s, c) = dst[idx].overflowing_add(carry);
        dst[idx] = s;
        carry = u64::from(c);
        idx += 1;
    }
}

fn sub_in_place_u64(dst: &mut [u64], src: &[u64]) {
    let mut borrow = 0u64;
    for (i, &val) in src.iter().enumerate() {
        let (d1, b1) = dst[i].overflowing_sub(val);
        let (d2, b2) = d1.overflowing_sub(borrow);
        dst[i] = d2;
        borrow = u64::from(b1) + u64::from(b2);
    }
    let mut idx = src.len();
    while borrow != 0 {
        let (d, b) = dst[idx].overflowing_sub(borrow);
        dst[idx] = d;
        borrow = u64::from(b);
        idx += 1;
    }
}

fn mul_mag_u64(a: &[u64], b: &[u64]) -> Vec<u64> {
    let a = trim_u64(a);
    let b = trim_u64(b);
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if short.len() < KARATSUBA_THRESHOLD {
        mul_schoolbook_u64(long, short)
    } else {
        mul_karatsuba(long, short)
    }
}

/// Balanced Karatsuba multiplication for `long.len() >= short.len() >= KARATSUBA_THRESHOLD`.
fn mul_karatsuba(long: &[u64], short: &[u64]) -> Vec<u64> {
    let alen = long.len();
    let blen = short.len();
    if blen < KARATSUBA_THRESHOLD {
        return mul_schoolbook_u64(long, short);
    }
    // Unbalanced operands: chunk `long` into `blen`-sized pieces so each piece is balanced.
    if alen >= blen.saturating_mul(2) {
        let mut out = vec![0u64; alen + blen];
        let mut off = 0usize;
        while off < alen {
            let end = (off + blen).min(alen);
            let partial = mul_mag_u64(&long[off..end], short);
            add_at_offset_u64(&mut out, trim_u64(&partial), off);
            off = end;
        }
        return out;
    }
    let m = alen.div_ceil(2);
    let (a_lo, a_hi) = long.split_at(m);
    let (b_lo, b_hi) = if m < blen {
        short.split_at(m)
    } else {
        (short, &[][..])
    };
    let z0 = mul_mag_u64(a_lo, b_lo);
    let z2 = mul_mag_u64(a_hi, b_hi);
    let sa = add_slices_u64(a_lo, a_hi);
    let sb = add_slices_u64(b_lo, b_hi);
    let mut z1 = mul_mag_u64(&sa, &sb);
    sub_in_place_u64(&mut z1, trim_u64(&z0));
    sub_in_place_u64(&mut z1, trim_u64(&z2));

    let mut out = vec![0u64; alen + blen];
    add_at_offset_u64(&mut out, trim_u64(&z0), 0);
    add_at_offset_u64(&mut out, trim_u64(&z1), m);
    add_at_offset_u64(&mut out, trim_u64(&z2), m * 2);
    out
}

/// Erlang truncated quotient (`a div b`) with `rax`-packed cold fallback (`0` `sret`).
#[inline(always)]
pub fn bigint_div(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        let vb = (b.0 as i64) >> 3;
        if vb == 0 {
            return Err(HeapErr::BadArg);
        }
        let va = (a.0 as i64) >> 3;
        if !(va == SMALL_MIN && vb == -1) {
            return Ok(RawWord::small(va / vb));
        }
    }
    unpack_sentinel_res(bigint_div_slow(heap, a, b))
}

#[cold]
#[inline(never)]
fn bigint_div_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res(bigint_div_rem(heap, a, b).map(|(q, _)| q))
}

/// Erlang truncated remainder (`a rem b`) with `rax`-packed cold fallback (`0` `sret`).
#[inline(always)]
pub fn bigint_rem(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        let vb = (b.0 as i64) >> 3;
        if vb == 0 {
            return Err(HeapErr::BadArg);
        }
        let va = (a.0 as i64) >> 3;
        return Ok(RawWord::small(va % vb));
    }
    unpack_sentinel_res(bigint_rem_slow(heap, a, b))
}

#[cold]
#[inline(never)]
fn bigint_rem_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res(bigint_div_rem(heap, a, b).map(|(_, r)| r))
}

/// Erlang truncated division (`a div b`, `a rem b`), matching C BEAM semantics.
#[inline]
pub fn bigint_div_rem(
    heap: &mut HeapMut<'_>,
    a: RawWord,
    b: RawWord,
) -> Result<(RawWord, RawWord), HeapErr> {
    if let (Some(va), Some(vb)) = (a.as_small(), b.as_small()) {
        if vb == 0 {
            return Err(HeapErr::BadArg);
        }
        // `SMALL_MIN / -1` overflows `SMALL_MAX`; `from_i64` makes it a bignum.
        let q = va / vb;
        let r = va % vb;
        return Ok((from_i64(heap, q), RawWord::small(r)));
    }
    bigint_div_rem_slow(heap, a, b)
}

#[cold]
#[inline(never)]
fn bigint_div_rem_slow(
    heap: &mut HeapMut<'_>,
    a: RawWord,
    b: RawWord,
) -> Result<(RawWord, RawWord), HeapErr> {
    cold_path();
    let sa = read_int_in_heap(heap, a)?;
    let sb = read_int_in_heap(heap, b)?;
    if sb.is_zero() {
        return Err(HeapErr::BadArg);
    }
    if sa.is_zero() {
        return Ok((RawWord::small(0), RawWord::small(0)));
    }
    let neg_a = sa.is_negative();
    let neg_b = sb.is_negative();
    match cmp_mag_sources(sa, sb) {
        Ordering::Less => Ok((RawWord::small(0), a)),
        Ordering::Equal => {
            let q = if neg_a ^ neg_b {
                RawWord::small(-1)
            } else {
                RawWord::small(1)
            };
            Ok((q, RawWord::small(0)))
        }
        Ordering::Greater => {
            let a_limbs = sa.to_vec();
            let b_limbs = sb.to_vec();
            let (q_limbs, r_limbs) = if b_limbs.len() == 1 {
                div_rem_u64(&a_limbs, b_limbs[0])
            } else {
                div_rem_knuth_d(&a_limbs, &b_limbs)
            };
            let q = from_sign_and_limbs(heap, neg_a ^ neg_b, &q_limbs);
            let r = from_sign_and_limbs(heap, neg_a, &r_limbs);
            Ok((q, r))
        }
    }
}

fn div_rem_u64(u: &[u64], d: u64) -> (Vec<u64>, Vec<u64>) {
    let mut q = vec![0u64; u.len()];
    let mut rem = 0u128;
    let d128 = d as u128;
    for (q_slot, &u_limb) in q.iter_mut().zip(u.iter()).rev() {
        let cur = (rem << 64) | (u_limb as u128);
        *q_slot = (cur / d128) as u64;
        rem = cur % d128;
    }
    let r = if rem == 0 {
        Vec::new()
    } else {
        vec![rem as u64]
    };
    (q, r)
}

/// Knuth Algorithm D (base `2^64`, `v.len() >= 2`, `v[n-1] != 0`, `u >= v`).
fn div_rem_knuth_d(u: &[u64], v: &[u64]) -> (Vec<u64>, Vec<u64>) {
    let n = v.len();
    let m = u.len() - n;
    let shift = v[n - 1].leading_zeros();

    let mut vn = vec![0u64; n];
    if shift == 0 {
        vn.copy_from_slice(v);
    } else {
        let mut carry = 0u64;
        for i in 0..n {
            vn[i] = (v[i] << shift) | carry;
            carry = v[i] >> (64 - shift);
        }
    }

    let mut un = vec![0u64; u.len() + 1];
    if shift == 0 {
        un[..u.len()].copy_from_slice(u);
    } else {
        let mut carry = 0u64;
        for i in 0..u.len() {
            un[i] = (u[i] << shift) | carry;
            carry = u[i] >> (64 - shift);
        }
        un[u.len()] = carry;
    }

    let v1 = vn[n - 1] as u128;
    let v0 = vn[n - 2] as u128;
    let mut q = vec![0u64; m + 1];

    for j in (0..=m).rev() {
        let u2 = un[j + n] as u128;
        let u1 = un[j + n - 1] as u128;
        let u0 = un[j + n - 2] as u128;
        let num = (u2 << 64) | u1;

        let (mut q_hat, mut r_hat) = if u2 >= v1 {
            (u64::MAX as u128, num - (u64::MAX as u128) * v1)
        } else {
            (num / v1, num % v1)
        };

        while r_hat < (1u128 << 64) && q_hat * v0 > ((r_hat << 64) | u0) {
            q_hat -= 1;
            r_hat += v1;
        }

        let mut borrow = 0u128;
        for i in 0..n {
            let prod = q_hat * (vn[i] as u128) + borrow;
            let sub = prod as u64;
            borrow = prod >> 64;
            let (res, b1) = un[j + i].overflowing_sub(sub);
            un[j + i] = res;
            if b1 {
                borrow += 1;
            }
        }
        let (res_top, b_top) = un[j + n].overflowing_sub(borrow as u64);
        un[j + n] = res_top;

        if b_top {
            q_hat -= 1;
            let mut carry = 0u64;
            for i in 0..n {
                let (s1, c1) = un[j + i].overflowing_add(vn[i]);
                let (s2, c2) = s1.overflowing_add(carry);
                un[j + i] = s2;
                carry = u64::from(c1) + u64::from(c2);
            }
            un[j + n] = un[j + n].wrapping_add(carry);
        }

        q[j] = q_hat as u64;
    }

    let mut r = vec![0u64; n];
    if shift == 0 {
        r.copy_from_slice(&un[..n]);
    } else {
        let mut carry = 0u64;
        for i in (0..n).rev() {
            r[i] = (un[i] >> shift) | carry;
            carry = un[i] << (64 - shift);
        }
    }

    (q, r)
}

// ============================================================================
// Infinite Sign-Extended Two's-Complement Bitwise Operations
// ============================================================================

#[derive(Clone, Copy)]
pub(crate) enum BitOp {
    And,
    Or,
    Xor,
}

impl BitOp {
    #[inline(always)]
    fn apply(self, a: u64, b: u64) -> u64 {
        match self {
            Self::And => a & b,
            Self::Or => a | b,
            Self::Xor => a ^ b,
        }
    }
}

#[inline]
fn first_nonzero_limb(src: IntSource<'_>) -> usize {
    for i in 0..src.len() {
        if src.limb(i) != 0 {
            return i;
        }
    }
    src.len()
}

#[inline(always)]
fn tc_limb(src: IntSource<'_>, first_nz: usize, idx: usize) -> u64 {
    if !src.is_negative() {
        return src.limb(idx);
    }
    if idx >= src.len() {
        return u64::MAX;
    }
    match idx.cmp(&first_nz) {
        Ordering::Less => 0,
        Ordering::Equal => src.limb(idx).wrapping_neg(),
        Ordering::Greater => !src.limb(idx),
    }
}

#[cold]
#[inline(never)]
fn bitwise_binary_op_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord, op: BitOp) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        let sa = read_int_in_heap(heap, a)?;
        let sb = read_int_in_heap(heap, b)?;
        let fz_a = first_nonzero_limb(sa);
        let fz_b = first_nonzero_limb(sb);
        let sign_a = if sa.is_negative() { u64::MAX } else { 0 };
        let sign_b = if sb.is_negative() { u64::MAX } else { 0 };

        let len = sa.len().max(sb.len());
        let mut out = Vec::with_capacity(len + 1);
        for i in 0..len {
            out.push(op.apply(tc_limb(sa, fz_a, i), tc_limb(sb, fz_b, i)));
        }
        let out_sign = op.apply(sign_a, sign_b);
        if out_sign == 0 {
            Ok(from_sign_and_limbs(heap, false, &out))
        } else {
            let mut carry = 1u64;
            for slot in &mut out {
                let (v, c) = (!*slot).overflowing_add(carry);
                *slot = v;
                carry = u64::from(c);
            }
            if carry != 0 {
                out.push(carry);
            }
            Ok(from_sign_and_limbs(heap, true, &out))
        }
    })())
}

/// Erlang bitwise AND (`a band b`) with infinite sign extension for negatives.
#[inline(always)]
pub fn bigint_band(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return Ok(RawWord(a.0 & b.0));
    }
    unpack_sentinel_res(bitwise_binary_op_slow(heap, a, b, BitOp::And))
}

/// Erlang bitwise OR (`a bor b`) with infinite sign extension for negatives.
#[inline(always)]
pub fn bigint_bor(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return Ok(RawWord(a.0 | b.0));
    }
    unpack_sentinel_res(bitwise_binary_op_slow(heap, a, b, BitOp::Or))
}

/// Erlang bitwise XOR (`a bxor b`) with infinite sign extension for negatives.
#[inline(always)]
pub fn bigint_bxor(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> Result<RawWord, HeapErr> {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return Ok(RawWord(a.0 ^ b.0));
    }
    unpack_sentinel_res(bitwise_binary_op_slow(heap, a, b, BitOp::Xor))
}

/// Erlang bitwise NOT (`bnot a == -(a + 1)`).
/// Because `Small` (`[-(1<<60), (1<<60)-1]`) is symmetric around `-1/2`, `bnot` on `Small`
/// never overflows and computes in 1 instruction `a.0 ^ !TAG_MASK`.
#[inline(always)]
pub fn bigint_bnot(heap: &mut HeapMut<'_>, a: RawWord) -> Result<RawWord, HeapErr> {
    if (a.0 & TAG_MASK) == 0 {
        return Ok(RawWord(a.0 ^ !TAG_MASK));
    }
    unpack_sentinel_res(bigint_bnot_slow(heap, a))
}

#[cold]
#[inline(never)]
fn bigint_bnot_slow(heap: &mut HeapMut<'_>, a: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        let (neg, limbs) = {
            let sa = read_int_in_heap(heap, a)?;
            add_signed_sources(
                sa.is_negative(),
                sa,
                false,
                IntSource::Small { neg: false, mag: 1 },
            )
        };
        if limbs.len() > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        Ok(from_sign_and_limbs(heap, !neg, &limbs))
    })())
}

/// Erlang bitwise left shift (`a bsl shift`), supporting negative shifts as right shifts.
pub fn bigint_bsl(heap: &mut HeapMut<'_>, a: RawWord, shift: RawWord) -> Result<RawWord, HeapErr> {
    let res = {
        let sa = read_int_in_heap(heap, a)?;
        let ss = read_int_in_heap(heap, shift)?;
        if ss.is_zero() || sa.is_zero() {
            return Ok(a);
        }
        if ss.is_negative() {
            shift_right_mag_limbs(sa, ss)?
        } else {
            shift_left_mag_limbs(sa, ss)?
        }
    };
    match res {
        ShiftOut::Immediate(w) => Ok(w),
        ShiftOut::Limbs(neg, limbs) => Ok(from_sign_and_limbs(heap, neg, &limbs)),
    }
}

/// Erlang bitwise right shift (`a bsr shift`), supporting negative shifts as left shifts.
pub fn bigint_bsr(heap: &mut HeapMut<'_>, a: RawWord, shift: RawWord) -> Result<RawWord, HeapErr> {
    let res = {
        let sa = read_int_in_heap(heap, a)?;
        let ss = read_int_in_heap(heap, shift)?;
        if ss.is_zero() || sa.is_zero() {
            return Ok(a);
        }
        if ss.is_negative() {
            shift_left_mag_limbs(sa, ss)?
        } else {
            shift_right_mag_limbs(sa, ss)?
        }
    };
    match res {
        ShiftOut::Immediate(w) => Ok(w),
        ShiftOut::Limbs(neg, limbs) => Ok(from_sign_and_limbs(heap, neg, &limbs)),
    }
}

/// Convenience `a bsl shift` with an `i64` shift amount.
pub fn bigint_bsl_i64(heap: &mut HeapMut<'_>, a: RawWord, shift: i64) -> Result<RawWord, HeapErr> {
    let res = {
        let sa = read_int_in_heap(heap, a)?;
        if shift == 0 || sa.is_zero() {
            return Ok(a);
        }
        let mag = shift.unsigned_abs();
        if shift > 0 {
            shift_left_u64_limbs(sa, mag)?
        } else {
            shift_right_u64_limbs(sa, mag)
        }
    };
    match res {
        ShiftOut::Immediate(w) => Ok(w),
        ShiftOut::Limbs(neg, limbs) => Ok(from_sign_and_limbs(heap, neg, &limbs)),
    }
}

/// Convenience `a bsr shift` with an `i64` shift amount.
pub fn bigint_bsr_i64(heap: &mut HeapMut<'_>, a: RawWord, shift: i64) -> Result<RawWord, HeapErr> {
    let res = {
        let sa = read_int_in_heap(heap, a)?;
        if shift == 0 || sa.is_zero() {
            return Ok(a);
        }
        let mag = shift.unsigned_abs();
        if shift > 0 {
            shift_right_u64_limbs(sa, mag)
        } else {
            shift_left_u64_limbs(sa, mag)?
        }
    };
    match res {
        ShiftOut::Immediate(w) => Ok(w),
        ShiftOut::Limbs(neg, limbs) => Ok(from_sign_and_limbs(heap, neg, &limbs)),
    }
}

enum ShiftOut {
    Immediate(RawWord),
    Limbs(bool, Vec<u64>),
}

fn shift_left_mag_limbs(sa: IntSource<'_>, shift: IntSource<'_>) -> Result<ShiftOut, HeapErr> {
    if shift.len() > 1 {
        return Err(HeapErr::SystemLimit);
    }
    shift_left_u64_limbs(sa, shift.limb(0))
}

fn shift_right_mag_limbs(sa: IntSource<'_>, shift: IntSource<'_>) -> Result<ShiftOut, HeapErr> {
    if shift.len() > 1 {
        return Ok(ShiftOut::Immediate(if sa.is_negative() {
            RawWord::small(-1)
        } else {
            RawWord::small(0)
        }));
    }
    Ok(shift_right_u64_limbs(sa, shift.limb(0)))
}

fn shift_left_u64_limbs(sa: IntSource<'_>, shift: u64) -> Result<ShiftOut, HeapErr> {
    let word_shift_u64 = shift / 64;
    let bit_shift = (shift % 64) as u32;
    let Ok(word_shift) = usize::try_from(word_shift_u64) else {
        return Err(HeapErr::SystemLimit);
    };
    let alen = sa.len();
    let Some(new_len) = alen
        .checked_add(word_shift)
        .and_then(|n| n.checked_add(usize::from(bit_shift != 0)))
    else {
        return Err(HeapErr::SystemLimit);
    };
    if new_len > MAX_BIGINT_LIMBS {
        return Err(HeapErr::SystemLimit);
    }
    let mut out = vec![0u64; new_len];
    if bit_shift == 0 {
        for i in 0..alen {
            out[word_shift + i] = sa.limb(i);
        }
    } else {
        let mut carry = 0u64;
        for i in 0..alen {
            let v = sa.limb(i);
            out[word_shift + i] = (v << bit_shift) | carry;
            carry = v >> (64 - bit_shift);
        }
        out[word_shift + alen] = carry;
    }
    Ok(ShiftOut::Limbs(sa.is_negative(), out))
}

fn shift_right_u64_limbs(sa: IntSource<'_>, shift: u64) -> ShiftOut {
    let word_shift_u64 = shift / 64;
    let bit_shift = (shift % 64) as u32;
    let neg = sa.is_negative();
    let alen = sa.len();

    let Ok(word_shift) = usize::try_from(word_shift_u64) else {
        return ShiftOut::Immediate(if neg {
            RawWord::small(-1)
        } else {
            RawWord::small(0)
        });
    };
    if word_shift >= alen {
        return ShiftOut::Immediate(if neg {
            RawWord::small(-1)
        } else {
            RawWord::small(0)
        });
    }

    let out_len = alen - word_shift;
    let mut out = vec![0u64; out_len];
    let mut dropped_nonzero = false;
    if neg {
        for i in 0..word_shift {
            if sa.limb(i) != 0 {
                dropped_nonzero = true;
                break;
            }
        }
        if bit_shift != 0
            && !dropped_nonzero
            && (sa.limb(word_shift) & ((1u64 << bit_shift) - 1)) != 0
        {
            dropped_nonzero = true;
        }
    }

    if bit_shift == 0 {
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = sa.limb(word_shift + i);
        }
    } else {
        let mut carry = 0u64;
        for i in (0..out_len).rev() {
            let v = sa.limb(word_shift + i);
            out[i] = (v >> bit_shift) | carry;
            carry = v << (64 - bit_shift);
        }
    }

    if neg && dropped_nonzero {
        let mut carry = 1u64;
        for slot in &mut out {
            let (v, c) = (*slot).overflowing_add(carry);
            *slot = v;
            carry = u64::from(c);
            if carry == 0 {
                break;
            }
        }
        if carry != 0 {
            out.push(carry);
        }
    }

    ShiftOut::Limbs(neg, out)
}

// ============================================================================
// Exact IEEE-754 `f64` Conversion & Lossless `BigInt <-> f64` Comparison
// ============================================================================

/// Extracts a 64-bit window of bits `[shift .. shift + 53]` right-aligned at bit 0 from `limbs`.
#[inline]
fn extract_53_bits(limb_at: impl Fn(usize) -> u64, limb_len: usize, shift: usize) -> u64 {
    let word_idx = shift / 64;
    let bit_off = (shift % 64) as u32;
    let lo = if word_idx < limb_len {
        limb_at(word_idx)
    } else {
        0
    };
    if bit_off == 0 {
        lo
    } else {
        let hi = if word_idx + 1 < limb_len {
            limb_at(word_idx + 1)
        } else {
            0
        };
        (lo >> bit_off) | (hi << (64 - bit_off))
    }
}

#[inline]
fn any_low_bit_set(limb_at: impl Fn(usize) -> u64, up_to_bit: usize) -> bool {
    let full_words = up_to_bit / 64;
    let rem_bits = (up_to_bit % 64) as u32;
    for i in 0..full_words {
        if limb_at(i) != 0 {
            return true;
        }
    }
    if rem_bits != 0 {
        let mask = (1u64 << rem_bits) - 1;
        if (limb_at(full_words) & mask) != 0 {
            return true;
        }
    }
    false
}

/// OTP 29 `big_to_double` (`erts/emulator/beam/big.c`): walks `u64` limbs from MSW to LSW
/// performing one IEEE-754 rounded multiply-and-add per limb (`d = d * 2^64 + limb`).
fn int_source_to_f64_inner(
    is_neg: bool,
    len: usize,
    limb_at: impl Fn(usize) -> u64,
) -> Option<f64> {
    if len == 0 {
        return Some(0.0);
    }
    const BASE_F64: f64 = 18_446_744_073_709_551_616.0; // 2^64
    let mut d = 0.0_f64;
    for idx in (0..len).rev() {
        d = d * BASE_F64 + (limb_at(idx) as f64);
        if !d.is_finite() {
            return None;
        }
    }
    Some(if is_neg && d != 0.0 { -d } else { d })
}

fn limbs_to_f64(is_neg: bool, limbs: &[RawWord]) -> Option<f64> {
    int_source_to_f64_inner(is_neg, limbs.len(), |i| limbs.get(i).map_or(0, |w| w.0))
}

/// Converts a `Small` or `HDR_BIG_INT` to `f64`, returning `None` if not an integer
/// or if `|value|` overflows `f64::MAX` (OTP `badarith`).
pub fn bigint_to_f64<'a, 'turn>(read: &TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<f64> {
    if let Some(v) = word.as_small() {
        return Some(v as f64);
    }
    let view = read_bigint_view(read, word)?;
    limbs_to_f64(view.is_negative, view.raw_limbs)
}

/// Converts a `Small` or `HDR_BIG_INT` in `HeapMut` to `f64` (`None` on `> f64::MAX` overflow).
pub fn bigint_to_f64_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Result<Option<f64>, HeapErr> {
    match read_int_in_heap(heap, raw)? {
        IntSource::Small { neg, mag } => {
            let v = if neg { -(mag as f64) } else { mag as f64 };
            Ok(Some(v))
        }
        IntSource::Big { neg, limbs } => Ok(limbs_to_f64(neg, limbs)),
        IntSource::Limbs { neg, limbs } => Ok(int_source_to_f64_inner(neg, limbs.len(), |i| {
            limbs.get(i).copied().unwrap_or(0)
        })),
    }
}

/// Lossless comparison of an arbitrary integer `(neg_n, bit_len_n, limb_at, limb_len)` vs finite `f64`.
#[inline]
fn cmp_int_parts_with_f64(
    neg_n: bool,
    bit_len_n: usize,
    limb_at: impl Fn(usize) -> u64,
    limb_len: usize,
    f: f64,
) -> Ordering {
    if f.is_nan() {
        return Ordering::Less;
    }
    if bit_len_n == 0 {
        return if f == 0.0 {
            Ordering::Equal
        } else if f > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if f == 0.0 {
        return if neg_n {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let bits = f.to_bits();
    let neg_f = (bits >> 63) != 0;
    if neg_n != neg_f {
        return if neg_n {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    let biased_exp = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & ((1u64 << 52) - 1);

    let mag_ord = if biased_exp == 0x7FF {
        Ordering::Less
    } else if biased_exp == 0 {
        // Subnormal: `0 < |f| < 1 <= |N|`
        Ordering::Greater
    } else {
        let unbiased_exp = biased_exp - 1023;
        if unbiased_exp < 0 {
            Ordering::Greater
        } else {
            let exp = unbiased_exp as usize;
            let n_msb = bit_len_n - 1;
            if n_msb != exp {
                n_msb.cmp(&exp)
            } else {
                let mant = (1u64 << 52) | frac;
                if exp <= 52 {
                    let k = 52 - exp;
                    (limb_at(0) << k).cmp(&mant)
                } else {
                    let s = exp - 52;
                    let top_n = extract_53_bits(&limb_at, limb_len, s);
                    match top_n.cmp(&mant) {
                        Ordering::Less => Ordering::Less,
                        Ordering::Greater => Ordering::Greater,
                        Ordering::Equal => {
                            if any_low_bit_set(&limb_at, s) {
                                Ordering::Greater
                            } else {
                                Ordering::Equal
                            }
                        }
                    }
                }
            }
        }
    };

    if neg_n { mag_ord.reverse() } else { mag_ord }
}

/// Lossless `i64 <-> f64` comparison without `2^53` rounding loss.
#[inline]
pub(crate) fn cmp_i64_f64_lossless(i: i64, f: f64) -> Ordering {
    let mag = i.unsigned_abs();
    let bit_len = if mag == 0 {
        0
    } else {
        64 - mag.leading_zeros() as usize
    };
    cmp_int_parts_with_f64(
        i < 0,
        bit_len,
        |idx| if idx == 0 { mag } else { 0 },
        usize::from(mag != 0),
        f,
    )
}

/// Lossless `BigInt <-> f64` comparison without `2^53` or `> 2^1024` rounding loss.
#[inline]
pub(crate) fn cmp_bigint_f64(is_neg: bool, limbs: &[RawWord], f: f64) -> Ordering {
    let len = limbs.len();
    let Some(&top_w) = limbs.last() else {
        return cmp_i64_f64_lossless(0, f);
    };
    let bit_len = (len - 1) * 64 + (64 - top_w.0.leading_zeros() as usize);
    cmp_int_parts_with_f64(
        is_neg,
        bit_len,
        |idx| limbs.get(idx).map_or(0, |w| w.0),
        len,
        f,
    )
}

// ============================================================================
// Shared Crate-Internal Arbitrary-Precision `OwnedBigInt` (`ets_full` & `DirectMatchSpec`)
// ============================================================================

pub(crate) trait RawWordSink {
    fn len(&self) -> usize;
    fn push_word(&mut self, w: RawWord);
}

impl<A: core::alloc::Allocator> RawWordSink for Vec<RawWord, A> {
    #[inline(always)]
    fn len(&self) -> usize {
        Vec::len(self)
    }

    #[inline(always)]
    fn push_word(&mut self, w: RawWord) {
        self.push(w);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OwnedBigInt {
    pub neg: bool,
    pub limbs: Vec<u64>,
}

impl OwnedBigInt {
    #[inline]
    pub(crate) fn zero() -> Self {
        Self {
            neg: false,
            limbs: Vec::new(),
        }
    }

    pub(crate) fn normalized(neg: bool, mut limbs: Vec<u64>) -> Self {
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        let neg = if limbs.is_empty() { false } else { neg };
        Self { neg, limbs }
    }

    pub(crate) fn from_i64(v: i64) -> Self {
        Self::normalized(v < 0, vec![v.unsigned_abs()])
    }

    pub(crate) fn to_num(&self) -> num_bigint::BigInt {
        let digits: Vec<u32> = self
            .limbs
            .iter()
            .flat_map(|&l| [l as u32, (l >> 32) as u32])
            .collect();
        let sign = if self.neg {
            num_bigint::Sign::Minus
        } else {
            num_bigint::Sign::Plus
        };
        num_bigint::BigInt::from_biguint(sign, num_bigint::BigUint::new(digits))
    }

    pub(crate) fn from_num(n: &num_bigint::BigInt) -> Self {
        let (sign, limbs) = n.to_u64_digits();
        Self::normalized(sign == num_bigint::Sign::Minus, limbs)
    }

    pub(crate) fn from_compare_source<'a, S: crate::compare::CompareSource<'a>>(
        src: S,
        w: RawWord,
    ) -> Option<Self> {
        if let Some(v) = w.as_small() {
            return Some(if v == 0 {
                Self::zero()
            } else {
                Self {
                    neg: v < 0,
                    limbs: vec![v.unsigned_abs()],
                }
            });
        }
        let tail = src.object_tail(w, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return None;
        }
        let len = RawWord::header_payload(hdr);
        if len == 0 {
            return None;
        }
        let limbs: Vec<u64> = tail.get(1..1 + len)?.iter().map(|rw| rw.0).collect();
        Some(Self::normalized(RawWord::big_int_is_negative(hdr), limbs))
    }

    #[inline(always)]
    pub(crate) fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    #[inline(always)]
    fn as_source(&self) -> IntSource<'_> {
        IntSource::Limbs {
            neg: self.neg,
            limbs: &self.limbs,
        }
    }

    pub(crate) fn cmp_val(&self, other: &Self) -> Ordering {
        if self.neg != other.neg {
            return if self.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let mag = cmp_mag_u64(&self.limbs, &other.limbs);
        if self.neg { mag.reverse() } else { mag }
    }

    pub(crate) fn neg_val(&self) -> Self {
        if self.is_zero() {
            Self::zero()
        } else {
            Self {
                neg: !self.neg,
                limbs: self.limbs.clone(),
            }
        }
    }

    pub(crate) fn add_signed(&self, other: &Self) -> Result<Self, HeapErr> {
        let (neg, limbs) =
            add_signed_sources(self.neg, self.as_source(), other.neg, other.as_source());
        let out = Self::normalized(neg, limbs);
        if out.limbs.len() > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        Ok(out)
    }

    pub(crate) fn sub_signed(&self, other: &Self) -> Result<Self, HeapErr> {
        let (neg, limbs) =
            add_signed_sources(self.neg, self.as_source(), !other.neg, other.as_source());
        let out = Self::normalized(neg, limbs);
        if out.limbs.len() > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        Ok(out)
    }

    pub(crate) fn mul_signed(&self, other: &Self) -> Result<Self, HeapErr> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        let alen = self.limbs.len();
        let blen = other.limbs.len();
        if alen.saturating_add(blen) > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        let mut prod = vec![0u64; alen + blen];
        for (i, &ai) in self.limbs.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &bj) in other.limbs.iter().enumerate() {
                let acc = (ai as u128) * (bj as u128) + (prod[i + j] as u128) + carry;
                prod[i + j] = acc as u64;
                carry = acc >> 64;
            }
            prod[i + blen] = carry as u64;
        }
        Ok(Self::normalized(self.neg ^ other.neg, prod))
    }

    pub(crate) fn div_rem_signed(&self, other: &Self) -> Option<(Self, Self)> {
        if other.is_zero() {
            return None;
        }
        if self.is_zero() {
            return Some((Self::zero(), Self::zero()));
        }
        match cmp_mag_u64(&self.limbs, &other.limbs) {
            Ordering::Less => Some((Self::zero(), self.clone())),
            Ordering::Equal => Some((
                Self {
                    neg: self.neg ^ other.neg,
                    limbs: vec![1],
                },
                Self::zero(),
            )),
            Ordering::Greater => {
                let (q_limbs, r_limbs) = if other.limbs.len() == 1 {
                    div_rem_u64(&self.limbs, other.limbs[0])
                } else {
                    div_rem_knuth_d(&self.limbs, &other.limbs)
                };
                Some((
                    Self::normalized(self.neg ^ other.neg, q_limbs),
                    Self::normalized(self.neg, r_limbs),
                ))
            }
        }
    }

    pub(crate) fn bitwise_op(&self, other: &Self, op: BitOp) -> Result<Self, HeapErr> {
        let sa = self.as_source();
        let sb = other.as_source();
        let fz_a = first_nonzero_limb(sa);
        let fz_b = first_nonzero_limb(sb);
        let sign_a = if self.neg { u64::MAX } else { 0 };
        let sign_b = if other.neg { u64::MAX } else { 0 };
        let len = sa.len().max(sb.len());
        let mut out = Vec::with_capacity(len + 1);
        for i in 0..len {
            out.push(op.apply(tc_limb(sa, fz_a, i), tc_limb(sb, fz_b, i)));
        }
        let out_sign = op.apply(sign_a, sign_b);
        if out_sign == 0 {
            Ok(Self::normalized(false, out))
        } else {
            let mut carry = 1u64;
            for slot in &mut out {
                let (v, c) = (!*slot).overflowing_add(carry);
                *slot = v;
                carry = u64::from(c);
            }
            if carry != 0 {
                out.push(carry);
            }
            let norm = Self::normalized(true, out);
            if norm.limbs.len() > MAX_BIGINT_LIMBS {
                return Err(HeapErr::SystemLimit);
            }
            Ok(norm)
        }
    }

    pub(crate) fn bnot_val(&self) -> Result<Self, HeapErr> {
        let (neg, limbs) = add_signed_sources(
            self.neg,
            self.as_source(),
            false,
            IntSource::Small { neg: false, mag: 1 },
        );
        let norm = Self::normalized(!neg, limbs);
        if norm.limbs.len() > MAX_BIGINT_LIMBS {
            return Err(HeapErr::SystemLimit);
        }
        Ok(norm)
    }

    pub(crate) fn to_f64(&self) -> Option<f64> {
        int_source_to_f64_inner(self.neg, self.limbs.len(), |i| {
            self.limbs.get(i).copied().unwrap_or(0)
        })
    }

    pub(crate) fn try_as_small(&self) -> Option<RawWord> {
        if self.limbs.is_empty() {
            return Some(RawWord::small(0));
        }
        if self.limbs.len() == 1 {
            let mag = self.limbs[0];
            if !self.neg && mag <= SMALL_MAX as u64 {
                return Some(RawWord::small(mag as i64));
            }
            if self.neg && mag <= SMALL_MIN.unsigned_abs() {
                return Some(RawWord::small((mag as i64).wrapping_neg()));
            }
        }
        None
    }

    pub(crate) fn alloc_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        if let Some(s) = self.try_as_small() {
            return s;
        }
        from_sign_and_limbs(heap, self.neg, &self.limbs)
    }

    pub(crate) fn alloc_in_words(&self, words: &mut impl RawWordSink, space: usize) -> RawWord {
        if let Some(s) = self.try_as_small() {
            return s;
        }
        let idx = words.len();
        words.push_word(RawWord::big_int_header(self.neg, self.limbs.len()));
        for &l in &self.limbs {
            words.push_word(RawWord(l));
        }
        RawWord::direct(TAG_BOXED, space, idx)
    }
}

#[cfg(test)]
mod p10_mul_tests {
    use super::*;
    use crate::region::RegionOwner;

    #[test]
    fn scalar_in_place_and_karatsuba_match_schoolbook_across_boundaries() {
        let mut owner = RegionOwner::with_capacity(65_536, 1024);
        owner
            .with_heap_mut(|heap| {
                // Edge case: `+(1 << 60) * -1 == SMALL_MIN` must normalize back to `Small`.
                let pos_2p60 = from_u64(heap, 1u64 << 60);
                assert_eq!(pos_2p60.tag(), TAG_BOXED);
                let prod_smin = bigint_mul(heap, pos_2p60, RawWord::small(-1)).unwrap();
                assert_eq!(prod_smin, RawWord::small(SMALL_MIN));

                // Scalar fast path with carry-out word into `heap.young`.
                let a_limbs: Vec<u64> = (0..12).map(|i| u64::MAX - i * 17).collect();
                let a = from_sign_and_limbs(heap, false, &a_limbs);
                let p = bigint_mul(heap, a, RawWord::small(1_000_000_007)).unwrap();
                let expected = mul_schoolbook_u64(&a_limbs, &[1_000_000_007]);
                let p_expected = from_sign_and_limbs(heap, false, &expected);
                assert!(crate::compare::beam_eq_exact_in_heap(heap, p, p_expected));

                // Karatsuba (`>= 40` limbs): balanced (55x55), asymmetric (95x45), unbalanced (130x42).
                for (na, nb) in [(55usize, 55usize), (95, 45), (130, 42)] {
                    let la: Vec<u64> = (0..na)
                        .map(|i| (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
                        .collect();
                    let lb: Vec<u64> = (0..nb)
                        .map(|i| (i as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9) | 1)
                        .collect();
                    let wa = from_sign_and_limbs(heap, true, &la);
                    let wb = from_sign_and_limbs(heap, false, &lb);
                    let got = bigint_mul(heap, wa, wb).unwrap();
                    let ref_limbs = mul_schoolbook_u64(&la, &lb);
                    let want = from_sign_and_limbs(heap, true, &ref_limbs);
                    assert!(
                        crate::compare::beam_eq_exact_in_heap(heap, got, want),
                        "Karatsuba mismatch for ({na}, {nb})"
                    );
                }
            })
            .unwrap();
    }
}
