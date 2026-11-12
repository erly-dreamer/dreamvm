//! Binary children of a message, staged as work for the single-pass copy.

use super::*;

/// Stage one binary occurrence of a message. A leased window takes its own
/// retained reference even when another occurrence names the same carrier.
#[inline(never)]
pub(super) fn expand_binary(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
    plan: &RegionSetDetachDirectPlan,
) -> Result<TermBuildNode, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let Some(window) = plan.binary_window else {
        return Err(invalid());
    };
    let kind = if window.bit_len.is_multiple_of(8) {
        ObjectKind::Binary
    } else {
        ObjectKind::BitBinary
    };
    if window.lease.is_some() {
        // A leased window takes its own reference on the
        // shared payload. Two windows over one carrier, an
        // active writer and a once-writable carrier keep the
        // detached path's carrier bookkeeping.
        let header = match source
            .word(space, index)
            .map_err(map_term_build_relocation_rejection)?
            .decode_control()
            .map_err(|_| invalid())?
        {
            ObjectStorageControl::Header(header) => header,
            _ => return Err(invalid()),
        };
        let (_, lease) = source
            .validate_binary_window_with_lease(space, index, header)
            .map_err(map_term_build_relocation_rejection)?;
        let Some(lease) = lease else {
            return Err(invalid());
        };
        if header.kind() != kind {
            return Err(invalid());
        }
        let bit_start = window.bit_start.ok_or_else(invalid)?;
        let mut descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
            BinaryLeaseGeneration::Young,
            lease
                .owner()
                .clone_pinned_exact()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
        );
        // A copied active or once-writable window is read-only, while its
        // lease retains the epoch that permits a small retained window.
        descriptor.writable_epoch = lease.writable_epoch();
        descriptor
            .validate()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        Ok(TermBuildNode::Binary {
            kind,
            bit_start,
            bit_len: window.bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            source: TermBuildBinarySource::Refc,
        })
    } else {
        let byte_len = usize::try_from(window.bit_len.div_ceil(8))
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(byte_len)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for data in index + 3..end {
            let packed = source
                .word(space, data)
                .map_err(map_term_build_relocation_rejection)?
                .raw()
                .to_be_bytes();
            let take = (byte_len - bytes.len()).min(BEAM_WORD_BYTES);
            bytes.extend_from_slice(&packed[..take]);
        }
        if bytes.len() != byte_len {
            return Err(invalid());
        }
        Ok(TermBuildNode::Binary {
            kind,
            bit_start: 0,
            bit_len: window.bit_len,
            payload: Some(TermBuildBinaryPayload::Inline(OwnedBinaryBytes::from_vec(
                bytes,
            ))),
            source: TermBuildBinarySource::Refc,
        })
    }
}
