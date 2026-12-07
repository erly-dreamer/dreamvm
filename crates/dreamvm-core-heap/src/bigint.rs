//! Inline generational `BigInt` (`HDR_BIG_INT`: `0` `ColdSlot`s) with mandatory OTP
//! canonical `Small` (`i61`) normalization, base-`2^64` arithmetic, Erlang truncated
//! `div`/`rem`, infinite sign-extended two's-complement bitwise ops, correctly rounded
//! IEEE-754 `f64` conversion, and exact `BigInt <-> f64` comparison.

use core::cmp::Ordering;
use core::hint::cold_path;
use std::cell::RefCell;

use dreamvm_core_word::{
    BrandWord, ERR_SENTINEL_TAG, HDR_BIG_INT, HDR_SUBTAG_MASK, RawWord, SMALL_MAX, SMALL_MIN,
    SPACE_YOUNG, TAG_BOXED, TAG_MASK,
};

use crate::region::{HeapErr, HeapMut, TurnRead};

pub use num_bigint::BigInt;

// OTP's BIG_ARITY_MAX (erl_term.h) bounds normalized arithmetic results in
// native digits. DREAM stores 64-bit limbs even on a 32-bit target.
const MAX_BIGINT_BITS: usize = if cfg!(target_pointer_width = "64") {
    65_535 * 64
} else {
    131_071 * 32
};
const MAX_BIGINT_LIMBS: usize = MAX_BIGINT_BITS.div_ceil(64);

fn check_magnitude_size(len: usize, high: u64) -> Result<(), HeapErr> {
    if len > MAX_BIGINT_LIMBS
        || (len == MAX_BIGINT_LIMBS
            && (high.leading_zeros() as usize) < MAX_BIGINT_LIMBS * 64 - MAX_BIGINT_BITS)
    {
        return Err(HeapErr::SystemLimit);
    }
    Ok(())
}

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

    /// Returns the limb at the zero-based index, least significant first.
    ///
    /// # Panics
    ///
    /// Panics if `idx >= self.limb_count()`.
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

    /// The value as a [`BigInt`].
    #[must_use]
    pub fn to_bigint(&self) -> BigInt {
        OwnedBigInt::normalized(self.is_negative, self.to_limbs_vec()).to_num()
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
    view_bigint_tail(read.object_slice(word.raw(), TAG_BOXED)?)
}

/// Reads a `BigIntView<'a>` from `HeapMut` if `raw` points to a canonical `HDR_BIG_INT`.
#[inline]
pub fn view_bigint_in_heap<'a>(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<BigIntView<'a>> {
    heap.object_tail(raw, TAG_BOXED).and_then(view_bigint_tail)
}

#[inline(always)]
fn view_bigint_tail(tail: &[RawWord]) -> Option<BigIntView<'_>> {
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let limb_count = RawWord::header_payload(hdr);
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
    let view = heap
        .object_tail(raw, TAG_BOXED)
        .and_then(view_bigint_tail)
        .ok_or(HeapErr::BadArg)?;
    Ok(IntSource::Big {
        neg: view.is_negative,
        limbs: view.raw_limbs,
    })
}

/// Allocates a canonical integer (`RawWord::small` if within `i61`, otherwise `HDR_BIG_INT`).
/// Fallible producers must establish their magnitude limit before calling this constructor.
#[inline]
pub fn from_sign_and_limbs(heap: &mut HeapMut<'_>, is_negative: bool, limbs: &[u64]) -> RawWord {
    let trimmed = trim_u64(limbs);
    let len = trimmed.len();
    if len == 0 {
        return RawWord::small(0);
    }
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

fn box_arithmetic_result(
    heap: &mut HeapMut<'_>,
    neg: bool,
    limbs: &[u64],
) -> Result<RawWord, HeapErr> {
    let limbs = trim_u64(limbs);
    check_magnitude_size(limbs.len(), limbs.last().copied().unwrap_or(0))?;
    Ok(from_sign_and_limbs(heap, neg, limbs))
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

/// Extracts a `u64` from `Small` or 1-limb `BigInt` if it fits in `u64`.
pub fn to_u64_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<u64> {
    let src = read_int_in_heap(heap, raw).ok()?;
    if src.is_zero() {
        return Some(0);
    }
    (src.len() == 1 && !src.is_negative()).then(|| src.limb(0))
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

/// Packs a cold bigint result into a scalar, using the BIF error sentinel tag.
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
            code if code == HeapErr::BadArity as u8 => HeapErr::BadArity,
            code if code == HeapErr::BadMap as u8 => HeapErr::BadMap,
            code if code == HeapErr::BadKey as u8 => HeapErr::BadKey,
            code if code == HeapErr::SystemLimit as u8 => HeapErr::SystemLimit,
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

/// Exposes the scalar addition path for inspection with `--emit=asm`.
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
        box_arithmetic_result(heap, neg, &limbs)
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
        box_arithmetic_result(heap, neg, &limbs)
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
        box_arithmetic_result(heap, !sa.is_negative(), &limbs)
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
        box_arithmetic_result(heap, false, &limbs)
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

/// The shortest operand length eligible for Karatsuba multiplication.
const KARATSUBA_THRESHOLD: usize = 32;

/// Maximum idle capacity (`2 MiB`) retained in thread-local scratch after a
/// normal return.
const MAX_RETAINED_KARATSUBA_SCRATCH_WORDS: usize = 262_144;

thread_local! {
    static KARATSUBA_WORKSPACE: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

// A warmed workspace can be reused without allocation. Growth and reentrant
// calls may allocate.
fn with_karatsuba_workspace<R>(need: usize, f: impl FnOnce(&mut [u64]) -> R) -> R {
    KARATSUBA_WORKSPACE.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            if buf.len() < need {
                buf.resize(need, 0);
            }
            let out = f(&mut buf[..need]);
            if buf.capacity() > MAX_RETAINED_KARATSUBA_SCRATCH_WORDS {
                *buf = Vec::new();
            }
            out
        } else {
            let mut fallback = vec![0u64; need];
            f(&mut fallback)
        }
    })
}

#[cold]
#[inline(never)]
fn bigint_mul_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        if let (Some(va), Some(vb)) = (a.as_small(), b.as_small()) {
            // `(±2^60) * (±2^60) = ±2^120`, strictly inside `i128`.
            return Ok(from_i128(heap, (va as i128) * (vb as i128)));
        }
        let (neg, alen, blen) = {
            let sa = read_int_in_heap(heap, a)?;
            let sb = read_int_in_heap(heap, b)?;
            if sa.is_zero() || sb.is_zero() {
                return Ok(RawWord::small(0));
            }
            (sa.is_negative() ^ sb.is_negative(), sa.len(), sb.len())
        };
        if alen.saturating_add(blen) > MAX_BIGINT_LIMBS + 1 {
            return Err(HeapErr::SystemLimit);
        }

        // Dedicated 1-limb scalar fast path (`BigInt * Small` / `BigInt * 1-limb BigInt`):
        // writes directly into Young when it has headroom.
        if blen == 1 {
            let scalar = read_int_in_heap(heap, b)?.limb(0);
            return mul_bigint_by_u64_in_place(heap, neg, a, alen, scalar);
        }
        if alen == 1 {
            let scalar = read_int_in_heap(heap, a)?.limb(0);
            return mul_bigint_by_u64_in_place(heap, neg, b, blen, scalar);
        }

        let (long_raw, long_len, short_raw, short_len) = if alen >= blen {
            (a, alen, b, blen)
        } else {
            (b, blen, a, alen)
        };

        // Direct in-place `heap.young` schoolbook fast path (`2..KARATSUBA_THRESHOLD` limbs):
        // zero `Vec<u64>` allocations and zero thread-local borrows!
        if short_len < KARATSUBA_THRESHOLD
            && long_len + short_len < MAX_BIGINT_LIMBS
            && let Some(res) =
                try_mul_schoolbook_in_young(heap, neg, long_raw, long_len, short_raw, short_len)
        {
            return Ok(res);
        }

        let scratch_len = mul_scratch_words(long_len, short_len);
        let total_ws = long_len + short_len + (long_len + short_len) + scratch_len;
        with_karatsuba_workspace(total_ws, |ws| {
            let (a_buf, r1) = ws.split_at_mut(long_len);
            let (b_buf, r2) = r1.split_at_mut(short_len);
            let (prod_buf, scratch) = r2.split_at_mut(long_len + short_len);
            {
                let sl = read_int_in_heap(heap, long_raw).expect("validated long BigInt");
                let ss = read_int_in_heap(heap, short_raw).expect("validated short BigInt");
                copy_int_source_to_u64(sl, a_buf);
                copy_int_source_to_u64(ss, b_buf);
            }
            mul_limbs_into(prod_buf, a_buf, b_buf, scratch);
            box_arithmetic_result(heap, neg, prod_buf)
        })
    })())
}

#[inline]
fn copy_int_source_to_u64(src: IntSource<'_>, dst: &mut [u64]) {
    match src {
        IntSource::Big { limbs, .. } => {
            for (slot, &w) in dst.iter_mut().zip(limbs.iter()) {
                *slot = w.0;
            }
        }
        IntSource::Limbs { limbs, .. } => dst.copy_from_slice(limbs),
        IntSource::Small { mag, .. } => {
            if let Some(first) = dst.first_mut() {
                *first = mag;
            }
        }
    }
}

/// Multiplies a `BigInt` by a nonzero `u64`. With Young headroom and a direct
/// source, limbs go straight to the result. Otherwise, the workspace stages
/// them before boxing.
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
            dreamvm_core_word::SPACE_OLD => heap.old,
            dreamvm_core_word::SPACE_LITERAL => heap.lit.newest(heap.lit_upgrade.as_ref()),
            _ => &[],
        };
        let a_idx = a_raw.ptr_index();
        if let Some(a_limbs) = src_space.get(a_idx + 1..a_idx + 1 + alen)
            && let Some(dst) = young_free.get_mut(..max_words)
            && let Some((hdr_slot, body_and_carry)) = dst.split_first_mut()
            && let Some((carry_slot, body)) = body_and_carry.split_last_mut()
        {
            let s128 = scalar as u128;
            let mut carry = 0u128;
            for (dst_slot, &a_w) in body.iter_mut().zip(a_limbs.iter()) {
                let prod = (a_w.0 as u128) * s128 + carry;
                *dst_slot = RawWord(prod as u64);
                carry = prod >> 64;
            }
            let out_len = if carry != 0 {
                *carry_slot = RawWord(carry as u64);
                alen + 1
            } else {
                alen
            };
            let top_limb = if carry != 0 {
                carry as u64
            } else {
                body.last().map_or(0, |w| w.0)
            };
            check_magnitude_size(out_len, top_limb)?;
            // Edge case: `+(1 << 60) * -1 == SMALL_MIN` must normalize back to `Small`.
            if out_len == 1
                && let Some(&first_w) = body.first()
            {
                let mag = first_w.0;
                if !neg && mag <= SMALL_MAX as u64 {
                    return Ok(RawWord::small(mag as i64));
                }
                if neg && mag <= SMALL_MIN.unsigned_abs() {
                    return Ok(RawWord::small((mag as i64).wrapping_neg()));
                }
            }
            *hdr_slot = RawWord::big_int_header(neg, out_len);
            heap.young_top = top + 1 + out_len;
            return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
        }
    }

    // Cold fallback when `young` lacks headroom or `a_raw` sits in `OverflowScratch`:
    // use the same reusable workspace as the general multiplier.
    with_karatsuba_workspace(alen + 1, |out| {
        let sa = read_int_in_heap(heap, a_raw).expect("validated BigInt source");
        let Some((carry_slot, body)) = out.split_last_mut() else {
            return Err(HeapErr::BadArg);
        };
        let s128 = scalar as u128;
        let mut carry = 0u128;
        for (i, slot) in body.iter_mut().enumerate() {
            let p = (sa.limb(i) as u128) * s128 + carry;
            *slot = p as u64;
            carry = p >> 64;
        }
        *carry_slot = carry as u64;
        box_arithmetic_result(heap, neg, out)
    })
}

/// Writes `long * short` (`2 <= short_len < KARATSUBA_THRESHOLD`) directly into `heap.young`
/// when `young` has headroom, avoiding any intermediate `Vec<u64>` copy.
fn try_mul_schoolbook_in_young(
    heap: &mut HeapMut<'_>,
    neg: bool,
    long_raw: RawWord,
    alen: usize,
    short_raw: RawWord,
    blen: usize,
) -> Option<RawWord> {
    if !long_raw.is_direct_ptr() || !short_raw.is_direct_ptr() {
        return None;
    }
    let top = heap.young_top;
    let prod_max = alen + blen;
    let end = top.checked_add(1 + prod_max)?;
    if end > heap.young.len() {
        return None;
    }
    let (young_init, young_free) = heap.young.split_at_mut(top);
    let space_of = |w: RawWord| -> &[RawWord] {
        match w.ptr_space() {
            dreamvm_core_word::SPACE_YOUNG => young_init,
            dreamvm_core_word::SPACE_OLD => heap.old,
            dreamvm_core_word::SPACE_LITERAL => heap.lit.newest(heap.lit_upgrade.as_ref()),
            _ => &[],
        }
    };
    let l_idx = long_raw.ptr_index();
    let s_idx = short_raw.ptr_index();
    let long = space_of(long_raw).get(l_idx + 1..l_idx + 1 + alen)?;
    let short = space_of(short_raw).get(s_idx + 1..s_idx + 1 + blen)?;
    let (&b0_w, short_rest) = short.split_first()?;
    let dst_block = young_free.get_mut(..1 + prod_max)?;
    let (hdr_slot, prod) = dst_block.split_first_mut()?;

    {
        let (first_row_plus, upper_zero) = prod.split_at_mut_checked(alen + 1)?;
        let (c0_slot, first_row) = first_row_plus.split_last_mut()?;
        let b0 = b0_w.0 as u128;
        if b0 == 0 {
            first_row_plus.fill(RawWord(0));
        } else {
            let mut carry = 0u128;
            for (slot, &aw) in first_row.iter_mut().zip(long.iter()) {
                let acc = (aw.0 as u128) * b0 + carry;
                *slot = RawWord(acc as u64);
                carry = acc >> 64;
            }
            *c0_slot = RawWord(carry as u64);
        }
        upper_zero.fill(RawWord(0));
    }

    for (step, &bw) in short_rest.iter().enumerate() {
        let bj = bw.0 as u128;
        if bj == 0 {
            continue;
        }
        let j = step + 1;
        if let Some(win) = prod.get_mut(j..=j + alen)
            && let Some((carry_slot, row)) = win.split_last_mut()
        {
            let mut carry = 0u128;
            for (slot, &aw) in row.iter_mut().zip(long.iter()) {
                let acc = (aw.0 as u128) * bj + (slot.0 as u128) + carry;
                *slot = RawWord(acc as u64);
                carry = acc >> 64;
            }
            *carry_slot = RawWord(carry as u64);
        }
    }

    let mut trimmed: &[RawWord] = prod;
    while let Some((&last, rest)) = trimmed.split_last() {
        if last.0 != 0 {
            break;
        }
        trimmed = rest;
    }
    let out_len = trimmed.len();
    if out_len == 0 {
        return Some(RawWord::small(0));
    }
    *hdr_slot = RawWord::big_int_header(neg, out_len);
    heap.young_top = top + 1 + out_len;
    Some(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top))
}

fn mul_schoolbook_into(out: &mut [u64], long: &[u64], short: &[u64]) {
    let alen = long.len();
    let blen = short.len();
    let Some((&b0_u, short_rest)) = short.split_first() else {
        out.fill(0);
        return;
    };
    let Some(prod) = out.get_mut(..alen + blen) else {
        return;
    };
    if let Some((first_row_plus, upper_zero)) = prod.split_at_mut_checked(alen + 1)
        && let Some((c0_slot, first_row)) = first_row_plus.split_last_mut()
    {
        let b0 = b0_u as u128;
        if b0 == 0 {
            first_row_plus.fill(0);
        } else {
            let mut carry = 0u128;
            for (slot, &au) in first_row.iter_mut().zip(long.iter()) {
                let acc = (au as u128) * b0 + carry;
                *slot = acc as u64;
                carry = acc >> 64;
            }
            *c0_slot = carry as u64;
        }
        upper_zero.fill(0);
    }

    for (step, &bj_u) in short_rest.iter().enumerate() {
        let bj = bj_u as u128;
        if bj == 0 {
            continue;
        }
        let j = step + 1;
        if let Some(win) = prod.get_mut(j..=j + alen)
            && let Some((carry_slot, dst)) = win.split_last_mut()
        {
            let mut carry = 0u128;
            for (slot, &au) in dst.iter_mut().zip(long.iter()) {
                let acc = (au as u128) * bj + (*slot as u128) + carry;
                *slot = acc as u64;
                carry = acc >> 64;
            }
            *carry_slot = carry as u64;
        }
    }
}

#[cfg(test)]
fn mul_schoolbook_u64(long: &[u64], short: &[u64]) -> Vec<u64> {
    let mut prod = vec![0u64; long.len() + short.len()];
    mul_schoolbook_into(&mut prod, long, short);
    prod
}

fn trim_u64(mut s: &[u64]) -> &[u64] {
    while let Some((&0, rest)) = s.split_last() {
        s = rest;
    }
    s
}

/// Writes `a + b` into `dst` (precondition: `dst.len() > a.len().max(b.len())`), returning
/// the written length (`len` or `len + 1`).
#[inline]
fn add_slices_into_u64(dst: &mut [u64], a: &[u64], b: &[u64]) -> usize {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let len = long.len();
    let Some(win) = dst.get_mut(..len + 1) else {
        return 0;
    };
    let Some((carry_slot, body)) = win.split_last_mut() else {
        return 0;
    };
    let Some((body_lo, body_hi)) = body.split_at_mut_checked(short.len()) else {
        return 0;
    };
    let Some((long_lo, long_hi)) = long.split_at_checked(short.len()) else {
        return 0;
    };
    let mut carry = 0u64;
    for ((slot, &la), &lb) in body_lo.iter_mut().zip(long_lo.iter()).zip(short.iter()) {
        let (s1, c1) = la.overflowing_add(lb);
        let (s2, c2) = s1.overflowing_add(carry);
        *slot = s2;
        carry = u64::from(c1) + u64::from(c2);
    }
    for (slot, &la) in body_hi.iter_mut().zip(long_hi.iter()) {
        let (s, c) = la.overflowing_add(carry);
        *slot = s;
        carry = u64::from(c);
    }
    if carry != 0 {
        *carry_slot = carry;
        len + 1
    } else {
        len
    }
}

fn add_at_offset_u64(dst: &mut [u64], src: &[u64], offset: usize) {
    let Some(tail) = dst.get_mut(offset..) else {
        return;
    };
    let Some((body, rest)) = tail.split_at_mut_checked(src.len()) else {
        return;
    };
    let mut carry = 0u64;
    for (slot, &val) in body.iter_mut().zip(src.iter()) {
        let (s1, c1) = (*slot).overflowing_add(val);
        let (s2, c2) = s1.overflowing_add(carry);
        *slot = s2;
        carry = u64::from(c1) + u64::from(c2);
    }
    for slot in rest.iter_mut() {
        if carry == 0 {
            break;
        }
        let (s, c) = (*slot).overflowing_add(carry);
        *slot = s;
        carry = u64::from(c);
    }
}

fn sub_in_place_u64(dst: &mut [u64], src: &[u64]) {
    let Some((body, rest)) = dst.split_at_mut_checked(src.len()) else {
        return;
    };
    let mut borrow = 0u64;
    for (slot, &val) in body.iter_mut().zip(src.iter()) {
        let (d1, b1) = (*slot).overflowing_sub(val);
        let (d2, b2) = d1.overflowing_sub(borrow);
        *slot = d2;
        borrow = u64::from(b1) + u64::from(b2);
    }
    for slot in rest.iter_mut() {
        if borrow == 0 {
            break;
        }
        let (d, b) = (*slot).overflowing_sub(borrow);
        *slot = d;
        borrow = u64::from(b);
    }
}

/// Upper bound on scratch `u64` words required by `mul_limbs_into` for balanced Karatsuba
/// of max length `n`.
#[inline]
fn karatsuba_scratch_bound(mut n: usize) -> usize {
    let mut total = 0usize;
    while n >= KARATSUBA_THRESHOLD {
        let m = n.div_ceil(2);
        total += 4 * m + 4;
        n = m + 1;
    }
    total
}

/// Scratch bound for `mul_limbs_into` given `long_len >= short_len`.
#[inline]
fn mul_scratch_words(long_len: usize, short_len: usize) -> usize {
    if short_len < KARATSUBA_THRESHOLD {
        0
    } else if long_len >= short_len.saturating_mul(2) {
        2 * short_len + karatsuba_scratch_bound(short_len)
    } else {
        karatsuba_scratch_bound(long_len)
    }
}

/// Writes `a * b` without allocating. The caller provides at least
/// `a.len() + b.len()` output words and scratch for the normalized operand lengths.
fn mul_limbs_into(out: &mut [u64], a: &[u64], b: &[u64], scratch: &mut [u64]) {
    debug_assert!(out.len() >= a.len() + b.len());
    let Some(out) = out.get_mut(..a.len() + b.len()) else {
        return;
    };
    let a = trim_u64(a);
    let b = trim_u64(b);
    if a.is_empty() || b.is_empty() {
        out.fill(0);
        return;
    }
    let prod_len = a.len() + b.len();
    let Some((out, trailing_zero)) = out.split_at_mut_checked(prod_len) else {
        return;
    };
    trailing_zero.fill(0);
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let alen = long.len();
    let blen = short.len();
    debug_assert!(scratch.len() >= mul_scratch_words(alen, blen));
    if blen < KARATSUBA_THRESHOLD {
        mul_schoolbook_into(out, long, short);
        return;
    }

    // Unbalanced operands: chunk `long` into `blen`-sized pieces so each piece is balanced.
    if alen >= blen.saturating_mul(2) {
        out.fill(0);
        let Some((partial, rem_scratch)) = scratch.split_at_mut_checked(2 * blen) else {
            return;
        };
        let mut off = 0usize;
        while let Some(rem_long) = long.get(off..) {
            if rem_long.is_empty() {
                break;
            }
            let chunk = rem_long.get(..blen).unwrap_or(rem_long);
            let plen = chunk.len() + blen;
            if let Some(p_slice) = partial.get_mut(..plen) {
                mul_limbs_into(p_slice, chunk, short, rem_scratch);
                add_at_offset_u64(out, trim_u64(p_slice), off);
            }
            off += chunk.len();
        }
        return;
    }

    let m = alen.div_ceil(2);
    let Some((a_lo, a_hi)) = long.split_at_checked(m) else {
        return;
    };
    let (b_lo, b_hi) = short.split_at_checked(m).unwrap_or((short, &[]));

    // Compute `z0 = a_lo * b_lo` and `z2 = a_hi * b_hi` directly into disjoint halves of `out`!
    let z0_cap = a_lo.len() + b_lo.len();
    if !b_hi.is_empty() {
        let Some((z0_dst, z2_dst)) = out.split_at_mut_checked(2 * m) else {
            return;
        };
        mul_limbs_into(z0_dst, a_lo, b_lo, scratch);
        mul_limbs_into(z2_dst, a_hi, b_hi, scratch);
    } else if let Some((z0_dst, hi_zero)) = out.split_at_mut_checked(z0_cap) {
        mul_limbs_into(z0_dst, a_lo, b_lo, scratch);
        hi_zero.fill(0);
    }

    let Some((sa_buf, s1)) = scratch.split_at_mut_checked(m + 1) else {
        return;
    };
    let Some((sb_buf, s2)) = s1.split_at_mut_checked(m + 1) else {
        return;
    };
    let sa_len = add_slices_into_u64(sa_buf, a_lo, a_hi);
    let sb_len = add_slices_into_u64(sb_buf, b_lo, b_hi);
    let z1_len = sa_len + sb_len;
    let Some((z1_buf, rem_scratch)) = s2.split_at_mut_checked(2 * m + 2) else {
        return;
    };
    let Some(z1) = z1_buf.get_mut(..z1_len) else {
        return;
    };
    let (Some(sa_in), Some(sb_in)) = (sa_buf.get(..sa_len), sb_buf.get(..sb_len)) else {
        return;
    };
    mul_limbs_into(z1, sa_in, sb_in, rem_scratch);

    if !b_hi.is_empty() {
        if let Some((z0_part, z2_part)) = out.split_at_checked(2 * m) {
            sub_in_place_u64(z1, trim_u64(z0_part));
            sub_in_place_u64(z1, trim_u64(z2_part));
        }
    } else if let Some(z0_part) = out.get(..z0_cap) {
        sub_in_place_u64(z1, trim_u64(z0_part));
    }

    add_at_offset_u64(out, trim_u64(z1), m);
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

fn bitwise_limbs(sa: IntSource<'_>, sb: IntSource<'_>, op: BitOp) -> (bool, Vec<u64>) {
    let fz_a = if sa.is_negative() {
        first_nonzero_limb(sa)
    } else {
        0
    };
    let fz_b = if sb.is_negative() {
        first_nonzero_limb(sb)
    } else {
        0
    };
    let sign_a = if sa.is_negative() { u64::MAX } else { 0 };
    let sign_b = if sb.is_negative() { u64::MAX } else { 0 };

    let len = sa.len().max(sb.len());
    let mut out = Vec::with_capacity(len + 1);
    for i in 0..len {
        out.push(op.apply(tc_limb(sa, fz_a, i), tc_limb(sb, fz_b, i)));
    }
    let negative = op.apply(sign_a, sign_b) != 0;
    if negative {
        let mut carry = 1u64;
        for slot in &mut out {
            let (v, c) = (!*slot).overflowing_add(carry);
            *slot = v;
            carry = u64::from(c);
        }
        if carry != 0 {
            out.push(carry);
        }
    }
    (negative, out)
}

#[cold]
#[inline(never)]
fn bitwise_binary_op_slow(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord, op: BitOp) -> u64 {
    cold_path();
    pack_sentinel_res((|| {
        let sa = read_int_in_heap(heap, a)?;
        let sb = read_int_in_heap(heap, b)?;
        let (negative, limbs) = bitwise_limbs(sa, sb, op);
        box_arithmetic_result(heap, negative, &limbs)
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
/// never overflows and is one XOR of the raw word (`a.0 ^ !TAG_MASK`); how the backend
/// schedules that XOR is up to codegen.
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
        box_arithmetic_result(heap, !neg, &limbs)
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
        ShiftOut::Limbs(neg, limbs) => box_arithmetic_result(heap, neg, &limbs),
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
        ShiftOut::Limbs(neg, limbs) => box_arithmetic_result(heap, neg, &limbs),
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
        ShiftOut::Limbs(neg, limbs) => box_arithmetic_result(heap, neg, &limbs),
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
        ShiftOut::Limbs(neg, limbs) => box_arithmetic_result(heap, neg, &limbs),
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
    let high = sa.limb(alen - 1);
    let magnitude_bits = (alen - 1) * 64 + (64 - high.leading_zeros() as usize);
    let shift = usize::try_from(shift).map_err(|_| HeapErr::SystemLimit)?;
    let bits = magnitude_bits
        .checked_add(shift)
        .filter(|&len| len <= MAX_BIGINT_BITS)
        .ok_or(HeapErr::SystemLimit)?;
    let mut out = vec![0u64; bits.div_ceil(64)];
    let (body, carry_slot) = out
        .get_mut(word_shift..)
        .and_then(|window| window.split_at_mut_checked(alen))
        .ok_or(HeapErr::SystemLimit)?;
    if bit_shift == 0 {
        for (i, slot) in body.iter_mut().enumerate() {
            *slot = sa.limb(i);
        }
    } else {
        let mut carry = 0u64;
        for (i, slot) in body.iter_mut().enumerate() {
            let v = sa.limb(i);
            *slot = (v << bit_shift) | carry;
            carry = v >> (64 - bit_shift);
        }
        if let Some(slot) = carry_slot.first_mut() {
            *slot = carry;
        }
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
// Correctly Rounded IEEE-754 `f64` Conversion & Exact `BigInt <-> f64` Comparison
// ============================================================================

/// Reads the 64-bit window of `limbs` starting at bit `shift`, right-aligned at bit 0.
/// The `f64` conversion masks the result to its low 53 bits, while the `BigInt <-> f64`
/// comparison compares the whole window against the float mantissa and relies on the
/// window's bits above the magnitude's top being zero (canonical limbs guarantee that).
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

/// OTP 29.1+ `big_to_double` (`erts/emulator/beam/big.c`): converts an arbitrary-precision
/// `u64`-limb magnitude to `f64` using a single IEEE-754 round-to-nearest-even step
/// (`None` when rounding overflows past `f64::MAX`, i.e. `>= 2^1024 - 2^970`).
fn int_source_to_f64_inner(
    is_neg: bool,
    mut len: usize,
    limb_at: impl Fn(usize) -> u64,
) -> Option<f64> {
    while len > 0 && limb_at(len - 1) == 0 {
        len -= 1;
    }
    if len == 0 {
        return Some(0.0);
    }
    let msw = limb_at(len - 1);
    let bit_len = (len - 1)
        .checked_mul(64)?
        .checked_add(64 - msw.leading_zeros() as usize)?;
    if bit_len <= 53 {
        let v = limb_at(0) as f64;
        return Some(if is_neg { -v } else { v });
    }
    if bit_len > 1024 {
        return None;
    }
    let shift = bit_len - 53;
    let mut sig = extract_53_bits(&limb_at, len, shift) & ((1u64 << 53) - 1);
    let guard_bit = shift - 1;
    let guard = ((limb_at(guard_bit / 64) >> (guard_bit % 64)) & 1) != 0;
    if guard {
        let sticky = any_low_bit_set(&limb_at, guard_bit);
        if sticky || (sig & 1) != 0 {
            sig += 1;
        }
    }
    let mut biased_exp = (bit_len - 1) + 1023;
    if sig == (1u64 << 53) {
        sig >>= 1;
        biased_exp += 1;
    }
    if biased_exp >= 2047 {
        return None;
    }
    let sign_bit = if is_neg { 1u64 << 63 } else { 0 };
    let bits = sign_bit | ((biased_exp as u64) << 52) | (sig & ((1u64 << 52) - 1));
    Some(f64::from_bits(bits))
}

fn limbs_to_f64(is_neg: bool, limbs: &[RawWord]) -> Option<f64> {
    int_source_to_f64_inner(is_neg, limbs.len(), |i| limbs.get(i).map_or(0, |w| w.0))
}

/// Converts a `Small` or `HDR_BIG_INT` to `f64`, rounded to nearest-even like OTP's
/// `big_to_double`; returns `None` if the word is not an integer or if rounding
/// overflows past `f64::MAX`. The exception for `None` is the caller's choice
/// (`erlang:float/1` raises `badarg`).
pub fn bigint_to_f64<'a, 'turn>(read: &TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<f64> {
    if let Some(v) = word.as_small() {
        return Some(v as f64);
    }
    let view = read_bigint_view(read, word)?;
    limbs_to_f64(view.is_negative, view.raw_limbs)
}

/// Converts a `Small` or `HDR_BIG_INT` in `HeapMut` to `f64` (round-to-nearest-even;
/// `None` when rounding overflows `f64::MAX`).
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

    /// Copies the integer at `w` into a detached [`OwnedBigInt`]. Unlike the checked
    /// in-heap views, which require the canonical nonzero-top-limb form the heap
    /// publishers emit, detached admission normalizes any limb shape on intake — a
    /// nonempty magnitude's most-significant zero limbs are trimmed and `-0` becomes
    /// `0` — while a zero-limb header is rejected; both readers admit the same
    /// integers.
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

    fn arithmetic_result(neg: bool, limbs: Vec<u64>) -> Result<Self, HeapErr> {
        let out = Self::normalized(neg, limbs);
        check_magnitude_size(out.limbs.len(), out.limbs.last().copied().unwrap_or(0))?;
        Ok(out)
    }

    pub(crate) fn add_signed(&self, other: &Self) -> Result<Self, HeapErr> {
        let (neg, limbs) =
            add_signed_sources(self.neg, self.as_source(), other.neg, other.as_source());
        Self::arithmetic_result(neg, limbs)
    }

    pub(crate) fn sub_signed(&self, other: &Self) -> Result<Self, HeapErr> {
        let (neg, limbs) =
            add_signed_sources(self.neg, self.as_source(), !other.neg, other.as_source());
        Self::arithmetic_result(neg, limbs)
    }

    pub(crate) fn mul_signed(&self, other: &Self) -> Result<Self, HeapErr> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        let alen = self.limbs.len();
        let blen = other.limbs.len();
        if alen.saturating_add(blen) > MAX_BIGINT_LIMBS + 1 {
            return Err(HeapErr::SystemLimit);
        }
        let mut prod = vec![0u64; alen + blen];
        let (long, short) = if alen >= blen {
            (&self.limbs[..], &other.limbs[..])
        } else {
            (&other.limbs[..], &self.limbs[..])
        };
        let scratch_len = mul_scratch_words(long.len(), short.len());
        with_karatsuba_workspace(scratch_len, |scratch| {
            mul_limbs_into(&mut prod, long, short, scratch);
        });
        Self::arithmetic_result(self.neg ^ other.neg, prod)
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
        let (negative, limbs) = bitwise_limbs(self.as_source(), other.as_source(), op);
        Self::arithmetic_result(negative, limbs)
    }

    pub(crate) fn bnot_val(&self) -> Result<Self, HeapErr> {
        let (neg, limbs) = add_signed_sources(
            self.neg,
            self.as_source(),
            false,
            IntSource::Small { neg: false, mag: 1 },
        );
        Self::arithmetic_result(!neg, limbs)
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
                assert!(crate::compare::beam_eq_exact_in_heap(heap, None, p, p_expected));

                // Karatsuba (`>= 32` limbs) + schoolbook across `0..=500` limbs, sparse powers
                // of two, all-ones carry chains, negative signs, and unbalanced splits.
                for &(na, nb) in &[
                    (0usize, 0usize),
                    (0, 64),
                    (1, 1),
                    (1, 32),
                    (17, 31),
                    (32, 32),
                    (33, 32),
                    (63, 32),
                    (64, 32),
                    (65, 33),
                    (55, 55),
                    (95, 45),
                    (130, 42),
                    (256, 256),
                    (500, 127),
                    (500, 500),
                ] {
                    for pattern in 0..3 {
                        let make_limbs = |len: usize, seed: u64| -> Vec<u64> {
                            if len == 0 {
                                return Vec::new();
                            }
                            match pattern {
                                // Dense pseudo-random limbs
                                0 => (0..len)
                                    .map(|i| ((i as u64).wrapping_add(1)).wrapping_mul(seed) | 1)
                                    .collect(),
                                // Maximum carry chain (`u64::MAX` all-ones)
                                1 => vec![u64::MAX; len],
                                // Sparse power-of-two (`0` low limbs, `1` top limb: triggers inner unbalanced split!)
                                _ => {
                                    let mut v = vec![0u64; len];
                                    v[len - 1] = 1;
                                    v
                                }
                            }
                        };
                        let la = make_limbs(na, 0x9E37_79B9_7F4A_7C15);
                        let lb = make_limbs(nb, 0xBF58_476D_1CE4_E5B9);
                        for (neg_a, neg_b) in
                            [(false, false), (false, true), (true, false), (true, true)]
                        {
                            let wa = from_sign_and_limbs(heap, neg_a, &la);
                            let wb = from_sign_and_limbs(heap, neg_b, &lb);
                            let got = bigint_mul(heap, wa, wb).unwrap();
                            let ref_limbs = if la.is_empty() || lb.is_empty() {
                                Vec::new()
                            } else if la.len() >= lb.len() {
                                mul_schoolbook_u64(&la, &lb)
                            } else {
                                mul_schoolbook_u64(&lb, &la)
                            };
                            let want = from_sign_and_limbs(heap, neg_a ^ neg_b, &ref_limbs);
                            assert!(
                                crate::compare::beam_eq_exact_in_heap(heap, None, got, want),
                                "mismatch for ({na}, {nb}) pattern={pattern} signs=({neg_a}, {neg_b})"
                            );
                        }
                    }
                }
            })
            .unwrap();
    }

    #[test]
    fn karatsuba_factorial_5k_20k_reentrancy_cap_and_system_limit() {
        use num_bigint::BigUint;

        // 1. Verify exact bit-for-bit equality of `5_000!` and `20_000!` via both sequential
        //    scalar multiply (`fact(N) = N * fact(N-1)`) and binary-splitting tree product
        //    (exercising multi-thousand-limb Karatsuba)!
        fn tree_prod_raw(owner: &mut RegionOwner, lo: u64, hi: u64) -> RawWord {
            if lo > hi {
                return RawWord::small(1);
            }
            if lo == hi {
                return RawWord::small(lo as i64);
            }
            if hi - lo == 1 {
                let (res, ov) = owner
                    .with_heap_mut(|h| {
                        bigint_mul(h, RawWord::small(lo as i64), RawWord::small(hi as i64)).unwrap()
                    })
                    .unwrap();
                let mut roots = [res];
                if ov.is_some() || owner.should_trigger_minor_gc(64) {
                    owner.collect_minor(&mut roots, ov.as_ref());
                }
                return roots[0];
            }
            let mid = lo + (hi - lo) / 2;
            let left = tree_prod_raw(owner, lo, mid);
            // Preserve `left` across any GC during `right` by copying `left` limbs or rooting:
            let left_limbs = if let Some(s) = left.as_small() {
                vec![s as u64]
            } else {
                owner
                    .with_turn_read(left, |r, bw| read_bigint_limbs(r, bw).unwrap().1)
                    .unwrap()
            };
            let right = tree_prod_raw(owner, mid + 1, hi);
            let (prod, ov) = owner
                .with_heap_mut(|h| {
                    let lw = from_sign_and_limbs(h, false, &left_limbs);
                    bigint_mul(h, lw, right).unwrap()
                })
                .unwrap();
            let mut roots = [prod];
            if ov.is_some() || owner.should_trigger_minor_gc(left_limbs.len() * 2 + 64) {
                owner.collect_minor(&mut roots, ov.as_ref());
            }
            roots[0]
        }

        let mut owner = RegionOwner::with_capacity(65_536, 65_536);
        for &n in &[5_000u64, 20_000u64] {
            let mut seq = RawWord::small(1);
            let mut ref_big = BigUint::from(1u64);
            for k in 2..=n {
                ref_big *= k;
                let (next, ov) = owner
                    .with_heap_mut(|h| bigint_mul(h, seq, RawWord::small(k as i64)).unwrap())
                    .unwrap();
                let mut roots = [next];
                if ov.is_some() || owner.should_trigger_minor_gc(8192) {
                    owner.collect_minor(&mut roots, ov.as_ref());
                }
                seq = roots[0];
            }
            let expected_limbs = ref_big.to_u64_digits();
            let (neg_s, limbs_s) = owner
                .with_turn_read(seq, |read, bw_seq| read_bigint_limbs(read, bw_seq).unwrap())
                .unwrap();
            assert!(!neg_s);
            assert_eq!(limbs_s, expected_limbs, "sequential {n}! mismatch");

            let mut tree_owner = RegionOwner::with_capacity(65_536, 65_536);
            let tree = tree_prod_raw(&mut tree_owner, 2, n);
            let (neg_t, limbs_t) = tree_owner
                .with_turn_read(tree, |read, bw_tree| {
                    read_bigint_limbs(read, bw_tree).unwrap()
                })
                .unwrap();
            assert!(!neg_t);
            assert_eq!(limbs_t, expected_limbs, "Karatsuba tree {n}! mismatch");
        }

        // 2. Verify re-entrant `try_borrow_mut` fallback and `MAX_RETAINED_KARATSUBA_SCRATCH_WORDS` cap.
        with_karatsuba_workspace(64, |outer_ws| {
            outer_ws.fill(7);
            // Re-entrant borrow falls back cleanly without panicking:
            with_karatsuba_workspace(128, |inner_ws| {
                assert_eq!(inner_ws.len(), 128);
            });
            assert!(outer_ws.iter().all(|&x| x == 7));
        });
        with_karatsuba_workspace(MAX_RETAINED_KARATSUBA_SCRATCH_WORDS + 1024, |ws| {
            assert_eq!(ws.len(), MAX_RETAINED_KARATSUBA_SCRATCH_WORDS + 1024);
        });
        KARATSUBA_WORKSPACE.with(|cell| {
            assert!(
                cell.borrow().capacity() <= MAX_RETAINED_KARATSUBA_SCRATCH_WORDS,
                "oversized Karatsuba workspace must be released after completion"
            );
        });

        // 3. Verify `MAX_BIGINT_LIMBS` `HeapErr::SystemLimit`.
        let half_max = MAX_BIGINT_LIMBS.div_ceil(2) + 1;
        let mut huge_owner = RegionOwner::with_capacity(half_max + 16, 0);
        huge_owner
            .with_heap_mut(|h| {
                let top = h.young_top;
                h.young[top] = RawWord::big_int_header(false, half_max);
                h.young[top + 1..top + 1 + half_max].fill(RawWord(1));
                h.young_top = top + 1 + half_max;
                let huge = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
                assert_eq!(bigint_mul(h, huge, huge), Err(HeapErr::SystemLimit));
            })
            .unwrap();
    }
}

#[cfg(test)]
#[test]
fn bigint_arithmetic_admits_the_normalized_otp_boundary() {
    use crate::region::RegionOwner;

    let otp_limbs = if cfg!(target_pointer_width = "64") {
        65_535
    } else {
        65_536
    };
    let mut owner = RegionOwner::with_capacity(8 * otp_limbs, 0);
    owner
        .with_heap_mut(|heap| {
            let mut ones = vec![u64::MAX; otp_limbs];
            *ones.last_mut().unwrap() >>= otp_limbs * 64 - MAX_BIGINT_BITS;
            let max = from_sign_and_limbs(heap, false, &ones);
            let one = RawWord::small(1);
            assert_eq!(bigint_add(heap, max, one), Err(HeapErr::SystemLimit));
            assert_eq!(bigint_bnot(heap, max), Err(HeapErr::SystemLimit));
            assert_eq!(
                bigint_bxor(heap, max, RawWord::small(-1)),
                Err(HeapErr::SystemLimit)
            );

            let shift = 64 * (otp_limbs - 1) + 1;
            let near = bigint_bsl_i64(heap, one, shift as i64).unwrap();
            assert_eq!(read_int_in_heap(heap, near).unwrap().len(), otp_limbs);
            assert_eq!(bigint_mul(heap, near, one).unwrap().tag(), TAG_BOXED);

            let detached = OwnedBigInt::normalized(false, ones);
            assert!(matches!(
                detached.add_signed(&OwnedBigInt::from_i64(1)),
                Err(HeapErr::SystemLimit)
            ));
            assert!(matches!(
                detached.bitwise_op(&OwnedBigInt::from_i64(-1), BitOp::Xor),
                Err(HeapErr::SystemLimit)
            ));
        })
        .unwrap();
}
