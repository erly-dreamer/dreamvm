//! Inline direct `ObjectKind::BigInt` storage under a `RegionSetOwner`.

use super::*;
use crate::execution_word::{
    FragmentBigIntSign, SMALL_MAX, SMALL_MIN,
    structural_fragment::{FragmentBigIntLimbs, FragmentNumericProjection},
};

#[derive(Clone, Copy, Debug)]
pub(super) struct DirectBigIntView<'a> {
    pub(super) sign: FragmentBigIntSign,
    pub(super) limb_words: &'a [ObjectStorageWord],
}

impl<'a> PartialEq for DirectBigIntView<'a> {
    fn eq(&self, other: &Self) -> bool {
        self.sign == other.sign
            && self.limb_words.len() == other.limb_words.len()
            && self
                .limb_words
                .iter()
                .zip(other.limb_words.iter())
                .all(|(left, right)| left.raw() == right.raw())
    }
}

impl Eq for DirectBigIntView<'_> {}

impl<'a> DirectBigIntView<'a> {
    #[inline]
    pub(super) fn limb_count(self) -> usize {
        self.limb_words.len()
    }

    #[inline]
    pub(super) fn physical_words(self) -> usize {
        self.limb_words.len() + 2
    }

    #[inline]
    pub(super) fn semantic_words(self) -> usize {
        // OTP big.h BIG_NEED_SIZE: one header and the normalized ErtsDigit limbs.
        self.limb_words.len() + 1
    }

    #[inline]
    pub(super) fn is_negative(self) -> bool {
        self.sign == FragmentBigIntSign::Negative
    }

    #[inline]
    pub(super) fn limb(self, index: usize) -> Option<u64> {
        self.limb_words.get(index).map(|word| word.raw())
    }

    #[inline]
    pub(super) fn iter_limbs(
        self,
    ) -> impl ExactSizeIterator<Item = u64> + DoubleEndedIterator + Clone + 'a {
        self.limb_words.iter().map(|word| word.raw())
    }

    pub(super) fn to_boxed_limbs(self) -> Result<Box<[u64]>, RegionSetTermBuildRejection> {
        let count = self.limb_words.len();
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&owned, count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        owned.extend(self.iter_limbs());
        finish_exact_box(owned, count).map_err(|_| RegionSetTermBuildRejection::Allocation)
    }
}

#[inline]
pub(super) fn validate_canonical_bigint_bounds(
    sign: FragmentBigIntSign,
    limb_count: usize,
    low: u64,
    high: u64,
) -> Result<(), BigIntPayloadRejection> {
    if limb_count == 0 {
        return Err(BigIntPayloadRejection::EmptyMagnitude);
    }
    if high == 0 {
        return Err(BigIntPayloadRejection::LeadingZeroLimb);
    }
    if limb_count == 1 {
        let canonical_limit = match sign {
            FragmentBigIntSign::Positive => SMALL_MAX as u64,
            FragmentBigIntSign::Negative => SMALL_MIN.unsigned_abs(),
        };
        if low <= canonical_limit {
            return Err(BigIntPayloadRejection::SmallRangeMagnitude);
        }
    }
    Ok(())
}

#[inline]
pub(super) fn validate_canonical_bigint_slice(
    sign: FragmentBigIntSign,
    limbs: &[u64],
) -> Result<(), BigIntPayloadRejection> {
    let Some(&high) = limbs.last() else {
        return Err(BigIntPayloadRejection::EmptyMagnitude);
    };
    validate_canonical_bigint_bounds(sign, limbs.len(), limbs[0], high)
}

impl<'owner> LiveB5Source<'owner> {
    #[inline]
    pub(super) fn direct_bigint_view(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<DirectBigIntView<'owner>, B5RelocationRejection> {
        let invalid = || B5RelocationRejection::InvalidDirectBigInt { space, index };
        if self.start(space, index)? != DirectStartShape::Boxed
            || header.kind() != ObjectKind::BigInt
            || header.payload_words() < 2
        {
            return Err(invalid());
        }
        let payload_words = usize::try_from(header.payload_words())
            .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
        let end = index
            .checked_add(payload_words)
            .and_then(|end| end.checked_add(1))
            .filter(|&end| end <= collection::direct_live_len(self, space))
            .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
        let direct = self.core.direct(space);
        direct.validate_interior_range(space, index + 1, end)?;
        let sign = match direct.words[index + 1].raw() {
            raw if raw == FragmentBigIntSign::Positive as u64 => FragmentBigIntSign::Positive,
            raw if raw == FragmentBigIntSign::Negative as u64 => FragmentBigIntSign::Negative,
            _ => return Err(invalid()),
        };
        let limb_words = &direct.words[index + 2..end];
        validate_canonical_bigint_bounds(
            sign,
            limb_words.len(),
            limb_words[0].raw(),
            limb_words[limb_words.len() - 1].raw(),
        )
        .map_err(|_| invalid())?;
        Ok(DirectBigIntView { sign, limb_words })
    }
}

pub(super) fn initialize_term_build_bigint(
    draft: &mut B5Draft,
    first_direct_index: usize,
    placement: TermBuildNodePlacement,
    sign: FragmentBigIntSign,
    limbs: &[u64],
    faults: &RelocationFaultSelector,
) -> Result<(), RegionSetTermBuildRejection> {
    let TermBuildNodePlacement::Direct {
        offset,
        kind: DirectKind::Boxed,
    } = placement
    else {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    };
    validate_canonical_bigint_slice(sign, limbs)
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    let start = first_direct_index
        .checked_add(offset)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let payload_words = limbs
        .len()
        .checked_add(1)
        .and_then(|words| u64::try_from(words).ok())
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let header = ObjectStorageWord::header(ObjectKind::BigInt, payload_words)
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    write_relocated_direct_word(draft, DirectSpace::Young, start, header, faults)
        .map_err(map_term_build_relocation_rejection)?;
    write_relocated_direct_word(
        draft,
        DirectSpace::Young,
        start
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?,
        ObjectStorageWord::from_raw(sign as u64),
        faults,
    )
    .map_err(map_term_build_relocation_rejection)?;
    for (limb_offset, &limb) in limbs.iter().enumerate() {
        let word_index = start
            .checked_add(2)
            .and_then(|base| base.checked_add(limb_offset))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            word_index,
            ObjectStorageWord::from_raw(limb),
            faults,
        )
        .map_err(map_term_build_relocation_rejection)?;
    }
    Ok(())
}

pub(super) fn fragment_bigint_projection<'a>(
    source: &'a FragmentHeapCopySource,
    root: ResolvedFragmentRoot,
) -> Result<(FragmentBigIntSign, FragmentBigIntLimbs<'a>), FragmentHeapCopyRejection> {
    let FragmentNumericProjection::BigInt { sign, limbs } = source
        .storage()
        .numeric_projection(root)
        .map_err(FragmentHeapCopyRejection::Projection)?
    else {
        return Err(FragmentHeapCopyRejection::InvalidNumeric);
    };
    let limb_count = limbs.len();
    let low = limbs
        .get(0)
        .ok_or(FragmentHeapCopyRejection::InvalidNumeric)?;
    let high = limbs
        .get(limb_count.saturating_sub(1))
        .ok_or(FragmentHeapCopyRejection::InvalidNumeric)?;
    validate_canonical_bigint_bounds(sign, limb_count, low, high)
        .map_err(|_| FragmentHeapCopyRejection::InvalidNumeric)?;
    Ok((sign, limbs))
}

/// Binary arithmetic operators handled directly on `ExecutionWord`s and limb slices.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectBinaryArithOp {
    Add,
    Sub,
    Mul,
}

/// Fast zero-`NumBigInt` binary arithmetic result produced from borrowed `TermRef`s.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum FastBinaryArithResult {
    Small(i64),
    Float(f64),
    BigIntStack {
        negative: bool,
        len: u8,
        limbs: [u64; 8],
    },
    BigIntOwned {
        negative: bool,
        limbs: Vec<u64>,
    },
    FallbackNumBigInt,
    Badarith,
}

const MAX_DIRECT_ARITH_LIMBS: usize = 16_384;
const MAX_SCHOOLBOOK_MUL_LIMBS: usize = 128;

pub(super) trait LimbSource: Copy {
    fn len(self) -> usize;
    fn at(self, idx: usize) -> u64;
}

impl LimbSource for &[u64] {
    #[inline(always)]
    fn len(self) -> usize {
        <[u64]>::len(self)
    }

    #[inline(always)]
    fn at(self, idx: usize) -> u64 {
        self[idx]
    }
}

impl LimbSource for &[ObjectStorageWord] {
    #[inline(always)]
    fn len(self) -> usize {
        <[ObjectStorageWord]>::len(self)
    }

    #[inline(always)]
    fn at(self, idx: usize) -> u64 {
        self[idx].raw()
    }
}

impl LimbSource for FragmentBigIntLimbs<'_> {
    #[inline(always)]
    fn len(self) -> usize {
        FragmentBigIntLimbs::len(&self)
    }

    #[inline(always)]
    fn at(self, idx: usize) -> u64 {
        self.get(idx)
            .expect("validated FragmentBigIntLimbs index in bounds")
    }
}

#[derive(Clone, Copy)]
enum IntLimbRef<'a> {
    Small { limb: u64, len: usize },
    Storage(&'a [ObjectStorageWord]),
    Fragment(FragmentBigIntLimbs<'a>),
}

impl LimbSource for IntLimbRef<'_> {
    #[inline(always)]
    fn len(self) -> usize {
        match self {
            Self::Small { len, .. } => len,
            Self::Storage(words) => words.len(),
            Self::Fragment(limbs) => limbs.len(),
        }
    }

    #[inline(always)]
    fn at(self, idx: usize) -> u64 {
        match self {
            Self::Small { limb, .. } => {
                debug_assert_eq!(idx, 0);
                limb
            }
            Self::Storage(words) => words[idx].raw(),
            Self::Fragment(limbs) => limbs
                .get(idx)
                .expect("validated FragmentBigIntLimbs index in bounds"),
        }
    }
}

pub(super) trait LimbSink {
    fn set(&mut self, idx: usize, val: u64);
    fn get(&self, idx: usize) -> u64;
}

impl LimbSink for [u64] {
    #[inline(always)]
    fn set(&mut self, idx: usize, val: u64) {
        self[idx] = val;
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> u64 {
        self[idx]
    }
}

impl LimbSink for [ObjectStorageWord] {
    #[inline(always)]
    fn set(&mut self, idx: usize, val: u64) {
        self[idx] = ObjectStorageWord::from_raw(val);
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> u64 {
        self[idx].raw()
    }
}

/// Convert little-endian `u64` limbs to `f64` using OTP's word-at-a-time
/// `big_to_double` rounding order (`erl_arith.c`), returning `+/-INFINITY`
/// on overflow so callers raise `badarith` when non-finite.
#[inline]
pub(super) fn otp_limbs_to_f64(negative: bool, limbs: impl DoubleEndedIterator<Item = u64>) -> f64 {
    let mut converted = 0.0_f64;
    for digit in limbs.rev() {
        converted *= 18_446_744_073_709_551_616.0;
        converted += digit as f64;
        if !converted.is_finite() {
            return if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
    }
    if negative { -converted } else { converted }
}

#[inline]
fn limbs_cmp<A: LimbSource, B: LimbSource>(a: A, b: B) -> core::cmp::Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    let mut i = a.len();
    while i > 0 {
        i -= 1;
        let av = a.at(i);
        let bv = b.at(i);
        if av != bv {
            return av.cmp(&bv);
        }
    }
    core::cmp::Ordering::Equal
}

#[inline]
fn limbs_add<A: LimbSource, B: LimbSource, O: LimbSink + ?Sized>(a: A, b: B, out: &mut O) -> usize {
    let max_len = a.len().max(b.len());
    let min_len = a.len().min(b.len());
    let mut carry: u128 = 0;
    for i in 0..min_len {
        let sum = u128::from(a.at(i)) + u128::from(b.at(i)) + carry;
        out.set(i, sum as u64);
        carry = sum >> 64;
    }
    if a.len() >= b.len() {
        for i in min_len..max_len {
            let sum = u128::from(a.at(i)) + carry;
            out.set(i, sum as u64);
            carry = sum >> 64;
        }
    } else {
        for i in min_len..max_len {
            let sum = u128::from(b.at(i)) + carry;
            out.set(i, sum as u64);
            carry = sum >> 64;
        }
    }
    if carry != 0 {
        out.set(max_len, carry as u64);
        max_len + 1
    } else {
        max_len
    }
}

#[inline]
fn limbs_sub_ge<A: LimbSource, B: LimbSource, O: LimbSink + ?Sized>(
    a: A,
    b: B,
    out: &mut O,
) -> (usize, usize) {
    let a_len = a.len();
    let b_len = b.len();
    debug_assert!(a_len >= b_len);
    let mut borrow: u64 = 0;
    for i in 0..b_len {
        let (d1, o1) = a.at(i).overflowing_sub(b.at(i));
        let (d2, o2) = d1.overflowing_sub(borrow);
        out.set(i, d2);
        borrow = u64::from(o1) + u64::from(o2);
    }
    for i in b_len..a_len {
        let (d, o) = a.at(i).overflowing_sub(borrow);
        out.set(i, d);
        borrow = u64::from(o);
    }
    debug_assert_eq!(borrow, 0);
    let mut actual = a_len;
    while actual > 0 && out.get(actual - 1) == 0 {
        actual -= 1;
    }
    (actual, a_len)
}

#[inline]
fn limbs_mul_u64<A: LimbSource, O: LimbSink + ?Sized>(a: A, k: u64, out: &mut O) -> usize {
    let a_len = a.len();
    if k == 0 || a_len == 0 {
        return 0;
    }
    if k == 1 {
        for i in 0..a_len {
            out.set(i, a.at(i));
        }
        return a_len;
    }
    let k128 = u128::from(k);
    let mut carry: u128 = 0;
    for i in 0..a_len {
        let prod = u128::from(a.at(i)) * k128 + carry;
        out.set(i, prod as u64);
        carry = prod >> 64;
    }
    if carry != 0 {
        out.set(a_len, carry as u64);
        a_len + 1
    } else {
        a_len
    }
}

#[inline]
fn limbs_mul_schoolbook<A: LimbSource, B: LimbSource, O: LimbSink + ?Sized>(
    a: A,
    b: B,
    out: &mut O,
) -> (usize, usize) {
    let a_len = a.len();
    let b_len = b.len();
    let total = a_len + b_len;
    let a0 = u128::from(a.at(0));
    let mut carry: u128 = 0;
    for j in 0..b_len {
        let prod = a0 * u128::from(b.at(j)) + carry;
        out.set(j, prod as u64);
        carry = prod >> 64;
    }
    out.set(b_len, carry as u64);
    for i in 1..a_len {
        let ai = u128::from(a.at(i));
        let mut carry: u128 = 0;
        for j in 0..b_len {
            let sum = u128::from(out.get(i + j)) + ai * u128::from(b.at(j)) + carry;
            out.set(i + j, sum as u64);
            carry = sum >> 64;
        }
        out.set(i + b_len, carry as u64);
    }
    let mut actual = total;
    while actual > 0 && out.get(actual - 1) == 0 {
        actual -= 1;
    }
    (actual, total)
}

#[inline]
pub(super) fn eval_signed_limbs<A: LimbSource, B: LimbSource, O: LimbSink + ?Sized>(
    op: DirectBinaryArithOp,
    left_neg: bool,
    left: A,
    mut right_neg: bool,
    right: B,
    out: &mut O,
) -> (FragmentBigIntSign, usize, usize) {
    match op {
        DirectBinaryArithOp::Add | DirectBinaryArithOp::Sub => {
            if op == DirectBinaryArithOp::Sub && right.len() > 0 {
                right_neg = !right_neg;
            }
            if left.len() == 0 {
                if right.len() == 0 {
                    return (FragmentBigIntSign::Positive, 0, 0);
                }
                let r_len = right.len();
                for i in 0..r_len {
                    out.set(i, right.at(i));
                }
                let sign = if right_neg {
                    FragmentBigIntSign::Negative
                } else {
                    FragmentBigIntSign::Positive
                };
                return (sign, r_len, r_len);
            }
            if right.len() == 0 {
                let l_len = left.len();
                for i in 0..l_len {
                    out.set(i, left.at(i));
                }
                let sign = if left_neg {
                    FragmentBigIntSign::Negative
                } else {
                    FragmentBigIntSign::Positive
                };
                return (sign, l_len, l_len);
            }
            if left_neg == right_neg {
                let n = limbs_add(left, right, out);
                let sign = if left_neg {
                    FragmentBigIntSign::Negative
                } else {
                    FragmentBigIntSign::Positive
                };
                (sign, n, n)
            } else {
                match limbs_cmp(left, right) {
                    core::cmp::Ordering::Equal => (FragmentBigIntSign::Positive, 0, 0),
                    core::cmp::Ordering::Greater => {
                        let (actual, written) = limbs_sub_ge(left, right, out);
                        let sign = if left_neg {
                            FragmentBigIntSign::Negative
                        } else {
                            FragmentBigIntSign::Positive
                        };
                        (sign, actual, written)
                    }
                    core::cmp::Ordering::Less => {
                        let (actual, written) = limbs_sub_ge(right, left, out);
                        let sign = if right_neg {
                            FragmentBigIntSign::Negative
                        } else {
                            FragmentBigIntSign::Positive
                        };
                        (sign, actual, written)
                    }
                }
            }
        }
        DirectBinaryArithOp::Mul => {
            if left.len() == 0 || right.len() == 0 {
                return (FragmentBigIntSign::Positive, 0, 0);
            }
            let sign = if left_neg ^ right_neg {
                FragmentBigIntSign::Negative
            } else {
                FragmentBigIntSign::Positive
            };
            if left.len() == 1 {
                let n = limbs_mul_u64(right, left.at(0), out);
                (sign, n, n)
            } else if right.len() == 1 {
                let n = limbs_mul_u64(left, right.at(0), out);
                (sign, n, n)
            } else {
                let (actual, written) = limbs_mul_schoolbook(left, right, out);
                (sign, actual, written)
            }
        }
    }
}

#[inline]
fn max_result_limbs(op: DirectBinaryArithOp, left_len: usize, right_len: usize) -> Option<usize> {
    match op {
        DirectBinaryArithOp::Add | DirectBinaryArithOp::Sub => {
            left_len.max(right_len).checked_add(1)
        }
        DirectBinaryArithOp::Mul => {
            if left_len == 0 || right_len == 0 {
                Some(0)
            } else if left_len > 1 && right_len > 1 {
                let sum = left_len.checked_add(right_len)?;
                (sum <= MAX_SCHOOLBOOK_MUL_LIMBS).then_some(sum)
            } else {
                left_len.max(right_len).checked_add(1)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum DirectNumericOperand {
    Small(i64),
    Float(f64),
    DirectBigInt {
        space: DirectSpace,
        limb_start: usize,
        limb_len: usize,
        sign: FragmentBigIntSign,
    },
    LiteralBigInt {
        cold_slot: usize,
        root: ResolvedFragmentRoot,
        limb_len: usize,
        sign: FragmentBigIntSign,
    },
}

#[inline]
fn classify_direct_numeric_operand(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
) -> Option<DirectNumericOperand> {
    match word.decode().ok()? {
        DecodedExecutionWord::Small(val) => Some(DirectNumericOperand::Small(val)),
        DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Boxed => {
            let (space, src_start, DirectKind::Boxed) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .ok()?
            else {
                return None;
            };
            let header = LiveRegionSemanticSource::direct_header(source, space, src_start).ok()?;
            match header.kind() {
                ObjectKind::Float => {
                    if header.payload_words() != 1 {
                        return None;
                    }
                    let end = src_start.checked_add(2)?;
                    if end > collection::direct_live_len(source, space) {
                        return None;
                    }
                    let direct = core.direct(space);
                    direct
                        .validate_interior_range(space, src_start + 1, end)
                        .ok()?;
                    let val = f64::from_bits(direct.words[src_start + 1].raw());
                    val.is_finite().then_some(DirectNumericOperand::Float(val))
                }
                ObjectKind::BigInt => {
                    let view = source.direct_bigint_view(space, src_start, header).ok()?;
                    Some(DirectNumericOperand::DirectBigInt {
                        space,
                        limb_start: src_start + 2,
                        limb_len: view.limb_count(),
                        sign: view.sign,
                    })
                }
                _ => None,
            }
        }
        DecodedExecutionWord::External(reference) if reference.kind() == ExternalKind::Boxed => {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .ok()?;
            let view =
                crate::execution_word::region_set::storage::term_ref::literal_area_object_view(
                    owner,
                    source,
                    reference,
                    ExternalKind::Boxed,
                )
                .ok()??;
            match view.shape() {
                FragmentObjectShape::Float => {
                    let FragmentNumericProjection::FloatBits(bits) = view
                        .area()
                        .fragment_storage()
                        .numeric_projection(view.root())
                        .ok()?
                    else {
                        return None;
                    };
                    let val = f64::from_bits(bits);
                    val.is_finite().then_some(DirectNumericOperand::Float(val))
                }
                FragmentObjectShape::BigInt => {
                    let FragmentNumericProjection::BigInt { sign, limbs } = view
                        .area()
                        .fragment_storage()
                        .numeric_projection(view.root())
                        .ok()?
                    else {
                        return None;
                    };
                    let limb_len = limbs.len();
                    validate_canonical_bigint_bounds(
                        sign,
                        limb_len,
                        limbs.get(0)?,
                        limbs.get(limb_len.saturating_sub(1))?,
                    )
                    .ok()?;
                    let cold_slot = usize::try_from(reference.owner_slot()).ok()?;
                    Some(DirectNumericOperand::LiteralBigInt {
                        cold_slot,
                        root: view.root(),
                        limb_len,
                        sign,
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

#[inline]
fn direct_numeric_to_f64(core: &RegionSetCore, operand: DirectNumericOperand) -> Option<f64> {
    match operand {
        DirectNumericOperand::Small(val) => Some(val as f64),
        DirectNumericOperand::Float(val) => Some(val),
        DirectNumericOperand::DirectBigInt {
            space,
            limb_start,
            limb_len,
            sign,
        } => {
            let words = &core.direct(space).words[limb_start..limb_start + limb_len];
            Some(otp_limbs_to_f64(
                sign == FragmentBigIntSign::Negative,
                words.iter().map(|w| w.raw()),
            ))
        }
        DirectNumericOperand::LiteralBigInt {
            cold_slot,
            root,
            sign,
            ..
        } => {
            let ColdRecord::LiteralArea(area) = &core.cold.get(cold_slot)?.record else {
                return None;
            };
            let FragmentNumericProjection::BigInt { limbs, .. } =
                area.fragment_storage().numeric_projection(root).ok()?
            else {
                return None;
            };
            Some(otp_limbs_to_f64(
                sign == FragmentBigIntSign::Negative,
                limbs.iter(),
            ))
        }
    }
}

pub(super) fn try_eval_binary_arithmetic_in_owner(
    owner: &mut RegionSetOwner,
    op: DirectBinaryArithOp,
    left_word: ExecutionWord,
    right_word: ExecutionWord,
) -> Result<Option<(ExecutionWord, usize)>, RegionSetTermBuildRejection> {
    let Some(core) = owner.core.as_deref() else {
        return Ok(None);
    };
    let source = LiveB5Source::from_qualified_core(core);
    let (Some(left), Some(right)) = (
        classify_direct_numeric_operand(owner, core, &source, left_word),
        classify_direct_numeric_operand(owner, core, &source, right_word),
    ) else {
        return Ok(None);
    };

    // Mixed or pure Float arithmetic.
    if matches!(left, DirectNumericOperand::Float(_))
        || matches!(right, DirectNumericOperand::Float(_))
    {
        let (Some(lf), Some(rf)) = (
            direct_numeric_to_f64(core, left),
            direct_numeric_to_f64(core, right),
        ) else {
            return Ok(None);
        };
        let res = match op {
            DirectBinaryArithOp::Add => lf + rf,
            DirectBinaryArithOp::Sub => lf - rf,
            DirectBinaryArithOp::Mul => lf * rf,
        };
        if !res.is_finite() {
            return Ok(None);
        }
        let start = core.descriptor.young_len;
        let end = start
            .checked_add(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > core.descriptor.young_capacity
            || !collection::direct_tail_fits_ref(&core.descriptor, end)
        {
            return Ok(None);
        }
        let header = ObjectStorageWord::header(ObjectKind::Float, 1)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let core = owner
            .core
            .as_deref_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = header;
        core.young.words[start + 1] = ObjectStorageWord::from_raw(res.to_bits());
        let word = segment::finish_young_direct_object_with_semantic_words(
            core,
            start,
            2,
            FLOAT_HEAP_WORDS,
            DirectStartShape::Boxed,
            DirectKind::Boxed,
        )?;
        return Ok(Some((word, FLOAT_HEAP_WORDS)));
    }

    // Small op Small overflow path (`i128` exact).
    if let (DirectNumericOperand::Small(a), DirectNumericOperand::Small(b)) = (left, right) {
        let full = match op {
            DirectBinaryArithOp::Add => i128::from(a) + i128::from(b),
            DirectBinaryArithOp::Sub => i128::from(a) - i128::from(b),
            DirectBinaryArithOp::Mul => i128::from(a) * i128::from(b),
        };
        if (i128::from(SMALL_MIN)..=i128::from(SMALL_MAX)).contains(&full) {
            let word = ExecutionWord::small(full as i64)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            return Ok(Some((word, 0)));
        }
        let sign = if full < 0 {
            FragmentBigIntSign::Negative
        } else {
            FragmentBigIntSign::Positive
        };
        let mag = full.unsigned_abs();
        let lo = mag as u64;
        let hi = (mag >> 64) as u64;
        let limb_count = if hi == 0 { 1usize } else { 2usize };
        let physical_words = limb_count + 2;
        let semantic_words = limb_count + 1;
        let start = core.descriptor.young_len;
        let end = start
            .checked_add(physical_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > core.descriptor.young_capacity
            || !collection::direct_tail_fits_ref(&core.descriptor, end)
        {
            return Ok(None);
        }
        let header = ObjectStorageWord::header(ObjectKind::BigInt, (limb_count + 1) as u64)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let core = owner
            .core
            .as_deref_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = header;
        core.young.words[start + 1] = ObjectStorageWord::from_raw(sign as u64);
        core.young.words[start + 2] = ObjectStorageWord::from_raw(lo);
        if hi != 0 {
            core.young.words[start + 3] = ObjectStorageWord::from_raw(hi);
        }
        let word = segment::finish_young_direct_object_with_semantic_words(
            core,
            start,
            physical_words,
            semantic_words,
            DirectStartShape::Boxed,
            DirectKind::Boxed,
        )?;
        return Ok(Some((word, semantic_words)));
    }

    // At least one operand is a `BigInt` (`Direct` or `LiteralArea`).
    let operand_len_sign = |opd: DirectNumericOperand| -> (usize, bool) {
        match opd {
            DirectNumericOperand::Small(0) => (0, false),
            DirectNumericOperand::Small(v) => (1, v < 0),
            DirectNumericOperand::DirectBigInt { limb_len, sign, .. }
            | DirectNumericOperand::LiteralBigInt { limb_len, sign, .. } => {
                (limb_len, sign == FragmentBigIntSign::Negative)
            }
            DirectNumericOperand::Float(_) => unreachable!(),
        }
    };
    let (left_len, left_neg) = operand_len_sign(left);
    let (right_len, right_neg) = operand_len_sign(right);
    if op == DirectBinaryArithOp::Mul && (left_len == 0 || right_len == 0) {
        let zero = ExecutionWord::small(0)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        return Ok(Some((zero, 0)));
    }
    let Some(max_limbs) = max_result_limbs(op, left_len, right_len) else {
        return Ok(None);
    };
    if max_limbs > MAX_DIRECT_ARITH_LIMBS {
        return Ok(None);
    }
    let max_physical = max_limbs
        .checked_add(2)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let start = core.descriptor.young_len;
    let max_end = start
        .checked_add(max_physical)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    if max_end > core.descriptor.young_capacity
        || !collection::direct_tail_fits_ref(&core.descriptor, max_end)
    {
        return Ok(None);
    }

    let core = owner
        .core
        .as_deref_mut()
        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let (result_sign, actual_limbs) = {
        let (young_prefix, young_tail) = core.young.words.split_at_mut(start);
        let old_words = &core.old.words;
        let cold_slots = &core.cold;
        let bind_limbs = |opd: DirectNumericOperand| -> Option<IntLimbRef<'_>> {
            match opd {
                DirectNumericOperand::Small(0) => Some(IntLimbRef::Small { limb: 0, len: 0 }),
                DirectNumericOperand::Small(v) => Some(IntLimbRef::Small {
                    limb: v.unsigned_abs(),
                    len: 1,
                }),
                DirectNumericOperand::DirectBigInt {
                    space: DirectSpace::Young,
                    limb_start,
                    limb_len,
                    ..
                } => Some(IntLimbRef::Storage(
                    young_prefix.get(limb_start..limb_start + limb_len)?,
                )),
                DirectNumericOperand::DirectBigInt {
                    space: DirectSpace::Old,
                    limb_start,
                    limb_len,
                    ..
                } => Some(IntLimbRef::Storage(
                    old_words.get(limb_start..limb_start + limb_len)?,
                )),
                DirectNumericOperand::LiteralBigInt {
                    cold_slot, root, ..
                } => {
                    let ColdRecord::LiteralArea(area) = &cold_slots.get(cold_slot)?.record else {
                        return None;
                    };
                    let FragmentNumericProjection::BigInt { limbs, .. } =
                        area.fragment_storage().numeric_projection(root).ok()?
                    else {
                        return None;
                    };
                    Some(IntLimbRef::Fragment(limbs))
                }
                DirectNumericOperand::Float(_) => None,
            }
        };
        let (Some(left_ref), Some(right_ref)) = (bind_limbs(left), bind_limbs(right)) else {
            return Ok(None);
        };
        let out_slice = &mut young_tail[2..2 + max_limbs];
        let (sign, actual, written) =
            eval_signed_limbs(op, left_neg, left_ref, right_neg, right_ref, out_slice);
        if written > actual {
            out_slice[actual..written].fill(ObjectStorageWord::uninitialized());
        }
        if actual == 0 {
            let zero = ExecutionWord::small(0)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            return Ok(Some((zero, 0)));
        }
        if actual == 1 {
            let lo = out_slice[0].raw();
            let small_opt = match sign {
                FragmentBigIntSign::Positive if lo <= SMALL_MAX as u64 => Some(lo as i64),
                FragmentBigIntSign::Negative if lo <= SMALL_MIN.unsigned_abs() => {
                    Some(-(lo as i64))
                }
                _ => None,
            };
            if let Some(small) = small_opt {
                out_slice[0] = ObjectStorageWord::uninitialized();
                let word = ExecutionWord::small(small)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                return Ok(Some((word, 0)));
            }
        }
        let header =
            ObjectStorageWord::header(ObjectKind::BigInt, (actual + 1) as u64).map_err(|_| {
                out_slice[..actual].fill(ObjectStorageWord::uninitialized());
                RegionSetTermBuildRejection::Capacity
            })?;
        young_tail[0] = header;
        young_tail[1] = ObjectStorageWord::from_raw(sign as u64);
        (sign, actual)
    };
    let _ = result_sign;
    let physical_words = actual_limbs + 2;
    let semantic_words = actual_limbs + 1;
    let word = segment::finish_young_direct_object_with_semantic_words(
        core,
        start,
        physical_words,
        semantic_words,
        DirectStartShape::Boxed,
        DirectKind::Boxed,
    )?;
    Ok(Some((word, semantic_words)))
}

#[derive(Clone, Copy)]
pub(super) enum BorrowedRefNumber<'a> {
    Small(i64),
    Float(f64),
    DirectBigInt(DirectBigIntView<'a>),
    LiteralBigInt {
        sign: FragmentBigIntSign,
        limbs: FragmentBigIntLimbs<'a>,
    },
}

impl BorrowedRefNumber<'_> {
    #[inline]
    fn to_f64(self) -> f64 {
        match self {
            Self::Small(v) => v as f64,
            Self::Float(v) => v,
            Self::DirectBigInt(view) => otp_limbs_to_f64(view.is_negative(), view.iter_limbs()),
            Self::LiteralBigInt { sign, limbs } => {
                otp_limbs_to_f64(sign == FragmentBigIntSign::Negative, limbs.iter())
            }
        }
    }

    #[inline]
    fn as_limbs(&self) -> (bool, IntLimbRef<'_>) {
        match *self {
            Self::Small(0) => (false, IntLimbRef::Small { limb: 0, len: 0 }),
            Self::Small(v) => (
                v < 0,
                IntLimbRef::Small {
                    limb: v.unsigned_abs(),
                    len: 1,
                },
            ),
            Self::DirectBigInt(view) => (view.is_negative(), IntLimbRef::Storage(view.limb_words)),
            Self::LiteralBigInt { sign, limbs } => (
                sign == FragmentBigIntSign::Negative,
                IntLimbRef::Fragment(limbs),
            ),
            Self::Float(_) => unreachable!(),
        }
    }
}

pub(super) fn eval_borrowed_ref_numbers(
    op: DirectBinaryArithOp,
    left: Option<BorrowedRefNumber<'_>>,
    right: Option<BorrowedRefNumber<'_>>,
) -> Result<FastBinaryArithResult, RegionSetTermProjectionRejection> {
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(FastBinaryArithResult::Badarith);
    };
    if matches!(left, BorrowedRefNumber::Float(_)) || matches!(right, BorrowedRefNumber::Float(_)) {
        let lf = left.to_f64();
        let rf = right.to_f64();
        let res = match op {
            DirectBinaryArithOp::Add => lf + rf,
            DirectBinaryArithOp::Sub => lf - rf,
            DirectBinaryArithOp::Mul => lf * rf,
        };
        return Ok(if res.is_finite() {
            FastBinaryArithResult::Float(res)
        } else {
            FastBinaryArithResult::Badarith
        });
    }
    if let (BorrowedRefNumber::Small(a), BorrowedRefNumber::Small(b)) = (left, right) {
        let full = match op {
            DirectBinaryArithOp::Add => i128::from(a) + i128::from(b),
            DirectBinaryArithOp::Sub => i128::from(a) - i128::from(b),
            DirectBinaryArithOp::Mul => i128::from(a) * i128::from(b),
        };
        if (i128::from(SMALL_MIN)..=i128::from(SMALL_MAX)).contains(&full) {
            return Ok(FastBinaryArithResult::Small(full as i64));
        }
        let mag = full.unsigned_abs();
        let lo = mag as u64;
        let hi = (mag >> 64) as u64;
        let mut limbs = [0u64; 8];
        limbs[0] = lo;
        limbs[1] = hi;
        return Ok(FastBinaryArithResult::BigIntStack {
            negative: full < 0,
            len: if hi == 0 { 1 } else { 2 },
            limbs,
        });
    }
    let (left_neg, left_ref) = left.as_limbs();
    let (right_neg, right_ref) = right.as_limbs();
    let Some(max_limbs) = max_result_limbs(op, left_ref.len(), right_ref.len()) else {
        return Ok(FastBinaryArithResult::FallbackNumBigInt);
    };
    if max_limbs == 0 {
        return Ok(FastBinaryArithResult::Small(0));
    }
    if max_limbs <= 8 {
        let mut limbs = [0u64; 8];
        let (sign, actual, _) = eval_signed_limbs(
            op,
            left_neg,
            left_ref,
            right_neg,
            right_ref,
            &mut limbs[..max_limbs],
        );
        if actual == 0 {
            return Ok(FastBinaryArithResult::Small(0));
        }
        let negative = sign == FragmentBigIntSign::Negative;
        if actual == 1 {
            let lo = limbs[0];
            if !negative && lo <= SMALL_MAX as u64 {
                return Ok(FastBinaryArithResult::Small(lo as i64));
            }
            if negative && lo <= SMALL_MIN.unsigned_abs() {
                return Ok(FastBinaryArithResult::Small(-(lo as i64)));
            }
        }
        return Ok(FastBinaryArithResult::BigIntStack {
            negative,
            len: actual as u8,
            limbs,
        });
    }
    let mut vec = Vec::new();
    vec.try_reserve_exact(max_limbs)
        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    vec.resize(max_limbs, 0);
    let (sign, actual, _) = eval_signed_limbs(
        op,
        left_neg,
        left_ref,
        right_neg,
        right_ref,
        vec.as_mut_slice(),
    );
    vec.truncate(actual);
    if actual == 0 {
        return Ok(FastBinaryArithResult::Small(0));
    }
    let negative = sign == FragmentBigIntSign::Negative;
    if actual == 1 {
        let lo = vec[0];
        if !negative && lo <= SMALL_MAX as u64 {
            return Ok(FastBinaryArithResult::Small(lo as i64));
        }
        if negative && lo <= SMALL_MIN.unsigned_abs() {
            return Ok(FastBinaryArithResult::Small(-(lo as i64)));
        }
    }
    Ok(FastBinaryArithResult::BigIntOwned {
        negative,
        limbs: vec,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof};

    #[test]
    fn direct_limb_arithmetic_handles_boundaries_demotion_and_vacant_tail() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut young = FreshDirectInput::empty();
        young.capacity = 512;
        let mut owner = RegionSetOwner::build(
            &lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let mut state = RegionSetSegmentState::default();
        let proof = execution_word_proof();
        let mut expected = num_bigint::BigInt::from(SMALL_MAX) + 1;
        let sq = {
            let mut seg = owner.open_segment(&mut state);

            // SMALL_MAX + 1 -> 1-limb positive BigInt (2 semantic words)
            let s_max = proof.small(SMALL_MAX).unwrap();
            let one = proof.small(1).unwrap();
            let zero = proof.small(0).unwrap();
            let (pos_2p59, sem) = seg
                .try_eval_binary_arithmetic_direct(DirectBinaryArithOp::Add, s_max, one)
                .unwrap()
                .unwrap();
            assert_eq!(sem, 2);

            // 0 - (+2^59) -> SMALL_MIN (Small immediate, 0 semantic words!)
            let (neg_2p59, sem0) = seg
                .try_eval_binary_arithmetic_direct(DirectBinaryArithOp::Sub, zero, pos_2p59)
                .unwrap()
                .unwrap();
            assert_eq!(sem0, 0);
            assert_eq!(neg_2p59, proof.small(SMALL_MIN).unwrap());

            // (+2^59) - 1 -> SMALL_MAX (Small immediate, 0 semantic words!)
            let (back_smax, sem1) = seg
                .try_eval_binary_arithmetic_direct(DirectBinaryArithOp::Sub, pos_2p59, one)
                .unwrap()
                .unwrap();
            assert_eq!(sem1, 0);
            assert_eq!(back_smax, s_max);

            // Multi-step factorial-style Small * BigInt up to multi-limb, then compare with NumBigInt
            let mut acc = pos_2p59;
            for factor in [37_i64, -1_000_003, 999_999_937, -7, 123_456_789_012_345] {
                let f_word = proof.small(factor).unwrap();
                let (next_acc, _) = seg
                    .try_eval_binary_arithmetic_direct(DirectBinaryArithOp::Mul, f_word, acc)
                    .unwrap()
                    .unwrap();
                acc = next_acc;
                expected *= factor;
            }
            // Schoolbook BigInt * BigInt (both multi-limb) + exact cancellation `X - X == 0`
            let (sq, sq_sem) = seg
                .try_eval_binary_arithmetic_direct(DirectBinaryArithOp::Mul, acc, acc)
                .unwrap()
                .unwrap();
            assert!(sq_sem >= 3);
            let (diff_zero, diff_sem) = seg
                .try_eval_binary_arithmetic_direct(DirectBinaryArithOp::Sub, sq, sq)
                .unwrap()
                .unwrap();
            assert_eq!(diff_sem, 0);
            assert_eq!(diff_zero, zero);
            sq
        };

        // Verify exact value against NumBigInt and `eval_binary_arithmetic` parity.
        let expected_sq = &expected * &expected;
        owner
            .with_term_ref(&lease, sq, |sq_ref| {
                let Some(RegionSetNumber::BigInt(actual_sq)) = sq_ref.as_number().unwrap() else {
                    panic!("expected multi-limb BigInt");
                };
                assert_eq!(actual_sq, expected_sq);
            })
            .unwrap();
    }
}
