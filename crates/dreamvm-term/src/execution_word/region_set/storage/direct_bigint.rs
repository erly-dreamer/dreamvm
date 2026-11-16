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
