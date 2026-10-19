//! Binary children of a message, staged as work for the single-pass copy.

use super::*;

/// Stage one binary of a message: an inline binary as its bytes, a leased window
/// as its own reference on the shared payload. `None` leaves a binary this walk
/// does not copy directly. The flag reports a leased window.
#[inline(never)]
pub(super) fn expand_binary(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
    plan: &RegionSetDetachDirectPlan,
    carriers: &mut Vec<(usize, DescriptorSlotGeneration)>,
) -> Result<Option<(TermBuildNode, bool)>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let Some(window) = plan.binary_window else {
        return Err(invalid());
    };
    if let Some(carrier) = window.lease {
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
        let key = (carrier.slot_index, carrier.slot_generation);
        let Some(lease) = lease else {
            return Err(invalid());
        };
        if carrier.writable_active
            || window.active_writable_epoch.is_some()
            || lease.writable_epoch != 0
            || carriers.contains(&key)
        {
            return Ok(None);
        }
        carriers.push(key);
        let bit_start = window.bit_start.ok_or_else(invalid)?;
        let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
            BinaryLeaseGeneration::Young,
            lease.owner.clone_exact(),
        );
        descriptor
            .validate()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        Ok(Some((
            TermBuildNode::Binary {
                kind: ObjectKind::Binary,
                bit_start,
                bit_len: window.bit_len,
                payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            },
            true,
        )))
    } else {
        let byte_len = usize::try_from(window.bit_len / 8)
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
        Ok(Some((
            TermBuildNode::Binary {
                kind: ObjectKind::Binary,
                bit_start: 0,
                bit_len: window.bit_len,
                payload: Some(TermBuildBinaryPayload::Inline(OwnedBinaryBytes::from_vec(
                    bytes,
                ))),
            },
            false,
        )))
    }
}
