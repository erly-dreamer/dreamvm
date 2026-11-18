//! Checked term references, walks and map value projection.

#![forbid(unsafe_code)]

use super::*;
use crate::execution_word::fragment_lifecycle::{
    B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection,
};
use crate::execution_word::structural_fragment::{FragmentBigIntSign, FragmentNumericProjection};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum InternalRefWalkKey {
    Direct(DirectSpace, usize),
    External(u8, u32, u64),
    DirectMap(DirectSpace, usize, DirectMapAllocationKind),
    LiteralMap(u32, u64, DirectMapAllocationKind),
}

#[derive(Clone, Copy)]
enum InternalRefWalkFrame {
    Value {
        word: ExecutionWord,
        root: bool,
    },
    DirectMap {
        space: DirectSpace,
        start: usize,
        kind: DirectMapAllocationKind,
    },
    LiteralMap {
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
        kind: DirectMapAllocationKind,
    },
}

fn internal_ref_external_kind_key(kind: ExternalKind) -> u8 {
    match kind {
        ExternalKind::Boxed => 0,
        ExternalKind::Cons => 1,
    }
}

fn map_internal_ref_walk_rejection(
    rejection: B5RelocationRejection,
) -> RegionSetTermProjectionRejection {
    match rejection {
        B5RelocationRejection::TraversalAllocationFailure => {
            RegionSetTermProjectionRejection::Allocation
        }
        _ => RegionSetTermProjectionRejection::OwnerStorageMalformed,
    }
}

pub(super) fn literal_area_object_view<'source>(
    _owner: &RegionSetOwner,
    source: &'source LiveB5Source<'_>,
    reference: ExternalReference,
    expected_kind: ExternalKind,
) -> Result<Option<LiteralAreaObjectView<'source>>, RegionSetTermProjectionRejection> {
    let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
    if reference.kind() != expected_kind {
        return Ok(None);
    }
    let index = reference
        .owner_slot()
        .checked_sub(1)
        .ok_or_else(malformed)? as usize;
    let slot = source.core.cold.get(index).ok_or_else(malformed)?;
    if !matches!(slot.record, ColdRecord::LiteralArea(_)) {
        return Ok(None);
    }
    source.ensure_domain_live().map_err(|_| malformed())?;
    LiteralAreaObjectView::in_core(source.core, reference, RelocationWordLocation::Root(0))
        .map(Some)
        .map_err(|_| malformed())
}

fn literal_area_binary_match_kind(view: &LiteralAreaObjectView<'_>) -> Option<ObjectKind> {
    match view.shape() {
        FragmentObjectShape::Binary => Some(ObjectKind::Binary),
        FragmentObjectShape::BitBinary => Some(ObjectKind::BitBinary),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct LiteralAreaBinaryInfo {
    bit_len: u64,
    inline: bool,
    retained_byte_charge: Option<usize>,
}

fn literal_area_binary_info(
    view: &LiteralAreaObjectView<'_>,
) -> Result<Option<LiteralAreaBinaryInfo>, RegionSetTermProjectionRejection> {
    let Some(expected_kind) = literal_area_binary_match_kind(view) else {
        return Ok(None);
    };
    let projection = view
        .area()
        .joined_binary_projection(view.root())
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
    let (kind, bit_len) =
        validate_fragment_binary_projection(&projection).map_err(|rejection| match rejection {
            RegionSetTermBuildRejection::Allocation => RegionSetTermProjectionRejection::Allocation,
            _ => RegionSetTermProjectionRejection::OwnerStorageMalformed,
        })?;
    if kind != expected_kind {
        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
    }
    let (inline, retained_byte_charge) = match projection {
        JoinedFragmentBinaryProjection::Inline { .. } => (true, None),
        JoinedFragmentBinaryProjection::Leased { owner, .. } => {
            (false, Some(owner.referenced_byte_size()))
        }
    };
    Ok(Some(LiteralAreaBinaryInfo {
        bit_len,
        inline,
        retained_byte_charge,
    }))
}

pub(super) fn literal_area_binary_match_bit_len(
    view: &LiteralAreaObjectView<'_>,
) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
    Ok(literal_area_binary_info(view)?.map(|binary| binary.bit_len))
}

fn with_literal_area_binary_window<R>(
    view: &LiteralAreaObjectView<'_>,
    requested_start: usize,
    requested_len: Option<usize>,
    read: impl FnOnce(&[u8]) -> R,
) -> Result<Option<R>, RegionSetTermProjectionRejection> {
    if !matches!(
        view.shape(),
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
    ) {
        return Ok(None);
    }
    let projection = view
        .area()
        .joined_binary_projection(view.root())
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
    let (kind, bit_len) = match &projection {
        JoinedFragmentBinaryProjection::Inline { kind, bit_len, .. }
        | JoinedFragmentBinaryProjection::Leased { kind, bit_len, .. } => (*kind, *bit_len),
    };
    if kind != ObjectKind::Binary || !bit_len.is_multiple_of(8) {
        return Ok(None);
    }
    let byte_len =
        usize::try_from(bit_len / 8).map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    let len = requested_len.unwrap_or(byte_len);
    let Some(requested_end) = requested_start.checked_add(len) else {
        return Ok(None);
    };
    if requested_end > byte_len {
        return Ok(None);
    }
    #[cfg(any(test, feature = "test-observability"))]
    if crate::binary_window_allocation_fault::refuse_normalization_reserve(len) {
        return Err(RegionSetTermProjectionRejection::Allocation);
    }
    match projection {
        JoinedFragmentBinaryProjection::Leased {
            bit_start, owner, ..
        } if bit_start.is_multiple_of(8) => {
            let base = usize::try_from(bit_start / 8)
                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
            let slice_start = base
                .checked_add(requested_start)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slice_end = base
                .checked_add(requested_end)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slice = owner
                .accessible_bytes()
                .get(slice_start..slice_end)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            return Ok(Some(read(slice)));
        }
        JoinedFragmentBinaryProjection::Inline { data, .. } if data.len() <= 8 => {
            if usize::try_from(bit_len.div_ceil(64)).ok() != Some(data.len())
                || requested_end > data.len() * 8
            {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            let mut inline = [0_u8; 64];
            for (chunk, word) in inline.chunks_mut(8).zip(data) {
                chunk.copy_from_slice(&word.scalar_payload_bits().to_be_bytes());
            }
            return Ok(Some(read(&inline[requested_start..requested_end])));
        }
        _ => {}
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    bytes.resize(len, 0);
    let binary = view
        .area()
        .joined_binary_semantic_view(view.root())
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
    for (offset, output) in bytes.chunks_mut(8).enumerate() {
        let bit_start = requested_start
            .checked_add(offset * 8)
            .and_then(|index| u64::try_from(index).ok())
            .and_then(|index| index.checked_mul(8))
            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
        let (chunk, _) = binary
            .chunk_bits(bit_start)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        output.copy_from_slice(&chunk.to_be_bytes()[..output.len()]);
    }
    Ok(Some(read(&bytes)))
}

fn copy_literal_area_bitstring(
    view: &LiteralAreaObjectView<'_>,
) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
    if !matches!(
        view.shape(),
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
    ) {
        return Ok(None);
    }
    let projection = view
        .area()
        .joined_binary_projection(view.root())
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
    let bit_len = match &projection {
        JoinedFragmentBinaryProjection::Inline { bit_len, .. }
        | JoinedFragmentBinaryProjection::Leased { bit_len, .. } => *bit_len,
    };
    if !bit_len.is_multiple_of(8) {
        return Ok(None);
    }
    let byte_len =
        usize::try_from(bit_len / 8).map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    match projection {
        JoinedFragmentBinaryProjection::Leased {
            bit_start, owner, ..
        } if bit_start.is_multiple_of(8) => {
            let base = usize::try_from(bit_start / 8)
                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
            let end = base
                .checked_add(byte_len)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slice = owner
                .accessible_bytes()
                .get(base..end)
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            bytes.extend_from_slice(slice);
            return Ok(Some(bytes));
        }
        JoinedFragmentBinaryProjection::Inline { data, .. } => {
            if usize::try_from(bit_len.div_ceil(64)).ok() != Some(data.len()) {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            for word in data {
                let len = (byte_len - bytes.len()).min(8);
                bytes.extend_from_slice(&word.scalar_payload_bits().to_be_bytes()[..len]);
            }
            return Ok(Some(bytes));
        }
        _ => {}
    }
    let binary = view
        .area()
        .joined_binary_semantic_view(view.root())
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
    bytes.resize(byte_len, 0);
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = u64::try_from(index)
            .ok()
            .and_then(|index| index.checked_mul(8))
            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
        let (chunk, _) = binary
            .chunk_bits(start)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        *byte = (chunk >> 56) as u8;
    }
    Ok(Some(bytes))
}

fn insert_internal_ref_key(
    visited: &mut HashSet<InternalRefWalkKey>,
    key: InternalRefWalkKey,
) -> Result<bool, RegionSetTermProjectionRejection> {
    if visited.contains(&key) {
        return Ok(false);
    }
    visited
        .try_reserve(1)
        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    Ok(visited.insert(key))
}

fn visit_internal_refs_in_source(
    owner: &RegionSetOwner,
    source: &LiveB5Source<'_>,
    root: ExecutionWord,
    mut visit: impl FnMut([u32; 3]),
) -> Result<(), RegionSetTermProjectionRejection> {
    let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
    let mut stack = Vec::new();
    stack
        .try_reserve(1)
        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    stack.push(InternalRefWalkFrame::Value {
        word: root,
        root: true,
    });
    let mut visited = HashSet::new();

    let push_word = |stack: &mut Vec<InternalRefWalkFrame>,
                     word: ExecutionWord,
                     root: bool|
     -> Result<(), RegionSetTermProjectionRejection> {
        stack
            .try_reserve(1)
            .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
        stack.push(InternalRefWalkFrame::Value { word, root });
        Ok(())
    };

    while let Some(frame) = stack.pop() {
        match frame {
            InternalRefWalkFrame::Value {
                word,
                root: is_root,
            } => match word.decode().map_err(|_| malformed())? {
                DecodedExecutionWord::Direct(reference) => {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| malformed())?;
                    if !insert_internal_ref_key(
                        &mut visited,
                        InternalRefWalkKey::Direct(space, start),
                    )? {
                        continue;
                    }
                    if let Some(view) = DirectMapAllocationView::at(source, space, start)
                        .map_err(|_| malformed())?
                    {
                        view.visit_fields(|field| {
                            match field {
                                DirectMapAllocationField::PublicValue { value, .. } => {
                                    push_word(&mut stack, value, false).map_err(|_| {
                                        B5RelocationRejection::TraversalAllocationFailure
                                    })?;
                                }
                                DirectMapAllocationField::PrivateMapLink { target, .. } => {
                                    match target {
                                        DirectMapAllocationLink::Process { space, start, kind } => {
                                            stack.try_reserve(1).map_err(|_| {
                                                B5RelocationRejection::TraversalAllocationFailure
                                            })?;
                                            stack.push(InternalRefWalkFrame::DirectMap {
                                                space,
                                                start,
                                                kind,
                                            });
                                        }
                                        DirectMapAllocationLink::LiteralArea {
                                            reference,
                                            generation,
                                            kind,
                                        } => {
                                            stack.try_reserve(1).map_err(|_| {
                                                B5RelocationRejection::TraversalAllocationFailure
                                            })?;
                                            stack.push(InternalRefWalkFrame::LiteralMap {
                                                reference,
                                                generation,
                                                kind,
                                            });
                                        }
                                    }
                                }
                            }
                            Ok(())
                        })
                        .map_err(map_internal_ref_walk_rejection)?;
                        continue;
                    }
                    let end = direct_object_end(source, space, start)
                        .map_err(map_internal_ref_walk_rejection)?;
                    if kind == DirectKind::Cons {
                        if end != start + 2 {
                            return Err(malformed());
                        }
                        for index in (0..2).rev() {
                            let child = source
                                .word(space, start + index)
                                .map_err(|_| malformed())?
                                .decode_execution()
                                .map_err(|_| malformed())?;
                            push_word(&mut stack, child, false)?;
                        }
                        continue;
                    }
                    let header = match source
                        .word(space, start)
                        .map_err(|_| malformed())?
                        .decode_control()
                        .map_err(|_| malformed())?
                    {
                        ObjectStorageControl::Header(header) => header,
                        _ => return Err(malformed()),
                    };
                    match header.kind() {
                        ObjectKind::Ref => {
                            let payload = source
                                .direct_ref_payload(space, start, header)
                                .map_err(|_| malformed())?;
                            let mut words = [0; 3];
                            let ids = payload.ids();
                            let len = ids.len().min(3);
                            words[..len].copy_from_slice(&ids[..len]);
                            visit(words);
                        }
                        ObjectKind::BigInt => {
                            source
                                .direct_bigint_view(space, start, header)
                                .map_err(|_| malformed())?;
                        }
                        ObjectKind::Float => {
                            source
                                .direct_float_bits(space, start, header)
                                .map_err(|_| malformed())?;
                        }
                        ObjectKind::Tuple => {
                            let arity =
                                usize::try_from(header.payload_words()).map_err(|_| malformed())?;
                            if start
                                .checked_add(arity)
                                .and_then(|payload_end| payload_end.checked_add(1))
                                != Some(end)
                            {
                                return Err(malformed());
                            }
                            for index in (0..arity).rev() {
                                let child = source
                                    .word(space, start + 1 + index)
                                    .map_err(|_| malformed())?
                                    .decode_execution()
                                    .map_err(|_| malformed())?;
                                push_word(&mut stack, child, false)?;
                            }
                        }
                        ObjectKind::Binary | ObjectKind::BitBinary => {
                            source
                                .validate_binary_window(space, start, header)
                                .map_err(|_| malformed())?;
                        }
                        _ => return Err(malformed()),
                    }
                }
                DecodedExecutionWord::External(reference) => {
                    let slot = NonZeroU32::new(reference.owner_slot()).ok_or_else(malformed)?;
                    let qualified = owner
                        .descriptor_reference_in_source(slot, Some(source))
                        .map_err(|_| malformed())?;
                    if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                        let (area_slot, _) = source
                            .literal_area_binding(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| malformed())?;
                        let key = InternalRefWalkKey::External(
                            internal_ref_external_kind_key(reference.kind()),
                            reference.owner_slot(),
                            reference.word_offset(),
                        );
                        if !insert_internal_ref_key(&mut visited, key)? {
                            continue;
                        }
                        let map_kind = if is_root {
                            LiteralAreaMapAllocationView::public_root_kind(
                                source,
                                reference,
                                RelocationWordLocation::Root(0),
                            )
                        } else {
                            LiteralAreaMapAllocationView::public_value_kind(
                                source,
                                reference,
                                RelocationWordLocation::Root(0),
                            )
                        }
                        .map_err(|_| malformed())?;
                        if let Some(kind) = map_kind {
                            stack
                                .try_reserve(1)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            stack.push(InternalRefWalkFrame::LiteralMap {
                                reference,
                                generation: area_slot.generation,
                                kind,
                            });
                            continue;
                        }
                        let view = LiteralAreaObjectView::at(
                            source,
                            reference,
                            RelocationWordLocation::Root(0),
                        )
                        .map_err(|_| malformed())?;
                        for index in (0..view.physical_words()).rev() {
                            if let Some(child) = view
                                .public_value_at(index, RelocationWordLocation::Root(0))
                                .map_err(|_| malformed())?
                            {
                                push_word(&mut stack, child, false)?;
                            }
                        }
                        continue;
                    }
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| malformed())?;
                    let key = InternalRefWalkKey::External(
                        internal_ref_external_kind_key(reference.kind()),
                        reference.owner_slot(),
                        reference.word_offset(),
                    );
                    if !insert_internal_ref_key(&mut visited, key)? {
                        continue;
                    }
                    match qualified.kind {
                        DescriptorRecordKind::ResidentRef => {
                            let ResidentDescriptorView::Ref(descriptor) = owner
                                .project_descriptor_in_source(qualified, Some(source))
                                .map_err(|_| malformed())?
                            else {
                                return Err(malformed());
                            };
                            if descriptor.identity.is_internal() {
                                visit(descriptor.identity.words());
                            }
                        }
                        DescriptorRecordKind::ResidentFun => {
                            let projection = owner
                                .project_fun_descriptor_in_source(qualified, Some(source))
                                .map_err(|_| malformed())?;
                            for child in projection.environment.iter().rev().copied() {
                                push_word(&mut stack, child, false)?;
                            }
                        }
                        DescriptorRecordKind::ResidentNativeRecord => {
                            let ResidentDescriptorView::NativeRecord(record) = owner
                                .project_descriptor_in_source(qualified, Some(source))
                                .map_err(|_| malformed())?
                            else {
                                return Err(malformed());
                            };
                            for child in record.values().iter().rev().copied() {
                                push_word(&mut stack, child, false)?;
                            }
                            push_word(&mut stack, record.definition(), false)?;
                        }
                        DescriptorRecordKind::ResidentMatchContext => {
                            let ResidentDescriptorView::MatchContext(context) = owner
                                .project_descriptor_in_source(qualified, Some(source))
                                .map_err(|_| malformed())?
                            else {
                                return Err(malformed());
                            };
                            push_word(&mut stack, context.source, false)?;
                        }
                        DescriptorRecordKind::Vacant
                        | DescriptorRecordKind::ResidentMagicRef
                        | DescriptorRecordKind::ResidentPort
                        | DescriptorRecordKind::ResidentResource
                        | DescriptorRecordKind::ResidentPid
                        | DescriptorRecordKind::ResidentBinaryLease
                        | DescriptorRecordKind::ResidentLiteralArea => {}
                    }
                }
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::LocalPid { .. }
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::EmptyTuple => {}
                DecodedExecutionWord::NonValue => return Err(malformed()),
            },
            InternalRefWalkFrame::DirectMap { space, start, kind } => {
                let key = InternalRefWalkKey::DirectMap(space, start, kind);
                if !insert_internal_ref_key(&mut visited, key)? {
                    continue;
                }
                let view = DirectMapAllocationView::at(source, space, start)
                    .map_err(|_| malformed())?
                    .ok_or_else(malformed)?;
                if view.kind() != kind || !view.is_private() {
                    return Err(malformed());
                }
                view.visit_fields(|field| {
                    match field {
                        DirectMapAllocationField::PublicValue { value, .. } => {
                            push_word(&mut stack, value, false)
                                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                        }
                        DirectMapAllocationField::PrivateMapLink { target, .. } => match target {
                            DirectMapAllocationLink::Process { space, start, kind } => {
                                stack.try_reserve(1).map_err(|_| {
                                    B5RelocationRejection::TraversalAllocationFailure
                                })?;
                                stack.push(InternalRefWalkFrame::DirectMap { space, start, kind });
                            }
                            DirectMapAllocationLink::LiteralArea {
                                reference,
                                generation,
                                kind,
                            } => {
                                stack.try_reserve(1).map_err(|_| {
                                    B5RelocationRejection::TraversalAllocationFailure
                                })?;
                                stack.push(InternalRefWalkFrame::LiteralMap {
                                    reference,
                                    generation,
                                    kind,
                                });
                            }
                        },
                    }
                    Ok(())
                })
                .map_err(map_internal_ref_walk_rejection)?;
            }
            InternalRefWalkFrame::LiteralMap {
                reference,
                generation,
                kind,
            } => {
                let key = InternalRefWalkKey::LiteralMap(
                    reference.owner_slot(),
                    reference.word_offset(),
                    kind,
                );
                if !insert_internal_ref_key(&mut visited, key)? {
                    continue;
                }
                let (slot, _) = source
                    .literal_area_map_binding(reference, kind, RelocationWordLocation::Root(0))
                    .map_err(|_| malformed())?;
                if slot.generation != generation {
                    return Err(malformed());
                }
                let view = LiteralAreaMapAllocationView::at(
                    source,
                    reference,
                    kind,
                    RelocationWordLocation::Root(0),
                )
                .map_err(|_| malformed())?;
                view.visit_fields(
                    |field| {
                        match field {
                            LiteralAreaMapAllocationField::PublicValue { value } => {
                                push_word(&mut stack, value, false).map_err(|_| {
                                    B5RelocationRejection::TraversalAllocationFailure
                                })?;
                            }
                            LiteralAreaMapAllocationField::PrivateMapLink { reference, kind } => {
                                let (slot, _) = source
                                    .literal_area_map_binding(
                                        reference,
                                        kind,
                                        RelocationWordLocation::Root(0),
                                    )
                                    .map_err(|_| {
                                        B5RelocationRejection::PrivateDescriptorEscaped {
                                            location: RelocationWordLocation::Root(0),
                                        }
                                    })?;
                                stack.try_reserve(1).map_err(|_| {
                                    B5RelocationRejection::TraversalAllocationFailure
                                })?;
                                stack.push(InternalRefWalkFrame::LiteralMap {
                                    reference,
                                    generation: slot.generation,
                                    kind,
                                });
                            }
                        }
                        Ok(())
                    },
                    RelocationWordLocation::Root(0),
                )
                .map_err(map_internal_ref_walk_rejection)?;
            }
        }
    }
    Ok(())
}

impl<'owner> RegionSetTermReadLoan<'owner> {
    /// Capture one tuple child for the fenced ETF encoder.
    ///
    /// The returned word grants no projection or ownership. The caller keeps
    /// its exact heap and yielding-holder claim while retaining it, and rejoins
    /// this same heap's immutable reader before inspecting it again.
    ///
    /// # Errors
    /// Rejects malformed source storage or a missing tuple ordinal.
    #[doc(hidden)]
    pub fn etf_encode_tuple_child(
        &self,
        word: ExecutionWord,
        index: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermProjectionRejection> {
        self.with_term_ref(word, |term| {
            term.with_tuple_element(index, |child| child.word)
        })
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Capture a definition-order record value for retained ETF traversal.
    ///
    /// # Errors
    /// Rejects malformed source storage; non-records and absent fields return
    /// `None`. Retention requires the original heap's movement claim.
    #[doc(hidden)]
    pub fn etf_encode_record_child(
        &self,
        word: ExecutionWord,
        index: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermProjectionRejection> {
        self.with_term_ref(word, |term| {
            term.with_native_record_field_at(index, |child| child.word)
        })
        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Capture one fun environment child without opening another owner reader.
    ///
    /// # Errors
    /// Rejects malformed fun storage or a missing environment ordinal.
    #[doc(hidden)]
    pub fn etf_encode_fun_child(
        &self,
        word: ExecutionWord,
        index: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermProjectionRejection> {
        self.with_term_ref(word, |term| term.fun_environment_element(index))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
    }

    /// Borrow one original match context and its checked window until this
    /// immutable reader ends. No heap or root ownership is retained.
    ///
    /// # Errors
    /// Rejects stale context, source, backing or cursor storage.
    #[doc(hidden)]
    pub fn borrow_scalar_binary_context<'loan>(
        &'loan self,
        word: ExecutionWord,
    ) -> Result<Option<RegionSetScalarBinaryMatch<'loan>>, RegionSetTermProjectionRejection> {
        let decoded = word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = self
            .source_for(decoded)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(source) = source else {
            return Ok(None);
        };
        let term = RegionSetTermRef {
            owner: self.owner,
            source: Some(source),
            word,
            _thread_bound: PhantomData,
        };
        let Some(view) = term.prepare_binary_match_source_with_window(source, &mut None)? else {
            return Ok(None);
        };
        if !view.has_original_context_cursor() {
            return Ok(None);
        }
        let DecodedExecutionWord::External(reference) = decoded else {
            return Ok(None);
        };
        let context = source
            .project_match_context((reference.owner_slot() - 1) as usize)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(Some(RegionSetScalarBinaryMatch {
            word,
            source: view,
            cursor: &context.bit_position,
        }))
    }

    #[inline]
    pub(super) fn source_for<'loan>(
        &'loan self,
        decoded: DecodedExecutionWord,
    ) -> Result<Option<&'loan LiveB5Source<'owner>>, RegionSetTermRefRejection> {
        if self.qualified_core.is_none()
            && !matches!(
                decoded,
                DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_)
            )
        {
            // Keep admission lazy for an immediate-only loan, but never
            // discard an original source already opened for its compound.
            return Ok(self.source.get());
        }
        if self.source.get().is_none() {
            let source = LiveB5Source::open_detach_in(self.owner, self.qualified_core)
                .map_err(map_root_storage_rejection)
                .map_err(RegionSetTermRefRejection::Root)?;
            let _ = self.source.set(source);
        }
        Ok(self.source.get())
    }

    // Classification itself qualifies the exact coordinate and payload. It
    // needs this loan's source, without a preceding duplicate root admission.
    pub(super) fn classify_word(
        &self,
        word: ExecutionWord,
    ) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        let decoded = word.decode().map_err(|_| {
            map_live_semantic_rejection(PersistentMapRejection::InvalidFragmentWord)
        })?;
        let source = self
            .source_for(decoded)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        RegionSetTermRef {
            owner: self.owner,
            word,
            source,
            _thread_bound: PhantomData,
        }
        .class_from_decoded(decoded)
    }

    /// Lend one exact owner-joined word through this shared lexical source.
    ///
    /// The root is decoded and qualified on every call. Any yielded view is
    /// confined to the callback and cannot outlive this loan.
    #[doc(hidden)]
    pub fn with_term_ref<R>(
        &self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let decoded = word.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        let source = self.source_for(decoded)?;
        self.owner
            .validate_decoded_owner_term_in_source(decoded, source)?;
        Ok(read(RegionSetTermRef {
            owner: self.owner,
            word,
            source,
            _thread_bound: PhantomData,
        }))
    }

    /// Lend two exact owner-joined words through one shared source.
    ///
    /// Validation preserves left-to-right order. Both yielded views are
    /// confined to the callback and cannot outlive this loan.
    #[doc(hidden)]
    pub fn with_term_ref_pair<R>(
        &self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        let left_decoded = left.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        let left_source = self.source_for(left_decoded)?;
        self.owner
            .validate_decoded_owner_term_in_source(left_decoded, left_source)?;

        let right_decoded = right.decode().map_err(|error| {
            RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
        })?;
        let right_source = self.source_for(right_decoded)?;
        self.owner
            .validate_decoded_owner_term_in_source(right_decoded, right_source)?;

        let source = self.source.get();
        Ok(read(
            RegionSetTermRef {
                owner: self.owner,
                word: left,
                source,
                _thread_bound: PhantomData,
            },
            RegionSetTermRef {
                owner: self.owner,
                word: right,
                source,
                _thread_bound: PhantomData,
            },
        ))
    }
}

impl RegionSetOwner {
    /// Run several lexical term reads under one lazily opened immutable source.
    ///
    /// Each word is decoded and qualified at its own read, while owner-backed
    /// projections reuse the source opened by the first such read. The callback
    /// cannot retain the loan, and the source is dropped before this method
    /// returns.
    #[doc(hidden)]
    pub fn with_owner_term_read_loan<R>(
        &self,
        visit: impl for<'loan> FnOnce(&RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        self.with_owner_term_read_loan_in(None, visit)
    }

    pub(super) fn with_owner_term_read_loan_in<R>(
        &self,
        qualified_core: Option<&RegionSetCore>,
        visit: impl for<'loan> FnOnce(&RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        let loan = RegionSetTermReadLoan {
            owner: self,
            qualified_core,
            source: std::cell::OnceCell::new(),
            _thread_bound: PhantomData,
        };
        visit(&loan)
    }
}

impl RegionSetNumber {
    /// Classify one numeric projection for `bs_create_bin` sizing.
    #[must_use]
    pub fn binary_size_integer(&self) -> RegionSetBinarySizeInteger {
        match self {
            Self::Small(value) if *value >= 0 => {
                RegionSetBinarySizeInteger::Nonnegative(*value as u64)
            }
            Self::Small(_) => RegionSetBinarySizeInteger::Negative,
            Self::BigInt(value) => match value.sign() {
                NumBigIntSign::Minus => RegionSetBinarySizeInteger::Negative,
                NumBigIntSign::NoSign => RegionSetBinarySizeInteger::Nonnegative(0),
                NumBigIntSign::Plus => value.to_u64().map_or(
                    RegionSetBinarySizeInteger::PositiveOverflow,
                    RegionSetBinarySizeInteger::Nonnegative,
                ),
            },
            Self::Float(_) => RegionSetBinarySizeInteger::NotInteger,
        }
    }
}

pub(super) fn map_live_semantic_rejection(
    rejection: PersistentMapRejection,
) -> RegionSetTermProjectionRejection {
    match rejection {
        PersistentMapRejection::Storage { .. }
        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
            RegionSetTermProjectionRejection::Allocation
        }
        _ => RegionSetTermProjectionRejection::OwnerStorageMalformed,
    }
}

impl RegionSetNativeRecordRef<'_> {
    /// Return the exact definition tuple word while this record borrow is live.
    ///
    /// The caller may use it only inside the current owner operation to keep
    /// the original definition graph in its prepared root inventory.
    #[doc(hidden)]
    pub(super) const fn definition_word(&self) -> ExecutionWord {
        self.definition.word
    }

    /// Canonical defining module identity.
    #[must_use]
    pub fn module(&self) -> &Atom {
        self.definition.module().atom()
    }

    /// Canonical record name identity.
    #[must_use]
    pub fn name(&self) -> &Atom {
        self.definition.name().atom()
    }

    /// Whether the source record is exported from its defining module.
    #[must_use]
    pub fn is_exported(&self) -> bool {
        self.definition.is_exported()
    }

    /// Exact number of value fields in the source instance.
    #[must_use]
    pub fn field_count(&self) -> usize {
        self.field_count
    }

    pub(super) fn value_word(
        &self,
        index: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermProjectionRejection> {
        match &self.values {
            RegionSetNativeRecordValues::Descriptor(descriptor) => {
                Ok(descriptor.values().get(index).copied())
            }
            RegionSetNativeRecordValues::LiteralArea(view) => view
                .public_value_at(
                    index
                        .checked_add(2)
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                    RelocationWordLocation::Root(0),
                )
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
        }
    }

    /// Canonical field identity at one definition-order index.
    #[must_use]
    pub fn field_name(&self, index: usize) -> Option<&Atom> {
        self.definition.field_name(index).map(AtomIndex::atom)
    }

    /// Resolve one canonical field identity to its zero-based value index.
    #[must_use]
    pub fn field_index(&self, field: &Atom) -> Option<usize> {
        (0..self.field_count()).position(|index| self.field_name(index) == Some(field))
    }
}

impl RegionSetFunMetadata {
    /// Canonical defining module.
    #[must_use]
    pub fn module(&self) -> &AtomIndex {
        &self.module
    }

    /// Canonical function name or wire-local placeholder.
    #[must_use]
    pub fn function(&self) -> &AtomIndex {
        &self.function
    }

    /// Consume this metadata and return its canonical module and function names.
    ///
    /// The remaining metadata retires with this value. Captured environment
    /// values remain in their original RegionSet owner.
    #[must_use]
    #[doc(hidden)]
    pub fn into_names(self) -> (AtomIndex, AtomIndex) {
        (self.module, self.function)
    }

    /// Optional canonical creator identity.
    #[must_use]
    pub fn creator(&self) -> Option<&Pid> {
        self.creator.as_ref()
    }

    /// Module digest carried by a local fun.
    #[must_use]
    pub const fn new_uniq(&self) -> Option<&[u8; 16]> {
        self.new_uniq.as_ref()
    }

    /// Callable arity, excluding captured values.
    #[must_use]
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Loaded lambda label or the unresolved wire sentinel.
    #[must_use]
    pub const fn fun_label(&self) -> u32 {
        self.fun_label
    }

    /// Fun-table identity fields retained from the BEAM value.
    #[must_use]
    pub const fn index(&self) -> u32 {
        self.index
    }

    /// Legacy fun-table index.
    #[must_use]
    pub const fn old_index(&self) -> i32 {
        self.old_index
    }

    /// Legacy fun uniqueness value.
    #[must_use]
    pub const fn old_uniq(&self) -> u32 {
        self.old_uniq
    }

    /// Whether this is a local closure or external function value.
    #[must_use]
    pub const fn kind(&self) -> FunKind {
        self.kind
    }

    /// Number of captured values.
    #[must_use]
    pub const fn environment_len(&self) -> usize {
        self.environment_len
    }
}

impl From<RegionSetTermProjectionRejection> for RegionSetMapLookupRejection {
    fn from(rejection: RegionSetTermProjectionRejection) -> Self {
        Self::Projection(rejection)
    }
}

impl<'key> LexicalMapKey<'key> {
    fn scalar(self) -> SemanticScalar<'key> {
        match self {
            Self::Atom(atom) => SemanticScalar::Atom(
                crate::execution_word::persistent_map_store::SemanticAtom::from_str(atom),
            ),
            Self::Binary(data) => SemanticScalar::Binary(SemanticBinary::Borrowed {
                data,
                bit_start: 0,
                bit_len: data.len() as u64 * 8,
            }),
        }
    }

    fn matches(self, candidate: &SemanticValue<'_, SocketMessageObject<'_>>) -> bool {
        match (self, candidate) {
            (Self::Atom(key), SemanticValue::Scalar(SemanticScalar::Atom(candidate))) => {
                *candidate == key
            }
            (Self::Binary(key), SemanticValue::Scalar(SemanticScalar::Binary(binary))) => {
                binary.bit_len() == key.len() as u64 * 8
                    && key.iter().enumerate().all(|(index, byte)| {
                        binary
                            .chunk_bits(index as u64 * 8)
                            .is_some_and(|(bits, width)| width >= 8 && (bits >> 56) as u8 == *byte)
                    })
            }
            _ => false,
        }
    }
}

impl RegionSetMapValueRef<'_> {
    /// Project a small integer.
    pub fn as_small(&self) -> Option<i64> {
        match &self.value {
            SemanticValue::Scalar(SemanticScalar::Small(value)) => Some(value.value()),
            _ => None,
        }
    }

    /// Project an exact signed 64-bit integer, including boxed word-boundary values.
    ///
    /// # Errors
    /// Returns a malformed-source rejection if a canonical integer lacks its limb.
    pub fn as_i64(&self) -> Result<Option<i64>, RegionSetTermProjectionRejection> {
        let SemanticValue::Scalar(SemanticScalar::BigInt(value)) = &self.value else {
            return Ok(self.as_small());
        };
        if value.limb_count() != 1 {
            return Ok(None);
        }
        let magnitude = value
            .limb(0)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if value.negative() {
            if magnitude == 1_u64 << 63 {
                return Ok(Some(i64::MIN));
            }
            Ok(i64::try_from(magnitude).ok().and_then(i64::checked_neg))
        } else {
            Ok(i64::try_from(magnitude).ok())
        }
    }

    /// Project an atom without retaining the source backing.
    ///
    /// # Errors
    /// Returns a malformed-source rejection for an invalid atom name.
    pub fn as_atom(&self) -> Result<Option<Atom>, RegionSetTermProjectionRejection> {
        match &self.value {
            SemanticValue::Scalar(SemanticScalar::Atom(value)) => Atom::from_utf8(value.as_bytes())
                .map(Some)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
            _ => Ok(None),
        }
    }

    /// Test nil without traversing the source.
    pub fn is_nil(&self) -> bool {
        matches!(self.value, SemanticValue::Scalar(SemanticScalar::Nil))
    }

    /// Test the exact map shape without enumerating fields.
    ///
    /// # Errors
    /// Returns the original source projection rejection.
    pub fn is_map(&self) -> Result<bool, RegionSetTermProjectionRejection> {
        let SemanticValue::Object(object) = &self.value else {
            return Ok(false);
        };
        Ok(matches!(
            self.source
                .object_header(*object)
                .map_err(map_live_semantic_rejection)?,
            SemanticObjectHeader::Map { .. }
        ))
    }

    /// Lend whole binary bytes. Only this field is copied when needed.
    ///
    /// # Errors
    /// Returns the original projection or allocation rejection.
    pub fn with_binary_bytes<R>(
        &self,
        read: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let SemanticValue::Scalar(SemanticScalar::Binary(binary)) = &self.value else {
            return Ok(None);
        };
        if !binary.bit_len().is_multiple_of(8) {
            return Ok(None);
        }
        let (bytes, _) = crate::execution_word::persistent_map_store::copy_semantic_binary(*binary)
            .map_err(map_live_semantic_rejection)?;
        Ok(Some(read(&bytes)))
    }

    /// Lend one tuple child under the same original source.
    ///
    /// # Errors
    /// Returns a malformed-source or tuple-index rejection.
    pub fn with_tuple_element<R>(
        &self,
        index: usize,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        if matches!(
            self.value,
            SemanticValue::Scalar(SemanticScalar::EmptyTuple)
        ) {
            return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                index,
                arity: 0,
            });
        }
        let SemanticValue::Object(object) = &self.value else {
            return Ok(None);
        };
        let SemanticObjectHeader::Tuple { arity } = self
            .source
            .object_header(*object)
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        if index >= arity {
            return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { index, arity });
        }
        let value = self
            .source
            .object_field_value(*object, index)
            .map_err(map_live_semantic_rejection)?;
        Ok(Some(read(RegionSetMapValueRef {
            source: self.source,
            value,
            _thread_bound: PhantomData,
        })))
    }

    /// Lend a cons head and tail without detaching either.
    ///
    /// # Errors
    /// Returns the original source projection rejection.
    pub fn with_cons<R>(
        &self,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>, RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let SemanticValue::Object(object) = &self.value else {
            return Ok(None);
        };
        if !matches!(
            self.source
                .object_header(*object)
                .map_err(map_live_semantic_rejection)?,
            SemanticObjectHeader::Cons
        ) {
            return Ok(None);
        }
        let head = self
            .source
            .object_field_value(*object, 0)
            .map_err(map_live_semantic_rejection)?;
        let tail = self
            .source
            .object_field_value(*object, 1)
            .map_err(map_live_semantic_rejection)?;
        Ok(Some(read(
            RegionSetMapValueRef {
                source: self.source,
                value: head,
                _thread_bound: PhantomData,
            },
            RegionSetMapValueRef {
                source: self.source,
                value: tail,
                _thread_bound: PhantomData,
            },
        )))
    }

    /// Look up one exact atom key under a caller-supplied map bound.
    ///
    /// For HAMTs, `pair_limit` bounds the combined routed collision candidates
    /// from resident and immutable backing. Flat maps admit their full scan.
    ///
    /// # Errors
    /// Returns a limit refusal before excess candidate work, or a source rejection.
    pub fn with_atom_map_value<R>(
        &self,
        key: &Atom,
        pair_limit: usize,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetMapLookupRejection> {
        self.with_map_value(pair_limit, LexicalMapKey::Atom(key.as_str()), read)
    }

    /// Look up one exact binary key; atom keys never match binary names.
    ///
    /// For HAMTs, `pair_limit` bounds the combined routed collision candidates
    /// from resident and immutable backing. Flat maps admit their full scan.
    ///
    /// # Errors
    /// Returns a limit refusal before excess candidate work, or a source rejection.
    pub fn with_binary_map_value<R>(
        &self,
        key: &[u8],
        pair_limit: usize,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetMapLookupRejection> {
        self.with_map_value(pair_limit, LexicalMapKey::Binary(key), read)
    }

    fn with_store_route_value<R>(
        &self,
        route: &PersistentMapUpdateQueryRoute,
        key: LexicalMapKey<'_>,
        limit: usize,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetMapLookupRejection> {
        let count = route.candidate_count();
        if count > limit {
            return Err(RegionSetMapLookupRejection::Limit {
                pair_count: count,
                limit,
            });
        }
        for index in 0..count {
            let candidate = self
                .source
                .persistent_value(
                    route
                        .candidate_key(index)
                        .map_err(map_live_semantic_rejection)?,
                )
                .map_err(map_live_semantic_rejection)?;
            if key.matches(&candidate) {
                let value = self
                    .source
                    .persistent_value(
                        route
                            .candidate_value(index)
                            .map_err(map_live_semantic_rejection)?,
                    )
                    .map_err(map_live_semantic_rejection)?;
                return Ok(Some(read(RegionSetMapValueRef {
                    source: self.source,
                    value,
                    _thread_bound: PhantomData,
                })));
            }
        }
        Ok(None)
    }

    fn with_map_value<R>(
        &self,
        limit: usize,
        key: LexicalMapKey<'_>,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetMapLookupRejection> {
        let SemanticValue::Object(map) = &self.value else {
            return Ok(None);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = self
            .source
            .object_header(*map)
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        // Admit the immutable map collision bucket before key reads.
        if let SocketMessageObject::Persistent(SocketPersistentObject::Map(store)) = map {
            let hash =
                otp_internal_hash_scalar(&key.scalar()).map_err(map_live_semantic_rejection)?;
            let route = store
                .prepare_map_update_query_route(MapKeyHash64::from_raw(hash))
                .map_err(map_live_semantic_rejection)?;
            return self.with_store_route_value(&route, key, limit, read);
        }
        if let SocketMessageObject::Live(LiveSemanticObject::Resident(
            LiveResidentSemanticObject::Direct { space, start },
        )) = map
        {
            let view = DirectMapAllocationView::at(&self.source.live.source, *space, *start)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if let DirectMapAllocationKind::HamtHead { .. } = view.kind() {
                if view.is_private() {
                    return Err(RegionSetMapLookupRejection::Projection(
                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                    ));
                }
                let hash = MapKeyHash64::from_raw(
                    otp_internal_hash_scalar(&key.scalar()).map_err(map_live_semantic_rejection)?,
                );
                let route = direct_hamt_point_route(&self.source.live.source, *space, *start, hash)
                    .map_err(|_| {
                        RegionSetMapLookupRejection::Projection(
                            RegionSetTermProjectionRejection::OwnerStorageMalformed,
                        )
                    })?;
                let candidate_count = route.candidate_count();
                if candidate_count > limit {
                    return Err(RegionSetMapLookupRejection::Limit {
                        pair_count: candidate_count,
                        limit,
                    });
                }
                for index in 0..candidate_count {
                    let candidate_word = route
                        .candidate_key(&self.source.live.source, index)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let candidate = self
                        .source
                        .word_value(candidate_word)
                        .map_err(map_live_semantic_rejection)?;
                    if key.matches(&candidate) {
                        let value_word = route
                            .candidate_value(&self.source.live.source, index)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        let value = self
                            .source
                            .word_value(value_word)
                            .map_err(map_live_semantic_rejection)?;
                        return Ok(Some(read(RegionSetMapValueRef {
                            source: self.source,
                            value,
                            _thread_bound: PhantomData,
                        })));
                    }
                }
                return Ok(None);
            }
        }
        if let SocketMessageObject::Live(LiveSemanticObject::Resident(
            LiveResidentSemanticObject::LiteralArea {
                reference,
                generation,
            },
        )) = map
        {
            let location = RelocationWordLocation::Root(reference.word_offset() as usize);
            let (binding, _) = self
                .source
                .live
                .source
                .literal_area_binding(*reference, location)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if binding.generation != *generation {
                return Err(RegionSetMapLookupRejection::Projection(
                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                ));
            }
            let kind = LiteralAreaMapAllocationView::public_value_kind(
                &self.source.live.source,
                *reference,
                location,
            )
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if let Some(kind @ DirectMapAllocationKind::HamtHead { .. }) = kind {
                let hash = MapKeyHash64::from_raw(
                    otp_internal_hash_scalar(&key.scalar()).map_err(map_live_semantic_rejection)?,
                );
                let root = DirectHamtNodeRef::LiteralArea {
                    reference: *reference,
                    generation: *generation,
                    kind,
                };
                let route = super::map_allocation::direct_hamt_point_route_from_node(
                    &self.source.live.source,
                    root,
                    hash,
                )
                .map_err(|_| {
                    RegionSetMapLookupRejection::Projection(
                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                    )
                })?;
                let candidate_count = route.candidate_count();
                if candidate_count > limit {
                    return Err(RegionSetMapLookupRejection::Limit {
                        pair_count: candidate_count,
                        limit,
                    });
                }
                for index in 0..candidate_count {
                    let candidate_word = route
                        .candidate_key(&self.source.live.source, index)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let candidate = self
                        .source
                        .word_value(candidate_word)
                        .map_err(map_live_semantic_rejection)?;
                    if key.matches(&candidate) {
                        let value_word = route
                            .candidate_value(&self.source.live.source, index)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        let value = self
                            .source
                            .word_value(value_word)
                            .map_err(map_live_semantic_rejection)?;
                        return Ok(Some(read(RegionSetMapValueRef {
                            source: self.source,
                            value,
                            _thread_bound: PhantomData,
                        })));
                    }
                }
                return Ok(None);
            }
        }
        if pair_count > limit {
            return Err(RegionSetMapLookupRejection::Limit { pair_count, limit });
        }
        for index in 0..pair_count {
            let candidate = self
                .source
                .object_field_value(*map, index)
                .map_err(map_live_semantic_rejection)?;
            if key.matches(&candidate) {
                let value = self
                    .source
                    .object_field_value(*map, pair_count + index)
                    .map_err(map_live_semantic_rejection)?;
                return Ok(Some(read(RegionSetMapValueRef {
                    source: self.source,
                    value,
                    _thread_bound: PhantomData,
                })));
            }
        }
        Ok(None)
    }
}

impl core::ops::Deref for RegionSetPinnedRootScratch {
    type Target = [ExecutionWord];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'owner> RegionSetTermRef<'owner> {
    /// Lend the original key tuple of a checked Flat map.
    ///
    /// # Errors
    /// Returns a projection rejection for malformed or stale map storage.
    #[doc(hidden)]
    pub fn with_flat_map_keys<R>(
        &self,
        read: impl for<'child> FnOnce(RegionSetTermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let shape = self
            .owner
            .map_update_direct_flat_shape(self.word)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(shape.map(|shape| {
            read(RegionSetTermRef {
                owner: self.owner,
                source: self.source,
                word: shape.keys_tuple,
                _thread_bound: PhantomData,
            })
        }))
    }

    /// Copy a checked Flat map's original key tuple into a retained slot.
    ///
    /// # Errors
    /// Returns a projection rejection without modifying the output slot.
    #[doc(hidden)]
    pub fn project_flat_map_keys_into(
        &self,
        output: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.with_flat_map_keys(|keys| *output = keys.word)
            .map(|keys| keys.is_some())
    }

    /// Copy the inert word while an internal source-qualified visitor is
    /// running. This grants no projection authority; storage consumers must
    /// keep the word within the same synchronous owner transaction.
    pub(in crate::execution_word) const fn execution_word(&self) -> ExecutionWord {
        self.word
    }

    pub(super) fn semantic_source(
        &self,
    ) -> Result<LiveRegionSemanticSource<'_>, PersistentMapRejection> {
        match self.source {
            Some(source) => {
                LiveRegionSemanticSource::from_open_source(self.owner, source, self.word)
            }
            None => LiveRegionSemanticSource::new(self.owner, self.word),
        }
    }

    /// Compare two owner-joined values by their exact BEAM identity.
    ///
    /// This is the predicate used by `erts_debug:same/2`, not semantic term
    /// equality. Internal PID and Port values are BEAM immediates, so their
    /// canonical local identities and global exports compare independently
    /// of the private B5 descriptor coordinate. Other boxed values require
    /// the same execution word.
    /// Both views must belong to the same resident owner.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the two views belong to different
    /// resident owners or their joined descriptor storage is malformed.
    pub fn same_tagged_word(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        if !core::ptr::eq(self.owner, other.owner) {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        if self.word == other.word {
            return Ok(true);
        }
        if let (Some(left), Some(right)) = (
            self.global_export_identity()?,
            other.global_export_identity()?,
        ) {
            return Ok(left == right);
        }
        Ok(
            match (
                self.external_identity_descriptor()?,
                other.external_identity_descriptor()?,
            ) {
                (
                    Some(ResidentDescriptorView::Pid(left)),
                    Some(ResidentDescriptorView::Pid(right)),
                ) => left.identity.same_exact_local_identity(&right.identity),
                (
                    Some(ResidentDescriptorView::Port(left)),
                    Some(ResidentDescriptorView::Port(right)),
                ) => left.identity.internal_domain().is_some_and(|domain| {
                    right.identity.local_parts(domain) == Some(left.identity.id())
                }),
                _ => false,
            },
        )
    }

    /// Capture this value for one later terminal build in the same call.
    ///
    /// The returned pin is opaque and move-only. Rejoining it validates the
    /// exact term domain, owner generation, scope epoch, and captured root.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection only if the borrowed owner marker is
    /// unexpectedly unavailable.
    pub fn pin(&self) -> Result<RegionSetPinnedTerm, RegionSetTermProjectionRejection> {
        let stamp = self
            .owner
            .publication_marker()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .pin_receipt();
        Ok(RegionSetPinnedTerm {
            stamp,
            word: self.word,
            _thread_bound: PhantomData,
        })
    }

    /// Return the bounded structural length used by size-sensitive callers.
    ///
    /// Whole binaries, tuples, and maps retain exact constant-time lengths.
    /// Lists have no cached length, so only `cons_cell_limit` spine cells are
    /// examined. Proper and improper lists count the same number of cons
    /// cells. Nil, partial bitstrings, and every other value family return the
    /// nonzero fallback `1`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the root or a traversed list cell
    /// is malformed for this exact owner.
    pub fn bounded_structural_len(
        &self,
        cons_cell_limit: u32,
    ) -> Result<u32, RegionSetTermProjectionRejection> {
        // The lexical loan already joins the root to this published owner.
        // Qualify only the selected shape and traversed cons coordinates.
        fn saturating_u32(value: usize) -> u32 {
            u32::try_from(value).unwrap_or(u32::MAX)
        }

        match self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::EmptyTuple => Ok(0),
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil => Ok(1),
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            DecodedExecutionWord::Direct(reference) => match reference.kind() {
                DirectKind::Cons => {
                    let source = LiveB5Source::open_region_set_detach(self.owner)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let mut count = 0_u32;
                    let mut word = self.word;
                    while count < cons_cell_limit {
                        let DecodedExecutionWord::Direct(reference) = word
                            .decode()
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        else {
                            break;
                        };
                        if reference.kind() != DirectKind::Cons {
                            break;
                        }
                        let (space, start, kind) = source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        if kind != DirectKind::Cons {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        word = source
                            .word(space, start + 1)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                            .decode_execution()
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        count += 1;
                    }
                    Ok(count)
                }
                DirectKind::Boxed => {
                    let source = LiveB5Source::open_region_set_detach(self.owner)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if kind != DirectKind::Boxed {
                        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                    }
                    let header = match source
                        .word(space, start)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .decode_control()
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    {
                        ObjectStorageControl::Header(header) => header,
                        _ => {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                    };
                    match header.kind() {
                        ObjectKind::Tuple => usize::try_from(header.payload_words())
                            .map(saturating_u32)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
                        ObjectKind::Binary => {
                            let window = source
                                .validate_binary_window(space, start, header)
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                            if !window.bit_len.is_multiple_of(8) {
                                return Err(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                );
                            }
                            Ok(u32::try_from(window.bit_len / 8).unwrap_or(u32::MAX))
                        }
                        ObjectKind::FlatMap | ObjectKind::HamtMap => {
                            let view = DirectMapAllocationView::at(&source, space, start)
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?
                                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                            if view.is_private() {
                                return Err(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                );
                            }
                            let pairs = match view.kind() {
                                DirectMapAllocationKind::FlatMap { pair_count } => pair_count,
                                DirectMapAllocationKind::HamtHead { map_size, .. } => map_size,
                                _ => {
                                    return Err(
                                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                    );
                                }
                            };
                            Ok(saturating_u32(pairs))
                        }
                        ObjectKind::BitBinary => Ok(1),
                        _ => Ok(1),
                    }
                }
            },
            DecodedExecutionWord::External(reference) => {
                let source = LiveB5Source::open_region_set_detach(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let one_based_slot = NonZeroU32::new(reference.owner_slot())
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let qualified = self
                    .owner
                    .descriptor_reference_in_source(one_based_slot, Some(&source))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                match qualified.kind {
                    DescriptorRecordKind::ResidentLiteralArea => {
                        let kind = LiteralAreaMapAllocationView::public_value_kind(
                            &source,
                            reference,
                            RelocationWordLocation::Root(0),
                        )
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        match kind {
                            Some(DirectMapAllocationKind::FlatMap { pair_count }) => {
                                Ok(saturating_u32(pair_count))
                            }
                            Some(DirectMapAllocationKind::HamtHead { map_size, .. }) => {
                                Ok(saturating_u32(map_size))
                            }
                            Some(_) => Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
                            None => Ok(1),
                        }
                    }
                    _ => Ok(1),
                }
            }
        }
    }

    /// Project the BEAM-visible family without exposing resident storage.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn class(&self) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        let decoded = self.word.decode().map_err(|_| {
            map_live_semantic_rejection(PersistentMapRejection::InvalidFragmentWord)
        })?;
        self.class_from_decoded(decoded)
    }

    pub(super) fn class_from_decoded(
        &self,
        decoded: DecodedExecutionWord,
    ) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        if let Some(class) =
            qualified_decoded_immediate_term_class(self.owner, decoded, self.source)
                .map_err(map_live_semantic_rejection)?
        {
            return Ok(class);
        }
        if let DecodedExecutionWord::External(reference) = decoded
            && self
                .owner
                .core
                .as_deref()
                .and_then(|core| {
                    core.cold
                        .get(reference.owner_slot().checked_sub(1)? as usize)
                })
                .is_some_and(|slot| matches!(slot.record, ColdRecord::LiteralArea(_)))
            && let Some(Some(class)) = self.with_literal_area_object(|view| {
                let class = match view.shape() {
                    FragmentObjectShape::Cons => LexicalTermClass::ListCell,
                    FragmentObjectShape::Tuple => LexicalTermClass::Tuple {
                        arity: view.physical_words() - 1,
                    },
                    FragmentObjectShape::Float => LexicalTermClass::Float,
                    FragmentObjectShape::BigInt => LexicalTermClass::Integer,
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                        LexicalTermClass::Binary {
                            bit_len: literal_area_binary_match_bit_len(&view)?
                                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                        }
                    }
                    _ => return Ok(None),
                };
                Ok(Some(class))
            })?
        {
            return Ok(class);
        }
        if let Some(source) = self.source {
            source.ensure_domain_live().map_err(|_| {
                map_live_semantic_rejection(PersistentMapRejection::InvalidFragmentProjection)
            })?;
            if let Some(class) = self
                .class_in_open_source(source, decoded)
                .map_err(map_live_semantic_rejection)?
            {
                return Ok(class);
            }
        }
        let source = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        crate::execution_word::persistent_map_store::lexical_term_class(&source)
            .map_err(map_live_semantic_rejection)
    }

    // Classification retains the same root and payload validators while avoiding
    // wire identity normalization, which only semantic identity operations need.
    fn class_in_open_source(
        &self,
        source: &LiveB5Source<'_>,
        decoded: DecodedExecutionWord,
    ) -> Result<Option<LexicalTermClass>, PersistentMapRejection> {
        let invalid = || PersistentMapRejection::InvalidFragmentProjection;
        let class = match decoded {
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                if kind == DirectKind::Cons {
                    LexicalTermClass::ListCell
                } else {
                    let header = LiveRegionSemanticSource::direct_header(source, space, start)?;
                    match header.kind() {
                        ObjectKind::Ref => {
                            source
                                .direct_ref_payload(space, start, header)
                                .map_err(|_| invalid())?;
                            LexicalTermClass::Reference
                        }
                        ObjectKind::BigInt => {
                            source
                                .direct_bigint_view(space, start, header)
                                .map_err(|_| invalid())?;
                            LexicalTermClass::Integer
                        }
                        ObjectKind::Float => {
                            source
                                .direct_float_bits(space, start, header)
                                .map_err(|_| invalid())?;
                            LexicalTermClass::Float
                        }
                        ObjectKind::Tuple => LexicalTermClass::Tuple {
                            arity: usize::try_from(header.payload_words())
                                .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                        },
                        ObjectKind::HamtMap => {
                            let view = DirectMapAllocationView::at(source, space, start)
                                .map_err(|_| invalid())?
                                .ok_or_else(invalid)?;
                            let DirectMapAllocationKind::HamtHead { map_size, .. } = view.kind()
                            else {
                                return Err(invalid());
                            };
                            if view.is_private() {
                                return Err(invalid());
                            }
                            LexicalTermClass::Map { pairs: map_size }
                        }
                        ObjectKind::FlatMap => {
                            let pair_count = usize::try_from(header.payload_words())
                                .ok()
                                .and_then(|payload| payload.checked_sub(2))
                                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                            let stored_count = source
                                .word(space, start + 1)
                                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                                .raw();
                            if u64::try_from(pair_count).ok() != Some(stored_count) {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            LexicalTermClass::Map { pairs: pair_count }
                        }
                        ObjectKind::Binary | ObjectKind::BitBinary => LexicalTermClass::Binary {
                            bit_len: source
                                .validate_binary_window(space, start, header)
                                .map_err(|_| invalid())?
                                .bit_len,
                        },
                        _ => return Err(invalid()),
                    }
                }
            }
            DecodedExecutionWord::External(reference) => {
                let qualified =
                    LiveRegionSemanticSource::qualified_descriptor(self.owner, source, reference)?;
                if matches!(qualified.kind, DescriptorRecordKind::ResidentLiteralArea) {
                    // Store and area roots retain their selected semantic projection.
                    return Ok(None);
                }
                if qualified.kind == DescriptorRecordKind::ResidentFun {
                    self.owner
                        .project_fun_descriptor_in_source(qualified, Some(source))
                        .map_err(|_| invalid())?;
                    return Ok(Some(LexicalTermClass::Function));
                }
                match self
                    .owner
                    .project_descriptor_in_source(qualified, Some(source))
                    .map_err(|_| invalid())?
                {
                    ResidentDescriptorView::Ref(value) => {
                        SemanticLocalIdentity::reference(value.identity.ids())?;
                        LexicalTermClass::Reference
                    }
                    ResidentDescriptorView::MagicRef(value) => {
                        SemanticLocalIdentity::reference(value.identity.ids())?;
                        LexicalTermClass::Reference
                    }
                    ResidentDescriptorView::Pid(_) => LexicalTermClass::Pid,
                    ResidentDescriptorView::Port(_) => LexicalTermClass::Port,
                    ResidentDescriptorView::Resource(_) => LexicalTermClass::Resource,
                    ResidentDescriptorView::NativeRecord(record) => {
                        LexicalTermClass::NativeRecord {
                            fields: record.field_count(),
                        }
                    }
                    ResidentDescriptorView::BinaryLease(_)
                    | ResidentDescriptorView::MatchContext(_) => return Err(invalid()),
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(class))
    }

    /// Project the exact OTP lexical role used by UTF construction sizing.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn otp_utf_sizing_role(
        &self,
    ) -> Result<crate::execution_word::OtpUtfSizingRole, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_otp_utf_sizing_role(&source).map_err(map_live_semantic_rejection)
    }

    /// Read native-resource map fields under this exact lexical owner.
    ///
    /// Keys name owner, resource, optional buffer and numeric fields in that
    /// order. The callback debits observed map and numeric work before source
    /// traversal or fallible output storage. The source remains rooted while
    /// each exact existing resource identity is cloned.
    ///
    /// # Errors
    /// Returns a projection refusal for malformed storage or numeric capacity.
    #[doc(hidden)]
    pub fn owner_resource_map_fields(
        &self,
        expected: &crate::Pid,
        keys: [&Atom; 4],
        read_number: bool,
        mut charge: impl FnMut(usize),
    ) -> Result<
        Option<crate::execution_word::persistent_map_store::RegionSetOwnerResourceMapFields>,
        RegionSetTermProjectionRejection,
    > {
        let source = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        crate::execution_word::persistent_map_store::lexical_owner_resource_map_fields(
            &source,
            expected,
            keys,
            read_number,
            &mut charge,
        )
        .map_err(map_live_semantic_rejection)
    }

    /// Lend a map field selected by exact atom identity.
    ///
    /// `pair_limit` admits routed HAMT collision candidates across both
    /// resident and immutable backing, or the complete scan of a Flat map.
    ///
    /// # Errors
    /// Returns a limit refusal before excess candidate work, or a source rejection.
    pub fn with_atom_map_value<R>(
        &self,
        key: &Atom,
        pair_limit: usize,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetMapLookupRejection> {
        let source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(map_live_semantic_rejection)?,
        };
        let value = source.root_value().map_err(map_live_semantic_rejection)?;
        RegionSetMapValueRef {
            source: &source,
            value,
            _thread_bound: PhantomData,
        }
        .with_atom_map_value(key, pair_limit, read)
    }

    /// Lend a map field selected by exact binary bytes.
    ///
    /// # Errors
    /// Returns a limit refusal before excess candidate work, or a source rejection.
    pub fn with_binary_map_value<R>(
        &self,
        key: &[u8],
        pair_limit: usize,
        read: impl for<'child> FnOnce(RegionSetMapValueRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetMapLookupRejection> {
        let source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(map_live_semantic_rejection)?,
        };
        let value = source.root_value().map_err(map_live_semantic_rejection)?;
        RegionSetMapValueRef {
            source: &source,
            value,
            _thread_bound: PhantomData,
        }
        .with_binary_map_value(key, pair_limit, read)
    }

    /// Project one exact atom-keyed map value as an atom, a small integer, or
    /// another scalar family without exposing resident storage.
    ///
    /// `pair_limit` is checked before any key is inspected. The nested option
    /// distinguishes a missing key (`None`) from an existing non-atom,
    /// non-small value (`Some((None, None))`).
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    #[allow(
        clippy::type_complexity,
        reason = "nested options distinguish absent key, atom value, small integer and other scalar families"
    )]
    pub fn atom_map_scalar(
        &self,
        key: &Atom,
        pair_limit: usize,
    ) -> Result<Option<(Option<Atom>, Option<i64>)>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_atom_map_scalar(&source, key.as_str(), pair_limit)
            .map_err(map_live_semantic_rejection)
    }

    /// Visit one atom-keyed map list through this exact owner. Each callback
    /// receives only a scalar or bounded small-tuple projection; no nested
    /// owner, execution word, or detached root escapes.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or allocation
    /// failure. Missing keys and non-map inputs return `None`; improper and
    /// cyclic lists retain their distinct visit outcome.
    pub fn visit_atom_map_list(
        &self,
        key: &Atom,
        tuple_limit: usize,
        mut visit: impl FnMut(LexicalBoundedMapField) -> bool,
    ) -> Result<Option<RegionSetListVisit>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        let SemanticValue::Object(map) =
            source.root_value().map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = source
            .object_header(map)
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        let mut selected = None;
        source
            .visit_map_pairs(map, pair_count, &mut |_index, candidate, value| {
                if matches!(candidate, SemanticValue::Scalar(SemanticScalar::Atom(candidate)) if candidate == key.as_str()) {
                    selected = Some(value);
                    return Ok(false);
                }
                Ok(true)
            })
            .map_err(map_live_semantic_rejection)?;
        let Some(value) = selected else {
            return Ok(None);
        };
        lexical_visit_projected_list(&source, value, tuple_limit, &mut visit)
            .map(Some)
            .map_err(map_live_semantic_rejection)
    }

    /// Copy one named map value's iodata into initialized bytes.
    ///
    /// Missing keys, non-map roots, invalid iodata and cyclic list paths return
    /// `None`. Shared list tails remain valid. Resident and immutable values are read under this exact owner without exporting a
    /// child word or nested owner.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner storage or failure
    /// to allocate traversal scratch or output bytes.
    pub fn atom_map_iodata(
        &self,
        key: &Atom,
    ) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        let SemanticValue::Object(map) =
            source.root_value().map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = source
            .object_header(map)
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        let mut selected = None;
        source
            .visit_map_pairs(map, pair_count, &mut |_index, candidate, value| {
                if matches!(candidate, SemanticValue::Scalar(SemanticScalar::Atom(candidate)) if candidate == key.as_str()) {
                    selected = Some(value);
                    return Ok(false);
                }
                Ok(true)
            })
            .map_err(map_live_semantic_rejection)?;
        let Some(value) = selected else {
            return Ok(None);
        };
        lexical_project_iodata(&source, value).map_err(map_live_semantic_rejection)
    }

    /// Project the optional address of a socket send message into host facts.
    ///
    /// The result distinguishes an absent address from invalid grammar. No
    /// nested owner, word, or source coordinate leaves this borrow.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner or manifest joins,
    /// or failure to allocate output and traversal scratch.
    pub fn socket_message_address(
        &self,
    ) -> Result<LexicalSocketField<LexicalSocketAddress>, RegionSetTermProjectionRejection> {
        let source = SocketMessageSource {
            live: LiveRegionSemanticSource::new(self.owner, self.word)
                .map_err(map_live_semantic_rejection)?,
        };
        lexical_socket_address(&source).map_err(map_live_semantic_rejection)
    }

    /// Project a socket send message's optional control list into host facts.
    ///
    /// Proper lists preserve their order; invalid grammar and active cycles
    /// report `Invalid`. Values retain the complete signed 64-bit range.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner or manifest joins,
    /// or failure to allocate output and traversal scratch.
    pub fn socket_message_controls(
        &self,
    ) -> Result<
        LexicalSocketField<Vec<LexicalSocketControlMessage>>,
        RegionSetTermProjectionRejection,
    > {
        let source = SocketMessageSource {
            live: LiveRegionSemanticSource::new(self.owner, self.word)
                .map_err(map_live_semantic_rejection)?,
        };
        lexical_socket_controls(&source).map_err(map_live_semantic_rejection)
    }

    /// Project the bounded binary I/O-vector prefix of one socket message.
    ///
    /// The original message remains under this RegionSet borrow. The result
    /// carries initialized bytes only, and distinguishes a missing `iov`
    /// field from invalid list or binary grammar.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner joins or failure
    /// to reserve bounded output storage.
    pub fn socket_message_iov_prefix(
        &self,
        max_cells: usize,
    ) -> Result<LexicalSocketField<LexicalSocketIovPrefix>, RegionSetTermProjectionRejection> {
        let source = SocketMessageSource {
            live: LiveRegionSemanticSource::new(self.owner, self.word)
                .map_err(map_live_semantic_rejection)?,
        };
        lexical_socket_iov_prefix(&source, max_cells).map_err(map_live_semantic_rejection)
    }

    /// Project at most `pair_limit` map pairs into source-free scalar roles.
    ///
    /// Tuple fields are retained only when every element is a small integer
    /// and the arity fits `tuple_small_limit`. All other values become `Other`.
    /// External HAMT maps reuse a loan-backed reference's checked geometry
    /// and validate the selected map and children. Direct and literal-area
    /// HAMT maps share the checked root cursor. Standalone external HAMT
    /// references validate the full descriptor directory before projection.
    /// Other map forms retain their semantic-source traversal.
    /// No word, Fragment root, or owner reference leaves this call.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the map or a selected field is
    /// malformed for this owner, or bounded projection storage cannot be
    /// allocated. Exceeding the pair limit returns `Limit` instead.
    pub fn bounded_map_pairs(
        &self,
        pair_limit: usize,
        tuple_small_limit: usize,
    ) -> Result<RegionSetBoundedMapProjection, RegionSetTermProjectionRejection> {
        if let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            let opened;
            let live = match self.source {
                Some(source) => source,
                None => {
                    opened = LiveB5Source::open(self.owner)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    &opened
                }
            };
            let projection_source = Some(live);
            live.validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            self.owner
                .descriptor_reference_in_source(slot, projection_source)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        }

        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        let SemanticValue::Object(map) =
            source.root_value().map_err(map_live_semantic_rejection)?
        else {
            return Ok(RegionSetBoundedMapProjection::NotMap);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = source
            .object_header(map)
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(RegionSetBoundedMapProjection::NotMap);
        };
        if pair_count > pair_limit {
            return Ok(RegionSetBoundedMapProjection::Limit { pair_count });
        }
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(pair_count)
            .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
        if let Some((root, observed_count)) = source
            .direct_hamt_root(map)
            .map_err(map_live_semantic_rejection)?
        {
            if observed_count != pair_count {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            let mut cursor = DirectHamtPairCursor::new(pair_count);
            while let Some([key, value]) = cursor
                .next_pair(&source.source, root)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                pairs.push((
                    lexical_bounded_map_field(
                        &source,
                        source
                            .word_value(key)
                            .map_err(map_live_semantic_rejection)?,
                        tuple_small_limit,
                    )
                    .map_err(map_live_semantic_rejection)?,
                    lexical_bounded_map_field(
                        &source,
                        source
                            .word_value(value)
                            .map_err(map_live_semantic_rejection)?,
                        tuple_small_limit,
                    )
                    .map_err(map_live_semantic_rejection)?,
                ));
            }
            if pairs.len() != pair_count {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            return Ok(RegionSetBoundedMapProjection::Pairs(pairs));
        }
        for index in 0..pair_count {
            let key = source
                .object_field_value(map, index)
                .map_err(map_live_semantic_rejection)?;
            let value = source
                .object_field_value(map, pair_count + index)
                .map_err(map_live_semantic_rejection)?;
            pairs.push((
                lexical_bounded_map_field(&source, key, tuple_small_limit)
                    .map_err(map_live_semantic_rejection)?,
                lexical_bounded_map_field(&source, value, tuple_small_limit)
                    .map_err(map_live_semantic_rejection)?,
            ));
        }
        Ok(RegionSetBoundedMapProjection::Pairs(pairs))
    }

    /// Lend one exact resident native-record layout without exposing words.
    ///
    /// This projection performs no allocation. The higher-ranked callback
    /// keeps the descriptor and every borrowed atom inside the current owner
    /// read, while callers may retain cheap canonical [`Atom`] clones and
    /// scalar field indices as transaction input.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when an external resident descriptor is
    /// malformed for this exact owner.
    pub fn with_native_record<R>(
        &self,
        read: impl for<'record> FnOnce(RegionSetNativeRecordRef<'record>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        self.with_published_source(|source| {
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(slot, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            match qualified.kind {
                DescriptorRecordKind::ResidentNativeRecord => {
                    let ResidentDescriptorView::NativeRecord(descriptor) = self
                        .owner
                        .project_descriptor_in_source(qualified, Some(source))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    else {
                        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                    };
                    let field_count = descriptor.field_count();
                    let definition = ResidentNativeRecordDefinition::new(
                        NativeRecordDefinitionSource::Live(source),
                        descriptor.definition(),
                        field_count,
                    )
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    Ok(Some(read(RegionSetNativeRecordRef {
                        source,
                        values: RegionSetNativeRecordValues::Descriptor(descriptor),
                        field_count,
                        definition,
                    })))
                }
                DescriptorRecordKind::ResidentLiteralArea => {
                    let view = LiteralAreaObjectView::at(
                        source,
                        reference,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if view.shape() != FragmentObjectShape::NativeRecord {
                        return Ok(None);
                    }
                    let layout = view
                        .area()
                        .fragment_storage()
                        .native_record_projection(view.root())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let definition_word = view
                        .public_value_at(1, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let field_count = layout.field_count();
                    let definition = ResidentNativeRecordDefinition::new(
                        NativeRecordDefinitionSource::Live(source),
                        definition_word,
                        field_count,
                    )
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    Ok(Some(read(RegionSetNativeRecordRef {
                        source,
                        values: RegionSetNativeRecordValues::LiteralArea(view),
                        field_count,
                        definition,
                    })))
                }
                _ => Ok(None),
            }
        })
    }

    /// Lend one native-record value field under this exact owner borrow.
    ///
    /// A non-record or absent field returns `None`. The child execution word
    /// stays inside the lexical callback and is validated before the read.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the record descriptor or selected
    /// child word is invalid for this exact owner.
    pub fn with_native_record_field<R>(
        &self,
        field: &Atom,
        read: impl for<'child> FnOnce(RegionSetTermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        match self.with_native_record(|record| {
            let Some(index) = record
                .field_index(field)
                .and_then(|index| record.definition.value_index(index))
            else {
                return Ok(None);
            };
            let word = record
                .value_word(index)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let decoded = word
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            self.owner
                .validate_decoded_owner_term_in_source(decoded, Some(record.source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(read(RegionSetTermRef {
                owner: self.owner,
                word,
                source: Some(record.source),
                _thread_bound: PhantomData,
            })))
        })? {
            Some(result) => result,
            None => Ok(None),
        }
    }

    /// Lend one native-record value field at a zero-based declaration index.
    ///
    /// A non-record or out-of-bounds index returns `None`. The child execution
    /// word stays inside the lexical callback and is validated before the read.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the record descriptor or selected
    /// child word is invalid for this exact owner.
    pub fn with_native_record_field_at<R>(
        &self,
        index: usize,
        read: impl for<'child> FnOnce(RegionSetTermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        match self.with_native_record(|record| {
            let Some(value_index) = record.definition.value_index(index) else {
                return Ok(None);
            };
            let word = record
                .value_word(value_index)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let decoded = word
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            self.owner
                .validate_decoded_owner_term_in_source(decoded, Some(record.source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(read(RegionSetTermRef {
                owner: self.owner,
                word,
                source: Some(record.source),
                _thread_bound: PhantomData,
            })))
        })? {
            Some(result) => result,
            None => Ok(None),
        }
    }

    /// Visit a resident Flat map of at most 32 pairs in exact key order.
    ///
    /// Direct and literal-area maps use the same semantic field order. This
    /// reader allocates no scratch or cold records. Other values return `None`.
    /// Returning `false` from the visitor stops after the current pair; the
    /// result counts the pairs visited.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed map storage or child words.
    pub fn visit_flat_map_exact_entries(
        &self,
        mut visit: impl for<'child> FnMut(RegionSetTermRef<'child>, RegionSetTermRef<'child>) -> bool,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        let semantic = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let Some(pair_count) = semantic
            .flat_map_root_pair_count()
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        if pair_count > 32 {
            return Ok(None);
        }
        let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
            semantic.root_value().map_err(map_live_semantic_rejection)?
        else {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        let mut visited = 0;
        for pair in 0..pair_count {
            let key_word = semantic
                .resident_field_word(object, pair)
                .map_err(map_live_semantic_rejection)?;
            let value_word = semantic
                .resident_field_word(object, pair_count + pair)
                .map_err(map_live_semantic_rejection)?;
            self.owner
                .validate_owner_term_word(key_word)
                .and_then(|()| self.owner.validate_owner_term_word(value_word))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            visited += 1;
            if !visit(
                RegionSetTermRef {
                    owner: self.owner,
                    source: Some(semantic.b5_source()),
                    word: key_word,
                    _thread_bound: PhantomData,
                },
                RegionSetTermRef {
                    owner: self.owner,
                    source: Some(semantic.b5_source()),
                    word: value_word,
                    _thread_bound: PhantomData,
                },
            ) {
                break;
            }
        }
        Ok(Some(visited))
    }

    /// Copy a small resident Flat map's paired words in exact key order.
    ///
    /// The returned count selects the initialized prefix in each output. Other
    /// values return `None`. Words grant no independent read or retention rights;
    /// callers must keep them in the same synchronous owner transaction.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed map storage or child words.
    /// Discard the output prefixes on rejection.
    #[doc(hidden)]
    pub fn project_flat_map_exact_entries_into(
        &self,
        keys_out: &mut [ExecutionWord; 32],
        values_out: &mut [ExecutionWord; 32],
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        let mut index = 0;
        self.visit_flat_map_exact_entries(|key, value| {
            keys_out[index] = key.word;
            values_out[index] = value.word;
            index += 1;
            true
        })
    }

    /// Visit every key-value entry in one map (flat map or HAMT map).
    ///
    /// The higher-ranked visitor callback receives borrowed [`RegionSetTermRef`]
    /// views for each key and value, validating them before invocation.
    ///
    /// Non-map values return `None`.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the map descriptor or any child
    /// word is invalid for this exact owner.
    pub fn visit_map_entries(
        &self,
        mut visit: impl for<'child> FnMut(RegionSetTermRef<'child>, RegionSetTermRef<'child>) -> bool,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        if let Ok(DecodedExecutionWord::Direct(reference)) = self.word.decode() {
            let opened;
            let live = match self.source {
                Some(source) => source,
                None => {
                    opened = LiveB5Source::open(self.owner)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    &opened
                }
            };
            let (space, start, kind) = live
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if kind == DirectKind::Boxed
                && let Some(view) = DirectMapAllocationView::at(live, space, start)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                match view.kind() {
                    DirectMapAllocationKind::FlatMap { pair_count } => {
                        if view.is_private() {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let semantic =
                            LiveRegionSemanticSource::from_open_source(self.owner, live, self.word)
                                .map_err(map_live_semantic_rejection)?;
                        let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
                            semantic.root_value().map_err(map_live_semantic_rejection)?
                        else {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        };
                        let mut visited = 0;
                        for pair in 0..pair_count {
                            let key_word = semantic
                                .resident_loader_field_word(object, pair)
                                .map_err(map_live_semantic_rejection)?;
                            let value_field = pair_count
                                .checked_add(pair)
                                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                            let value_word = semantic
                                .resident_loader_field_word(object, value_field)
                                .map_err(map_live_semantic_rejection)?;
                            self.owner
                                .validate_owner_term_word(key_word)
                                .and_then(|()| self.owner.validate_owner_term_word(value_word))
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                            visited += 1;
                            if !visit(
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: key_word,
                                    source: Some(live),
                                    _thread_bound: PhantomData,
                                },
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: value_word,
                                    source: Some(live),
                                    _thread_bound: PhantomData,
                                },
                            ) {
                                break;
                            }
                        }
                        return Ok(Some(visited));
                    }
                    DirectMapAllocationKind::HamtHead { map_size, .. } => {
                        if view.is_private() {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let root = DirectHamtNodeRef::Process {
                            space,
                            start,
                            kind: view.kind(),
                        };
                        let mut cursor = DirectHamtPairCursor::new(map_size);
                        let mut visited = 0;
                        while let Some([key_word, value_word]) = cursor
                            .next_pair(live, root)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        {
                            self.owner
                                .validate_owner_term_word(key_word)
                                .and_then(|()| self.owner.validate_owner_term_word(value_word))
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                            visited += 1;
                            if !visit(
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: key_word,
                                    source: Some(live),
                                    _thread_bound: PhantomData,
                                },
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: value_word,
                                    source: Some(live),
                                    _thread_bound: PhantomData,
                                },
                            ) {
                                break;
                            }
                        }
                        return Ok(Some(visited));
                    }
                    DirectMapAllocationKind::Bitmap { .. }
                    | DirectMapAllocationKind::Leaf
                    | DirectMapAllocationKind::Collision { .. } => {}
                }
            }
        }
        if let Ok(DecodedExecutionWord::External(reference)) = self.word.decode() {
            let live = LiveB5Source::open(self.owner)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            live.validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference(slot)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                let (binding, area) = live
                    .literal_area_binding(reference, RelocationWordLocation::Root(0))
                    .map_err(map_internal_ref_walk_rejection)?;
                let resolved = area
                    .resolve_external_root(reference)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let kind = LiteralAreaMapAllocationView::public_value_kind(
                    &live,
                    reference,
                    RelocationWordLocation::Root(0),
                )
                .map_err(map_internal_ref_walk_rejection)?;
                match kind {
                    Some(head_kind @ DirectMapAllocationKind::HamtHead { map_size, .. }) => {
                        let map = LiteralAreaMapAllocationView::at(
                            &live,
                            reference,
                            head_kind,
                            RelocationWordLocation::Root(0),
                        )
                        .map_err(map_internal_ref_walk_rejection)?;
                        if map.generation() != binding.generation {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let root = DirectHamtNodeRef::LiteralArea {
                            reference,
                            generation: binding.generation,
                            kind: map.kind(),
                        };
                        let mut cursor = DirectHamtPairCursor::new(map_size);
                        let mut visited = 0;
                        while let Some([key_word, value_word]) = cursor
                            .next_pair(&live, root)
                            .map_err(map_internal_ref_walk_rejection)?
                        {
                            self.owner.validate_owner_term_word(key_word).map_err(|_| {
                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                            })?;
                            self.owner
                                .validate_owner_term_word(value_word)
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                            visited += 1;
                            if !visit(
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: key_word,
                                    source: Some(&live),
                                    _thread_bound: PhantomData,
                                },
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: value_word,
                                    source: Some(&live),
                                    _thread_bound: PhantomData,
                                },
                            ) {
                                break;
                            }
                        }
                        return Ok(Some(visited));
                    }
                    Some(DirectMapAllocationKind::FlatMap { pair_count }) => {
                        let map = LiteralAreaMapAllocationView::at(
                            &live,
                            reference,
                            DirectMapAllocationKind::FlatMap { pair_count },
                            RelocationWordLocation::Root(0),
                        )
                        .map_err(map_internal_ref_walk_rejection)?;
                        if map.generation() != binding.generation
                            || resolved.shape() != FragmentObjectShape::FlatMap
                        {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let key_tuple_word = match map
                            .field_at(2, RelocationWordLocation::Root(0))
                            .map_err(map_internal_ref_walk_rejection)?
                        {
                            Some(LiteralAreaMapAllocationField::PublicValue { value }) => value,
                            _ => {
                                return Err(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                );
                            }
                        };
                        let DecodedExecutionWord::External(key_tuple_reference) = key_tuple_word
                            .decode()
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        else {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        };
                        let keys = LiteralAreaObjectView::at(
                            &live,
                            key_tuple_reference,
                            RelocationWordLocation::Root(0),
                        )
                        .map_err(map_internal_ref_walk_rejection)?;
                        if keys.generation() != binding.generation
                            || keys.shape() != FragmentObjectShape::Tuple
                            || keys.physical_words()
                                != pair_count.checked_add(1).ok_or(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                )?
                        {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let order = area
                            .module_literal_map_lineage()
                            .and_then(|lineage| lineage.flat_order(resolved));
                        if order.is_some_and(|order| order.len() != pair_count) {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let mut visited = 0;
                        for semantic_pair in 0..pair_count {
                            let physical_pair = order
                                .map(|order| order[semantic_pair])
                                .unwrap_or(semantic_pair);
                            if physical_pair >= pair_count {
                                return Err(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                );
                            }
                            let key_word =
                                keys.words().get(physical_pair + 1).copied().ok_or(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                )?;
                            let key = keys
                                .execution_value(key_word, RelocationWordLocation::Root(0))
                                .map_err(map_internal_ref_walk_rejection)?;
                            let value = match map
                                .field_at(
                                    physical_pair.checked_add(3).ok_or(
                                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                    )?,
                                    RelocationWordLocation::Root(0),
                                )
                                .map_err(map_internal_ref_walk_rejection)?
                            {
                                Some(LiteralAreaMapAllocationField::PublicValue { value }) => value,
                                _ => {
                                    return Err(
                                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                    );
                                }
                            };
                            self.owner
                                .validate_owner_term_word(key)
                                .and_then(|()| self.owner.validate_owner_term_word(value))
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                            visited += 1;
                            if !visit(
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: key,
                                    source: Some(&live),
                                    _thread_bound: PhantomData,
                                },
                                RegionSetTermRef {
                                    owner: self.owner,
                                    word: value,
                                    source: Some(&live),
                                    _thread_bound: PhantomData,
                                },
                            ) {
                                break;
                            }
                        }
                        return Ok(Some(visited));
                    }
                    Some(
                        DirectMapAllocationKind::Bitmap { .. }
                        | DirectMapAllocationKind::Leaf
                        | DirectMapAllocationKind::Collision { .. },
                    ) => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
                    None => {}
                }
            }
        }

        Ok(None)
    }

    /// Test one tuple's exact arity and leading canonical atom.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn is_tagged_tuple(
        &self,
        arity: usize,
        tag: &AtomIndex,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        // A direct tuple is decided from its header and first field alone: no
        // semantic source, no wire identity, no atom text.
        if let Ok(DecodedExecutionWord::Direct(reference)) = self.word.decode() {
            if reference.kind() != DirectKind::Boxed {
                return Ok(false);
            }
            return self.with_published_source(|source| {
                let Some((space, start, found)) = self.direct_tuple_in_source(source, reference)?
                else {
                    return Ok(false);
                };
                if found != arity || arity == 0 {
                    return Ok(false);
                }
                let first = source
                    .word(space, start + 1)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .decode_execution()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                Ok(ExecutionWord::atom(tag.index()).is_ok_and(|expected| first == expected))
            });
        }
        let source = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        lexical_is_tagged_tuple(&source, arity, tag.atom().as_str())
            .map_err(map_live_semantic_rejection)
    }

    /// Project only an exact finite floating-point value.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn exact_f64(&self) -> Result<Option<f64>, RegionSetTermProjectionRejection> {
        if let Some(value) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Float {
                return Ok(None);
            }
            match view
                .area()
                .fragment_storage()
                .numeric_projection(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                FragmentNumericProjection::FloatBits(bits) => Ok(Some(f64::from_bits(bits))),
                FragmentNumericProjection::BigInt { .. } => {
                    Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
                }
            }
        })? {
            return Ok(value);
        }
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_exact_f64(&source).map_err(map_live_semantic_rejection)
    }

    /// Qualify an existing match context without retaining its binary backing.
    /// Ordinary binaries and other term families return false.
    ///
    /// # Errors
    /// Returns the exact descriptor or cursor qualification rejection. Backing
    /// windows are qualified by the operation that reads or advances the cursor.
    #[doc(hidden)]
    pub fn is_binary_match_context(&self) -> Result<bool, RegionSetTermProjectionRejection> {
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let DecodedExecutionWord::External(reference) = decoded else {
            return Ok(false);
        };
        self.with_published_source(|source| {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(slot, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentMatchContext {
                // validate_external checks the typed record and cursor. A type
                // test consumes no backing bytes or source-relative position.
                return Ok(true);
            }
            // Detached fun and HAMT records have their own typed projectors;
            // the generic descriptor projector deliberately refuses them.
            match qualified.kind {
                DescriptorRecordKind::ResidentFun => {
                    self.owner
                        .project_fun_descriptor_in_source(qualified, Some(source))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    return Ok(false);
                }
                DescriptorRecordKind::ResidentLiteralArea => {
                    let view =
                        literal_area_object_view(self.owner, source, reference, reference.kind())?
                            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let _ = literal_area_binary_match_kind(&view);
                    return Ok(false);
                }
                _ => {}
            }
            // Other descriptor families retain the original type-query path.
            self.binary_match_position_in_source(source)
                .map(|position| position.is_some())
        })
    }

    /// Read the qualified source-relative match cursor without retaining or
    /// freezing its backing. An ordinary binary or bitstring has position zero.
    ///
    /// # Errors
    /// Returns a typed rejection when the context, source window, or backing
    /// lease does not satisfy the current owner's projection contract.
    #[doc(hidden)]
    pub fn binary_match_position(&self) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        if self.source.is_none() {
            let source = LiveB5Source::open_region_set_detach(self.owner)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            return self.binary_match_position_in_source(&source);
        }
        self.with_published_source(|source| self.binary_match_position_in_source(source))
    }

    /// Update an opaque VM match cursor after successful operation preparation.
    ///
    /// Ordinary values and positions beyond the checked context end return
    /// false. The source edge and backing remain unchanged; all aliases to
    /// this context observe the same position. Snapshot builders stay immutable.
    ///
    /// # Errors
    /// Returns a projection rejection if the context or source cannot be read.
    #[doc(hidden)]
    pub fn set_binary_match_position(
        &self,
        position: u64,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.with_published_source(|source| {
            let DecodedExecutionWord::External(reference) = self
                .word
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Ok(false);
            };
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(slot, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                let view =
                    literal_area_object_view(self.owner, source, reference, reference.kind())?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let _ = literal_area_binary_match_bit_len(&view)?;
                return Ok(false);
            }
            let ResidentDescriptorView::MatchContext(context) = self
                .owner
                .project_descriptor_in_source(qualified, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Ok(false);
            };
            source
                .validate_match_context_source(context, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if position > context.bit_end {
                return Ok(false);
            }
            context.bit_position.set(position);
            Ok(true)
        })
    }

    fn binary_match_position_in_source(
        &self,
        source: &LiveB5Source<'_>,
    ) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        let source_word = self.word;
        if let DecodedExecutionWord::External(reference) = source_word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let one_based_slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(one_based_slot, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                let view =
                    literal_area_object_view(self.owner, source, reference, reference.kind())?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return Ok(literal_area_binary_match_bit_len(&view)?.map(|_| 0));
            }
            let ResidentDescriptorView::MatchContext(context) = self
                .owner
                .project_descriptor_in_source(qualified, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Ok(None);
            };
            source
                .validate_match_context_source(context, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            // The checked context window includes the exact backing lease and
            // cursor bounds. No source edge changes during this borrow.
            return Ok(Some(context.bit_position.get()));
        }

        let DecodedExecutionWord::Direct(reference) = source_word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        let (space, object_start, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if kind != DirectKind::Boxed {
            return Ok(None);
        }
        let header = match source
            .word(space, object_start)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_control()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            ObjectStorageControl::Header(header)
                if matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) =>
            {
                header
            }
            ObjectStorageControl::Header(_) => return Ok(None),
            _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        let window = source
            .validate_binary_window(space, object_start, header)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let (bit_position, bit_end) = (0, window.bit_len);
        if bit_end > window.bit_len || bit_position > bit_end {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        match (window.bit_start, window.lease) {
            (Some(_), Some(lease)) => {
                let one_based_slot = u32::try_from(lease.slot_index)
                    .ok()
                    .and_then(|slot| slot.checked_add(1))
                    .and_then(NonZeroU32::new)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let qualified = self
                    .owner
                    .descriptor_reference_in_source(one_based_slot, Some(source))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if qualified.generation != lease.slot_generation
                    || qualified.kind != DescriptorRecordKind::ResidentBinaryLease
                {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                let ResidentDescriptorView::BinaryLease(descriptor) = self
                    .owner
                    .project_descriptor_in_source(qualified, Some(source))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                else {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                };
                if descriptor.generation() != lease.generation
                    || descriptor.retained_words() != lease.retained_words
                {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
            }
            (None, None) if window.bit_len <= BINARY_INLINE_BITS_LIMIT => {}
            _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
        }
        Ok(Some(bit_position))
    }

    /// Capture only a match context's immutable backing and current cursor.
    /// Ordinary binary arguments retain their original identity.
    ///
    /// # Errors
    /// Returns a typed source qualification or allocation rejection.
    #[doc(hidden)]
    pub fn prepare_match_context_source(
        &self,
    ) -> Result<Option<PreparedResidentBinaryMatchSource>, RegionSetTermProjectionRejection> {
        if !matches!(self.word.decode(), Ok(DecodedExecutionWord::External(_)))
            || !self.is_binary_match_context()?
        {
            return Ok(None);
        }
        self.prepare_binary_match_source()
    }

    /// Capture one binary, bitstring, or match context for selected matching.
    ///
    /// Inline bytes copy at most the fixed resident threshold. A leased value
    /// keeps an immutable typed lease, while the returned cursor and end are
    /// source-relative scalars. No execution word or owner coordinate escapes.
    #[doc(hidden)]
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the source, binary window, or match
    /// cursor does not satisfy this owner's checked projection contract.
    pub fn prepare_binary_match_source(
        &self,
    ) -> Result<Option<PreparedResidentBinaryMatchSource>, RegionSetTermProjectionRejection> {
        if self.source.is_none() {
            let source = LiveB5Source::open_region_set_detach(self.owner)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            return self.prepare_binary_match_source_in_source(&source);
        }
        self.with_published_source(|source| self.prepare_binary_match_source_in_source(source))
    }

    /// Evaluate a scalar match against the original borrowed source and commit
    /// its cursor only after the callback prepares every output.
    ///
    /// The callback cannot retain a source view. A missing cursor leaves the
    /// original context unchanged, including after mismatch or scalar refusal.
    ///
    /// # Errors
    /// Rejects malformed source storage or a cursor outside the checked context.
    #[doc(hidden)]
    pub fn with_scalar_binary_match_source<R>(
        &self,
        prepare: impl for<'source> FnOnce(
            Option<ResidentBinaryMatchSource<'source>>,
        )
            -> Result<(R, Option<u64>), RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        self.with_published_source(|source| {
            let view = self.prepare_binary_match_source_with_window(source, &mut None)?;
            let cursor = view.as_ref().and_then(|view| view.original_context_cursor);
            let (result, position) = prepare(view)?;
            if let Some(position) = position {
                let (_, end) =
                    cursor.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if position > end {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                let DecodedExecutionWord::External(reference) = self
                    .word
                    .decode()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                else {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                };
                let context = source
                    .project_match_context((reference.owner_slot() - 1) as usize)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                context.bit_position.set(position);
            }
            Ok(result)
        })
    }

    fn prepare_binary_match_source_in_source(
        &self,
        source: &LiveB5Source<'_>,
    ) -> Result<Option<PreparedResidentBinaryMatchSource>, RegionSetTermProjectionRejection> {
        self.prepare_binary_match_source_with_window(source, &mut None)?
            .map(ResidentBinaryMatchSource::into_owned)
            .transpose()
    }

    pub(super) fn prepare_binary_match_source_with_window<'source>(
        &self,
        source: &'source LiveB5Source<'_>,
        qualification: &mut Option<BinaryMatchSourceQualification>,
    ) -> Result<Option<ResidentBinaryMatchSource<'source>>, RegionSetTermProjectionRejection>
    where
        'owner: 'source,
    {
        let source_word = self.word;
        let mut binary_word = source_word;
        let mut context_window = None;
        let mut cursor = None;
        if let DecodedExecutionWord::External(reference) = source_word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let one_based_slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(one_based_slot, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                let view =
                    literal_area_object_view(self.owner, source, reference, reference.kind())?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if literal_area_binary_match_kind(&view).is_none() {
                    return Ok(None);
                }
                let projection = view
                    .area()
                    .joined_binary_projection(view.root())
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let mut prepared =
                    prepared_resident_binary_match_source_from_fragment_projection(projection)
                        .map_err(|rejection| match rejection {
                            RegionSetTermBuildRejection::Allocation => {
                                RegionSetTermProjectionRejection::Allocation
                            }
                            _ => RegionSetTermProjectionRejection::OwnerStorageMalformed,
                        })?;
                prepared.match_area_root = true;
                return Ok(Some(prepared));
            }
            // A resident Fun still requires typed payload validation.
            if qualified.kind == DescriptorRecordKind::ResidentFun {
                self.owner
                    .project_fun_descriptor_in_source(qualified, Some(source))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return Ok(None);
            }
            let ResidentDescriptorView::MatchContext(context) = self
                .owner
                .project_descriptor_in_source(qualified, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Ok(None);
            };
            if let DecodedExecutionWord::External(area_reference) = context
                .source
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                source
                    .validate_match_context_source(context, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let view = literal_area_object_view(
                    self.owner,
                    source,
                    area_reference,
                    area_reference.kind(),
                )?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let projection = view
                    .area()
                    .joined_binary_projection(view.root())
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let mut prepared =
                    prepared_resident_binary_match_source_from_fragment_projection(projection)
                        .map_err(|rejection| match rejection {
                            RegionSetTermBuildRejection::Allocation => {
                                RegionSetTermProjectionRejection::Allocation
                            }
                            _ => RegionSetTermProjectionRejection::OwnerStorageMalformed,
                        })?;
                prepared.match_area_root = true;
                prepared.original_context_cursor =
                    Some((context.bit_position.get(), context.bit_end));
                prepared.bit_position = context.bit_position.get();
                prepared.bit_end = context.bit_end;
                return Ok(Some(prepared));
            }
            context_window = Some(
                source
                    .validated_match_context_window(context, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
            );
            cursor = Some((context.bit_position.get(), context.bit_end));
            binary_word = context.source;
        }

        let (space, object_start, window) = if let Some(window) = context_window {
            window
        } else {
            let DecodedExecutionWord::Direct(reference) = source_word
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Ok(None);
            };
            let (space, object_start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if kind != DirectKind::Boxed {
                return Ok(None);
            }
            let header = match source
                .word(space, object_start)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .decode_control()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                ObjectStorageControl::Header(header)
                    if matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) =>
                {
                    header
                }
                ObjectStorageControl::Header(_) => return Ok(None),
                _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
            };
            let window = source
                .validate_binary_window(space, object_start, header)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            (space, object_start, window)
        };
        let (bit_position, bit_end) = cursor.unwrap_or((0, window.bit_len));
        if bit_end > window.bit_len || bit_position > bit_end {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        let mut root_alias_eligible = false;
        let mut match_root_eligible = false;
        let backing = match (window.bit_start, window.lease) {
            (Some(bit_start), Some(lease)) => {
                let one_based_slot = u32::try_from(lease.slot_index)
                    .ok()
                    .and_then(|slot| slot.checked_add(1))
                    .and_then(NonZeroU32::new)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let qualified = self
                    .owner
                    .descriptor_reference_in_source(one_based_slot, Some(source))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if qualified.generation != lease.slot_generation
                    || qualified.kind != DescriptorRecordKind::ResidentBinaryLease
                {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                let ResidentDescriptorView::BinaryLease(descriptor) = self
                    .owner
                    .project_descriptor_in_source(qualified, Some(source))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                else {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                };
                if descriptor.generation() != lease.generation
                    || descriptor.retained_words() != lease.retained_words
                {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                // A visible extraction aliases only an inactive ordinary
                // lease. Match start can instead pin the original active
                // ordinary lease at successful context publication.
                root_alias_eligible = !descriptor.writable_active()
                    && descriptor.purpose() == BinaryLeasePurpose::Ordinary
                    && window.active_writable_epoch.is_none();
                match_root_eligible = descriptor.purpose() == BinaryLeasePurpose::Ordinary;
                PreparedResidentBinaryMatchBacking::Leased {
                    descriptor: BinaryMatchLease::Borrowed(descriptor),
                    bit_start,
                }
            }
            (None, None) if window.bit_len <= BINARY_INLINE_BITS_LIMIT => {
                let byte_len = usize::try_from(window.bit_len.div_ceil(8))
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(byte_len)
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                bytes.resize(byte_len, 0);
                for (index, byte) in bytes.iter_mut().enumerate() {
                    let word_index = object_start
                        .checked_add(3)
                        .and_then(|data| data.checked_add(index / BEAM_WORD_BYTES))
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let word = source
                        .word(space, word_index)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .raw();
                    *byte = (word >> (56 - (index % BEAM_WORD_BYTES) * 8)) as u8;
                }
                PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(bytes))
            }
            _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        *qualification = Some(BinaryMatchSourceQualification {
            binary_word,
            window,
            cursor,
            space,
            start: object_start,
        });
        Ok(Some(ResidentBinaryMatchSource {
            root_alias_eligible,
            match_root_eligible,
            match_area_root: false,
            original_context_cursor: cursor,
            backing,
            bit_len: window.bit_len,
            bit_position,
            bit_end,
        }))
    }

    /// Apply OTP's numeric to floating-point conversion without allocation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn fconv_f64(&self) -> Result<LexicalFconvF64, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_fconv_f64(&source).map_err(map_live_semantic_rejection)
    }

    /// Project the callable arity of one function value.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn callable_arity(&self) -> Result<Option<u32>, RegionSetTermProjectionRejection> {
        if let Ok(DecodedExecutionWord::External(reference)) = self.word.decode() {
            let opened;
            let source = match self.source {
                Some(source) => source,
                None => {
                    opened = LiveB5Source::open_region_set_detach(self.owner).map_err(|_| {
                        map_live_semantic_rejection(
                            PersistentMapRejection::InvalidFragmentProjection,
                        )
                    })?;
                    &opened
                }
            };
            source.ensure_domain_live().map_err(|_| {
                map_live_semantic_rejection(PersistentMapRejection::InvalidFragmentProjection)
            })?;
            let qualified =
                LiveRegionSemanticSource::qualified_descriptor(self.owner, source, reference)
                    .map_err(map_live_semantic_rejection)?;
            if qualified.kind == DescriptorRecordKind::ResidentFun {
                let fun = self
                    .owner
                    .project_fun_descriptor_in_source(qualified, Some(source))
                    .map_err(|_| {
                        map_live_semantic_rejection(
                            PersistentMapRejection::InvalidFragmentProjection,
                        )
                    })?;
                return Ok(Some(fun.arity));
            }
        }
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_callable_arity(&source).map_err(map_live_semantic_rejection)
    }

    /// Project rootless callable identity and scalar metadata.
    ///
    /// Captured values remain owner-internal. Callers that need to enter the
    /// closure copy them into already inventoried roots through the owning
    /// RegionSet transaction.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the callable descriptor is invalid
    /// for this exact owner.
    pub fn fun_metadata(
        &self,
    ) -> Result<Option<RegionSetFunMetadata>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        if let Some(metadata) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Fun {
                return Ok(None);
            }
            let fun = view
                .area()
                .fragment_storage()
                .fun_projection(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let creator = view
                .area()
                .materialize_fun_creator(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(RegionSetFunMetadata {
                module: fun.module.clone(),
                function: fun.function.clone(),
                creator,
                new_uniq: fun.new_uniq,
                arity: fun.arity,
                fun_label: fun.fun_label,
                index: fun.index,
                old_index: fun.old_index,
                old_uniq: fun.old_uniq,
                kind: fun.carrier.kind(),
                environment_len: fun.env.len(),
            }))
        })? {
            return Ok(metadata);
        }
        let opened;
        let source = match self.source {
            Some(source) => source,
            None => {
                opened = LiveB5Source::open_region_set_detach(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                &opened
            }
        };
        self.fun_metadata_in_source(reference, source)
    }

    /// Project a resident (non-literal-area) local zero-environment closure's
    /// metadata so untraced local spawn can construct it directly in the child
    /// without sealing a detached Fragment.
    #[doc(hidden)]
    pub fn resident_zero_env_local_fun_metadata(
        &self,
    ) -> Result<Option<RegionSetFunMetadata>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        if self.with_literal_area_object(|_| Ok(()))?.is_some() {
            return Ok(None);
        }
        let opened;
        let source = match self.source {
            Some(source) => source,
            None => {
                opened = LiveB5Source::open_region_set_detach(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                &opened
            }
        };
        let Some(metadata) = self.fun_metadata_in_source(reference, source)? else {
            return Ok(None);
        };
        if metadata.kind != FunKind::Local
            || metadata.environment_len != 0
            || metadata.creator.is_none()
        {
            return Ok(None);
        }
        Ok(Some(metadata))
    }

    fn fun_metadata_in_source(
        &self,
        reference: ExternalReference,
        source: &LiveB5Source<'_>,
    ) -> Result<Option<RegionSetFunMetadata>, RegionSetTermProjectionRejection> {
        source
            .validate_external(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let one_based_slot = NonZeroU32::new(reference.owner_slot())
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        // Qualify only this descriptor through the immutable checked source.
        // Its slot, record extent and payload remain checked at each projection.
        let qualified = self
            .owner
            .descriptor_reference_in_source(one_based_slot, Some(source))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if qualified.kind != DescriptorRecordKind::ResidentFun {
            return Ok(None);
        }
        let descriptor = self
            .owner
            .project_fun_descriptor_in_source(qualified, Some(source))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(Some(RegionSetFunMetadata {
            module: descriptor.module.clone(),
            function: descriptor.function.clone(),
            creator: descriptor.creator.cloned(),
            new_uniq: descriptor.new_uniq.copied(),
            arity: descriptor.arity,
            fun_label: descriptor.fun_label,
            index: descriptor.index,
            old_index: descriptor.old_index,
            old_uniq: descriptor.old_uniq,
            kind: descriptor.kind,
            environment_len: descriptor.environment.len(),
        }))
    }

    pub(super) fn fun_environment_element(
        &self,
        index: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        self.with_published_source(|source| {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(slot, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let child = match qualified.kind {
                DescriptorRecordKind::ResidentFun => {
                    let fun = self
                        .owner
                        .project_fun_descriptor_in_source(qualified, Some(source))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    *fun.environment
                        .get(index)
                        .ok_or(RegionSetTermProjectionRejection::TraversalControlMismatch)?
                }
                DescriptorRecordKind::ResidentLiteralArea => {
                    let view = LiteralAreaObjectView::at(
                        source,
                        reference,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if view.shape() != FragmentObjectShape::Fun {
                        return Ok(None);
                    }
                    let fun = view
                        .area()
                        .fragment_storage()
                        .fun_projection(view.root())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let environment_index = 1_usize
                        .checked_add(
                            crate::execution_word::structural_fragment::FRAGMENT_FUN_METADATA_WORDS,
                        )
                        .and_then(|first| first.checked_add(index))
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if index >= fun.env.len() {
                        return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
                    }
                    view.public_value_at(environment_index, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                }
                _ => return Ok(None),
            };
            let decoded = child
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            self.owner
                .validate_decoded_owner_term_in_source(decoded, Some(source))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(child))
        })
    }

    /// Classify one `is_function/2` arity operand without retaining its source.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the owner-joined source is malformed
    /// or semantic projection scratch cannot be allocated.
    pub fn function_arity_argument(
        &self,
    ) -> Result<LexicalFunctionArityArgument, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_function_arity_argument(&source).map_err(map_live_semantic_rejection)
    }

    /// Project a signed small integer.
    ///
    /// # Panics
    ///
    /// Panics only if this owner-joined view contains a structurally malformed
    /// execution word, which its safe constructor forbids.
    #[must_use]
    pub fn as_small(&self) -> Option<i64> {
        match self
            .word
            .decode()
            .expect("a joined word remains structurally valid")
        {
            DecodedExecutionWord::Small(value) => Some(value),
            _ => None,
        }
    }

    /// Project canonical atom identity without exposing its registry index.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when an atom immediate names no
    /// canonical registry entry.
    pub fn as_atom(&self) -> Result<Option<Atom>, RegionSetTermProjectionRejection> {
        let Some(index) = self.atom_registry_index() else {
            return Ok(None);
        };
        crate::atom_registry::resolve(index)
            .map(|entry| Some(entry.atom_index().atom().clone()))
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    }

    /// Compare an immediate atom name without cloning canonical identity.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the atom immediate names no canonical
    /// registry entry.
    pub fn atom_name_is(&self, expected: &str) -> Result<bool, RegionSetTermProjectionRejection> {
        let Some(index) = self.atom_registry_index() else {
            return Ok(false);
        };
        crate::atom_registry::resolve(index)
            .map(|entry| entry.name() == expected)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)
    }

    fn direct_float_bits(&self) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        let DecodedExecutionWord::Direct(reference) =
            self.word.decode().map_err(|_| malformed())?
        else {
            return Ok(None);
        };
        if reference.kind() != DirectKind::Boxed {
            return Ok(None);
        }
        self.with_published_source(|source| {
            let (space, start, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| malformed())?;
            let header = LiveRegionSemanticSource::direct_header(source, space, start)
                .map_err(|_| malformed())?;
            if header.kind() != ObjectKind::Float {
                return Ok(None);
            }
            source
                .direct_float_bits(space, start, header)
                .map(Some)
                .map_err(|_| malformed())
        })
    }

    /// Evaluate binary `+`, `-`, or `*` directly over borrowed scalar/limb views
    /// without allocating `NumBigInt` or `Vec<u32>` digit buffers on bounded inputs.
    ///
    /// # Errors
    /// Returns a projection rejection on malformed resident storage or scratch
    /// allocation failure.
    #[doc(hidden)]
    pub fn eval_binary_arithmetic(
        &self,
        other: &Self,
        op: DirectBinaryArithOp,
    ) -> Result<FastBinaryArithResult, RegionSetTermProjectionRejection> {
        self.with_borrowed_ref_number(|left| {
            other.with_borrowed_ref_number(|right| {
                direct_bigint::eval_borrowed_ref_numbers(op, left, right)
            })
        })
    }

    fn with_borrowed_ref_number<R>(
        &self,
        visit: impl FnOnce(
            Option<direct_bigint::BorrowedRefNumber<'_>>,
        ) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        if let Some(value) = self.as_small() {
            return visit(Some(direct_bigint::BorrowedRefNumber::Small(value)));
        }
        if let Some(bits) = self.direct_float_bits()? {
            return visit(Some(direct_bigint::BorrowedRefNumber::Float(
                f64::from_bits(bits),
            )));
        }
        let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        match self.word.decode().map_err(|_| malformed())? {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Boxed => {
                let run = |source: &LiveB5Source<'owner>| {
                    let (space, start, _) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| malformed())?;
                    let header = LiveRegionSemanticSource::direct_header(source, space, start)
                        .map_err(|_| malformed())?;
                    if header.kind() != ObjectKind::BigInt {
                        return visit(None);
                    }
                    let view = source
                        .direct_bigint_view(space, start, header)
                        .map_err(|_| malformed())?;
                    visit(Some(direct_bigint::BorrowedRefNumber::DirectBigInt(view)))
                };
                if let Some(source) = self.source {
                    return run(source);
                }
                let source =
                    LiveB5Source::open_region_set_detach(self.owner).map_err(|_| malformed())?;
                run(&source)
            }
            DecodedExecutionWord::External(reference)
                if reference.kind() == ExternalKind::Boxed =>
            {
                let run = |source: &LiveB5Source<'owner>| {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| malformed())?;
                    let Some(view) = literal_area_object_view(
                        self.owner,
                        source,
                        reference,
                        ExternalKind::Boxed,
                    )
                    .map_err(|_| malformed())?
                    else {
                        let _ = self.external_descriptor()?;
                        return visit(None);
                    };
                    match view.shape() {
                        FragmentObjectShape::Float => {
                            let FragmentNumericProjection::FloatBits(bits) = view
                                .area()
                                .fragment_storage()
                                .numeric_projection(view.root())
                                .map_err(|_| malformed())?
                            else {
                                return Err(malformed());
                            };
                            visit(Some(direct_bigint::BorrowedRefNumber::Float(
                                f64::from_bits(bits),
                            )))
                        }
                        FragmentObjectShape::BigInt => {
                            let FragmentNumericProjection::BigInt { sign, limbs } = view
                                .area()
                                .fragment_storage()
                                .numeric_projection(view.root())
                                .map_err(|_| malformed())?
                            else {
                                return Err(malformed());
                            };
                            let limb_len = limbs.len();
                            let low = limbs.get(0).ok_or_else(malformed)?;
                            let high = limbs
                                .get(limb_len.saturating_sub(1))
                                .ok_or_else(malformed)?;
                            validate_canonical_bigint_bounds(sign, limb_len, low, high)
                                .map_err(|_| malformed())?;
                            visit(Some(direct_bigint::BorrowedRefNumber::LiteralBigInt {
                                sign,
                                limbs,
                            }))
                        }
                        _ => visit(None),
                    }
                };
                if let Some(source) = self.source {
                    return run(source);
                }
                let source =
                    LiveB5Source::open_region_set_detach(self.owner).map_err(|_| malformed())?;
                run(&source)
            }
            _ => {
                let _ = self.external_descriptor()?;
                visit(None)
            }
        }
    }

    pub(super) fn direct_bigint_view(
        &self,
    ) -> Result<Option<DirectBigIntView<'owner>>, RegionSetTermProjectionRejection> {
        let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        let DecodedExecutionWord::Direct(reference) =
            self.word.decode().map_err(|_| malformed())?
        else {
            return Ok(None);
        };
        if reference.kind() != DirectKind::Boxed {
            return Ok(None);
        }
        let project = |source: &LiveB5Source<'owner>| {
            let (space, start, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| malformed())?;
            let header = LiveRegionSemanticSource::direct_header(source, space, start)
                .map_err(|_| malformed())?;
            if header.kind() != ObjectKind::BigInt {
                return Ok(None);
            }
            source
                .direct_bigint_view(space, start, header)
                .map(Some)
                .map_err(|_| malformed())
        };
        if let Some(source) = self.source {
            project(source)
        } else {
            let source =
                LiveB5Source::open_region_set_detach(self.owner).map_err(|_| malformed())?;
            project(&source)
        }
    }

    /// Project one finite number into host-owned scalar vocabulary.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when a resident numeric descriptor is
    /// malformed or its owned projection cannot be allocated.
    pub fn as_number(&self) -> Result<Option<RegionSetNumber>, RegionSetTermProjectionRejection> {
        if let Some(bits) = self.direct_float_bits()? {
            return Ok(Some(RegionSetNumber::Float(f64::from_bits(bits))));
        }
        if let Some(value) = self.as_small() {
            return Ok(Some(RegionSetNumber::Small(value)));
        }
        if let Some(number) = self.with_literal_area_object(|view| {
            if !matches!(
                view.shape(),
                FragmentObjectShape::Float | FragmentObjectShape::BigInt
            ) {
                return Ok(None);
            }
            let number = match view
                .area()
                .fragment_storage()
                .numeric_projection(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                FragmentNumericProjection::FloatBits(bits) => {
                    RegionSetNumber::Float(f64::from_bits(bits))
                }
                FragmentNumericProjection::BigInt { sign, limbs } => {
                    let digit_count = limbs
                        .len()
                        .checked_mul(2)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    let mut digits = Vec::new();
                    digits
                        .try_reserve_exact(digit_count)
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    for limb in limbs.iter() {
                        digits.push(limb as u32);
                        digits.push((limb >> 32) as u32);
                    }
                    while digits.last() == Some(&0) {
                        digits.pop();
                    }
                    let sign = match sign {
                        FragmentBigIntSign::Positive => NumBigIntSign::Plus,
                        FragmentBigIntSign::Negative => NumBigIntSign::Minus,
                    };
                    RegionSetNumber::BigInt(NumBigInt::from_slice(sign, &digits))
                }
            };
            Ok(Some(number))
        })? {
            return Ok(number);
        }
        if let Some(value) = self.direct_bigint_view()? {
            let digit_count = value
                .limb_count()
                .checked_mul(2)
                .ok_or(RegionSetTermProjectionRejection::Allocation)?;
            let mut digits = Vec::new();
            digits
                .try_reserve_exact(digit_count)
                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
            for limb in value.iter_limbs() {
                digits.push(limb as u32);
                digits.push((limb >> 32) as u32);
            }
            while digits.last() == Some(&0) {
                digits.pop();
            }
            let sign = match value.sign {
                ResidentBigIntSign::Positive => NumBigIntSign::Plus,
                ResidentBigIntSign::Negative => NumBigIntSign::Minus,
            };
            return Ok(Some(RegionSetNumber::BigInt(NumBigInt::from_slice(
                sign, &digits,
            ))));
        }
        let Some(descriptor) = self.external_descriptor()? else {
            return Ok(None);
        };
        match descriptor {
            ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_)
            | ResidentDescriptorView::NativeRecord(_) => Ok(None),
        }
    }

    /// Classify one integer without allocating an owned bignum.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when a resident descriptor is malformed.
    pub fn integer_sign_magnitude(
        &self,
    ) -> Result<RegionSetIntegerSignMagnitude, RegionSetTermProjectionRejection> {
        if self.direct_float_bits()?.is_some() {
            return Ok(RegionSetIntegerSignMagnitude::Float);
        }
        if let Some(value) = self.as_small() {
            return Ok(if value.is_negative() {
                RegionSetIntegerSignMagnitude::Negative(value.unsigned_abs())
            } else {
                RegionSetIntegerSignMagnitude::Nonnegative(value as u64)
            });
        }
        if let Some(value) = self.with_literal_area_object(|view| {
            let value = match view.shape() {
                FragmentObjectShape::Float => RegionSetIntegerSignMagnitude::Float,
                FragmentObjectShape::BigInt => {
                    match view
                        .area()
                        .fragment_storage()
                        .numeric_projection(view.root())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    {
                        FragmentNumericProjection::FloatBits(_) => {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        FragmentNumericProjection::BigInt { sign, limbs } => {
                            if limbs.len() != 1 {
                                match sign {
                                    FragmentBigIntSign::Positive => {
                                        RegionSetIntegerSignMagnitude::PositiveOverflow
                                    }
                                    FragmentBigIntSign::Negative => {
                                        RegionSetIntegerSignMagnitude::NegativeOverflow
                                    }
                                }
                            } else {
                                let magnitude = limbs.get(0).ok_or(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                )?;
                                match sign {
                                    FragmentBigIntSign::Positive => {
                                        RegionSetIntegerSignMagnitude::Nonnegative(magnitude)
                                    }
                                    FragmentBigIntSign::Negative => {
                                        RegionSetIntegerSignMagnitude::Negative(magnitude)
                                    }
                                }
                            }
                        }
                    }
                }
                _ => RegionSetIntegerSignMagnitude::NotInteger,
            };
            Ok(value)
        })? {
            return Ok(value);
        }
        if let Some(value) = self.direct_bigint_view()? {
            let Some(magnitude) = (value.limb_count() == 1).then(|| value.limb_words[0].raw())
            else {
                return Ok(match value.sign {
                    ResidentBigIntSign::Positive => RegionSetIntegerSignMagnitude::PositiveOverflow,
                    ResidentBigIntSign::Negative => RegionSetIntegerSignMagnitude::NegativeOverflow,
                });
            };
            return Ok(match value.sign {
                ResidentBigIntSign::Positive => {
                    RegionSetIntegerSignMagnitude::Nonnegative(magnitude)
                }
                ResidentBigIntSign::Negative => RegionSetIntegerSignMagnitude::Negative(magnitude),
            });
        }
        let _ = self.external_descriptor()?;
        Ok(RegionSetIntegerSignMagnitude::NotInteger)
    }

    /// Copy a bounded little-endian magnitude window from one integer.
    ///
    /// The returned length is the complete limb count. A caller may request
    /// windows of that retained value across reductions without allocating a
    /// host-owned bignum or exposing its resident descriptor. A noninteger
    /// returns `None`, and a window past the end copies no limbs.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the resident descriptor is malformed.
    pub fn copy_integer_limb_window(
        &self,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        if let Some(value) = self.as_small() {
            if start == 0 && !destination.is_empty() {
                destination[0] = value.unsigned_abs();
            }
            return Ok(Some(1));
        }
        if let Some(length) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::BigInt {
                return Ok(None);
            }
            let FragmentNumericProjection::BigInt { limbs, .. } = view
                .area()
                .fragment_storage()
                .numeric_projection(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            };
            if start < limbs.len() {
                for (target, limb) in destination.iter_mut().zip(limbs.iter().skip(start)) {
                    *target = limb;
                }
            }
            Ok(Some(limbs.len()))
        })? {
            return Ok(length);
        }
        if let Some(value) = self.direct_bigint_view()? {
            if let Some(remaining) = value.limb_words.get(start..) {
                for (target, word) in destination.iter_mut().zip(remaining.iter()) {
                    *target = word.raw();
                }
            }
            return Ok(Some(value.limb_count()));
        }
        let _ = self.external_descriptor()?;
        Ok(None)
    }

    pub(super) fn is_positive_integer(&self) -> Result<bool, RegionSetTermProjectionRejection> {
        if let Some(value) = self.as_small() {
            return Ok(value > 0);
        }
        if let Some(positive) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::BigInt {
                return Ok(false);
            }
            Ok(matches!(
                view.area()
                    .fragment_storage()
                    .numeric_projection(view.root())
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                FragmentNumericProjection::BigInt {
                    sign: FragmentBigIntSign::Positive,
                    ..
                }
            ))
        })? {
            return Ok(positive);
        }
        if let Some(value) = self.direct_bigint_view()? {
            return Ok(value.sign == ResidentBigIntSign::Positive);
        }
        let _ = self.external_descriptor()?;
        Ok(false)
    }

    /// Project the process-wide atom registry index encoded by an immediate.
    ///
    /// The index is not canonical atom identity. The caller must join it to
    /// its exact atom-table context before using atom equality or ordering.
    ///
    /// # Panics
    ///
    /// Panics only if this owner-joined view contains a structurally malformed
    /// execution word, which its safe constructor forbids.
    #[must_use]
    pub fn atom_registry_index(&self) -> Option<u32> {
        match self
            .word
            .decode()
            .expect("a joined word remains structurally valid")
        {
            DecodedExecutionWord::Atom(index) => Some(index),
            _ => None,
        }
    }

    /// Whether this term is the empty list immediate.
    ///
    /// # Panics
    ///
    /// Panics only if this owner-joined view contains a structurally malformed
    /// execution word, which its safe constructor forbids.
    #[must_use]
    pub fn is_nil(&self) -> bool {
        matches!(
            self.word
                .decode()
                .expect("a joined word remains structurally valid"),
            DecodedExecutionWord::Nil
        )
    }

    /// Project the canonical port identity from this exact resident owner.
    ///
    /// The identity is cloned from the validated resident descriptor. No raw
    /// execution word, descriptor coordinate, or owner capability escapes.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when an external resident descriptor is
    /// malformed for this owner.
    pub fn as_port(&self) -> Result<Option<Port>, RegionSetTermProjectionRejection> {
        if let Some(port) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Port {
                return Ok(None);
            }
            let identity = view
                .area()
                .clone_external_identity_for_term(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            match identity {
                B5ExternalIdentityHandoff::Port(port) => Ok(Some(port)),
                _ => Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
            }
        })? {
            return Ok(port);
        }
        Ok(match self.external_descriptor()? {
            Some(ResidentDescriptorView::Port(descriptor)) => Some(descriptor.identity.clone()),
            Some(
                ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_)
                | ResidentDescriptorView::NativeRecord(_),
            )
            | None => None,
        })
    }

    /// Project one opaque resource handle from this exact resident owner.
    ///
    /// The returned handle clones only the resource's reference-counted
    /// allocation identity. It exposes no descriptor coordinate or owner
    /// capability, and it preserves the resource's current open or closed
    /// state.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when an external resident descriptor is
    /// malformed for this owner.
    pub fn as_resource_ref(&self) -> Result<Option<ResourceRef>, RegionSetTermProjectionRejection> {
        if let Some(resource) = self.with_literal_area_object(|view| {
            let resource = match view.shape() {
                FragmentObjectShape::Resource => Some(
                    view.area()
                        .joined_resource_identity(view.root())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .clone_resource(),
                ),
                FragmentObjectShape::MagicRef => view
                    .area()
                    .joined_magic_projection(view.root())
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .payload
                    .downcast_ref::<ResourceRef>()
                    .cloned(),
                _ => None,
            };
            Ok(resource)
        })? {
            return Ok(resource);
        }
        Ok(match self.external_descriptor()? {
            Some(ResidentDescriptorView::Resource(descriptor)) => Some(descriptor.resource.clone()),
            Some(ResidentDescriptorView::MagicRef(descriptor)) => {
                descriptor.payload.downcast_ref::<ResourceRef>().cloned()
            }
            Some(
                ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_)
                | ResidentDescriptorView::NativeRecord(_),
            )
            | None => None,
        })
    }

    /// Lend one opaque resource payload for this callback.
    ///
    /// A literal-area resource clones its reference-counted handle for the
    /// call. The callback sees only the diagnostic type name and erased payload
    /// borrow. It receives no `ResourceRef`, descriptor coordinate, or close
    /// authority, and its higher-ranked borrow cannot escape.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when an external resident descriptor is
    /// malformed for this owner.
    pub fn with_resource_view<R>(
        &self,
        read: impl for<'resource> FnOnce(&'static str, &'resource dyn Any) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let mut read = Some(read);
        if let Some(result) = self.with_literal_area_object(|view| {
            let result = match view.shape() {
                FragmentObjectShape::Resource => {
                    let resource = view
                        .area()
                        .joined_resource_identity(view.root())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .clone_resource();
                    Some(read.take().ok_or(
                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                    )?(
                        resource.type_name(), resource.as_erased_any()
                    ))
                }
                FragmentObjectShape::MagicRef => {
                    let magic = view
                        .area()
                        .joined_magic_projection(view.root())
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if let Some(resource) = magic.payload.downcast_ref::<ResourceRef>() {
                        let callback = read
                            .take()
                            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        Some(callback(resource.type_name(), resource.as_erased_any()))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            Ok(result)
        })? {
            return Ok(result);
        }
        let read = read.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(match self.external_descriptor()? {
            Some(ResidentDescriptorView::Resource(descriptor)) => Some(read(
                descriptor.resource.type_name(),
                descriptor.resource.as_erased_any(),
            )),
            Some(ResidentDescriptorView::MagicRef(descriptor)) => descriptor
                .payload
                .downcast_ref::<ResourceRef>()
                .map(|resource| read(resource.type_name(), resource.as_erased_any())),
            Some(
                ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_)
                | ResidentDescriptorView::NativeRecord(_),
            )
            | None => None,
        })
    }

    /// Compare one resident source with a validator-admitted `select_val` case.
    ///
    /// OTP admits homogeneous integer, float, or atom case tables. This narrow
    /// comparison reads only immediate fields or one checked resident numeric
    /// descriptor. It allocates no semantic traversal workspace. Integer and
    /// atom equality is exact, while finite floats preserve OTP's exact signed
    /// zero distinction.
    ///
    /// `Ok(None)` means the proposed case is outside the validator-admitted
    /// scalar families. A source outside the case's family is an ordinary
    /// `Ok(Some(false))` miss.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident descriptor is
    /// malformed for its exact owner.
    pub fn select_val_exact_scalar_equal(
        &self,
        case: &RegionSetTermRef<'_>,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        let self_area = self.with_literal_area_object(|_| Ok(()))?;
        let case_area = case.with_literal_area_object(|_| Ok(()))?;
        if self_area.is_some() || case_area.is_some() {
            let project = |term: &RegionSetTermRef<'_>| {
                if let Some(value) = term.as_small() {
                    return Ok(ResidentSelectValOwnedScalar::Small(value));
                }
                if let Some(atom) = term.atom_registry_index() {
                    return Ok(ResidentSelectValOwnedScalar::Atom(atom));
                }
                Ok(match term.as_number()? {
                    Some(RegionSetNumber::BigInt(value)) => {
                        ResidentSelectValOwnedScalar::BigInt(value)
                    }
                    Some(RegionSetNumber::Float(value)) => {
                        ResidentSelectValOwnedScalar::Float(value.to_bits())
                    }
                    Some(RegionSetNumber::Small(value)) => {
                        ResidentSelectValOwnedScalar::Small(value)
                    }
                    None => ResidentSelectValOwnedScalar::Other,
                })
            };
            let source = project(self)?;
            let case = project(case)?;
            let equal = match case {
                ResidentSelectValOwnedScalar::Small(case) => match source {
                    ResidentSelectValOwnedScalar::Small(source) => source == case,
                    _ => false,
                },
                ResidentSelectValOwnedScalar::BigInt(case) => match source {
                    ResidentSelectValOwnedScalar::BigInt(source) => source == case,
                    _ => false,
                },
                ResidentSelectValOwnedScalar::Float(case) => match source {
                    ResidentSelectValOwnedScalar::Float(source) => source == case,
                    _ => false,
                },
                ResidentSelectValOwnedScalar::Atom(case) => match source {
                    ResidentSelectValOwnedScalar::Atom(source) => source == case,
                    _ => false,
                },
                ResidentSelectValOwnedScalar::Other => return Ok(None),
            };
            return Ok(Some(equal));
        }
        let source = self.select_val_scalar()?;
        let case = case.select_val_scalar()?;
        let equal = match case {
            ResidentSelectValScalar::Small(case) => match source {
                ResidentSelectValScalar::Small(source) => source == case,
                ResidentSelectValScalar::BigInt(_)
                | ResidentSelectValScalar::Float(_)
                | ResidentSelectValScalar::Atom(_)
                | ResidentSelectValScalar::Other => false,
            },
            ResidentSelectValScalar::BigInt(case) => match source {
                ResidentSelectValScalar::BigInt(source) => source == case,
                ResidentSelectValScalar::Small(_)
                | ResidentSelectValScalar::Float(_)
                | ResidentSelectValScalar::Atom(_)
                | ResidentSelectValScalar::Other => false,
            },
            ResidentSelectValScalar::Float(case) => match source {
                ResidentSelectValScalar::Float(source) => source == case,
                ResidentSelectValScalar::Small(_)
                | ResidentSelectValScalar::BigInt(_)
                | ResidentSelectValScalar::Atom(_)
                | ResidentSelectValScalar::Other => false,
            },
            ResidentSelectValScalar::Atom(case) => match source {
                ResidentSelectValScalar::Atom(source) => source == case,
                ResidentSelectValScalar::Small(_)
                | ResidentSelectValScalar::BigInt(_)
                | ResidentSelectValScalar::Float(_)
                | ResidentSelectValScalar::Other => false,
            },
            ResidentSelectValScalar::Other => return Ok(None),
        };
        Ok(Some(equal))
    }

    fn select_val_scalar(
        &self,
    ) -> Result<ResidentSelectValScalar<'_>, RegionSetTermProjectionRejection> {
        if let Some(value) = self.as_small() {
            return Ok(ResidentSelectValScalar::Small(value));
        }
        if let Some(index) = self.atom_registry_index() {
            return Ok(ResidentSelectValScalar::Atom(index));
        }
        if let Some(bits) = self.direct_float_bits()? {
            return Ok(ResidentSelectValScalar::Float(bits));
        }
        if let Some(view) = self.direct_bigint_view()? {
            return Ok(ResidentSelectValScalar::BigInt(view));
        }
        let _ = self.external_descriptor()?;
        Ok(ResidentSelectValScalar::Other)
    }

    /// Compare two lexical resident roots with BEAM `=:=` semantics.
    ///
    /// Completes inside this immutable loan without a comparison yield or
    /// traversal reduction charge.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is malformed
    /// or the fallible comparison stack cannot be reserved.
    pub fn exact_equal(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.equal_synchronous(other, SemanticEquality::Exact)
    }

    /// Compare one resident root with one activated value using BEAM `=:=`.
    ///
    /// Completes inside this immutable loan without a comparison yield or
    /// traversal reduction charge.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if either graph is malformed or the
    /// fallible comparison stack cannot be reserved.
    pub fn exact_equal_activated(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.equal_activated_synchronous(other, SemanticEquality::Exact)
    }

    /// Compare two lexical resident roots with BEAM `==` semantics.
    ///
    /// Numeric values compare without rounding integers through f64. Map keys
    /// remain exact through their whole graph. The comparison finishes in this
    /// immutable borrow without traversal reductions or a continuation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is malformed
    /// or the comparison stack cannot be allocated.
    pub fn equivalent_equal(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.equal_synchronous(other, SemanticEquality::Equivalent)
    }

    /// Compare one resident root with one activated value using BEAM `==`.
    ///
    /// Numeric values coerce while map keys remain exact. The comparison
    /// finishes in this immutable borrow without traversal reductions.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if either graph is malformed or the
    /// comparison stack cannot be allocated.
    pub fn equivalent_equal_activated(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.equal_activated_synchronous(other, SemanticEquality::Equivalent)
    }

    /// Lend one whole-byte resident binary for this callback invocation.
    ///
    /// A byte-aligned resident lease is borrowed directly from its exact
    /// owner, including immutable literal-area backing. An unaligned lease uses
    /// call-local aligned storage. Inline binary bytes use bounded call-local
    /// storage because they are packed into semantic words. A whole-byte
    /// match-context view uses call-local aligned storage. Partial bitstrings and non-binary values
    /// return `Ok(None)` without invoking `read`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection before invoking `read` when resident
    /// storage is malformed or its byte extent cannot fit the host address
    /// space.
    pub fn with_binary_bytes<R>(
        &self,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.with_binary_slice(0, None, read)
    }

    /// Lend one exact byte window from a whole-byte resident binary.
    ///
    /// An overflowing or out-of-range request returns `Ok(None)` without
    /// invoking `read`. A valid zero-length request invokes `read` with an
    /// empty slice. Unaligned backing bits are copied into call-local aligned
    /// storage. A whole-byte match-context view also uses call-local aligned
    /// storage. Partial bitstrings and non-binary values return `Ok(None)`
    /// without invocation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection before invoking `read` when resident
    /// storage is malformed or its byte extent cannot fit the host address
    /// space.
    pub fn with_binary_window<R>(
        &self,
        start: usize,
        len: usize,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.with_binary_slice(start, Some(len), read)
    }

    fn with_binary_slice<R>(
        &self,
        requested_start: usize,
        requested_len: Option<usize>,
        read: impl for<'bytes> FnOnce(&'bytes [u8]) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let reference = match decoded {
            DecodedExecutionWord::Direct(reference) => reference,
            DecodedExecutionWord::External(reference) => {
                // Resolve immutable literal backing under the live owner without
                // opening a general semantic source or normalizing into a Vec.
                if reference.kind() == ExternalKind::Boxed
                    && let Ok(core) = self.owner.live_header()
                    && core.validate_geometry().is_ok()
                    && let Some(slot) = reference
                        .owner_slot()
                        .checked_sub(1)
                        .and_then(|index| core.cold.get(index as usize))
                    && let ColdRecord::LiteralArea(area) = &slot.record
                    && let Some((root, _)) = area.resolve_public_external_root_and_words(reference)
                    && root.shape() == FragmentObjectShape::Binary
                    && let Ok(projection) = area.joined_binary_projection(root)
                    && validate_fragment_binary_projection(&projection).is_ok()
                {
                    match projection {
                        JoinedFragmentBinaryProjection::Leased {
                            bit_start,
                            bit_len,
                            owner,
                            ..
                        } if bit_start.is_multiple_of(8) => {
                            let byte_start = usize::try_from(bit_start / 8)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            let byte_len = usize::try_from(bit_len / 8)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            let Some(end) = requested_start
                                .checked_add(requested_len.unwrap_or(byte_len))
                                .filter(|&end| end <= byte_len)
                            else {
                                return Ok(None);
                            };
                            return Ok(Some(read(
                                &owner.accessible_bytes()
                                    [byte_start + requested_start..byte_start + end],
                            )));
                        }
                        JoinedFragmentBinaryProjection::Inline { bit_len, data, .. } => {
                            let byte_len = (bit_len / 8) as usize;
                            let Some(end) = requested_start
                                .checked_add(requested_len.unwrap_or(byte_len))
                                .filter(|&end| end <= byte_len)
                            else {
                                return Ok(None);
                            };
                            let mut bytes = [0_u8; 64];
                            for (chunk, word) in bytes.chunks_mut(8).zip(data) {
                                chunk.copy_from_slice(&word.scalar_payload_bits().to_be_bytes());
                            }
                            return Ok(Some(read(&bytes[requested_start..end])));
                        }
                        _ => {}
                    }
                }
                let mut read = Some(read);
                let mut literal_area = false;
                let area_result = self.with_published_source(|source| {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let Some(view) =
                        literal_area_object_view(self.owner, source, reference, reference.kind())?
                    else {
                        return Ok(None);
                    };
                    literal_area = true;
                    with_literal_area_binary_window(
                        &view,
                        requested_start,
                        requested_len,
                        read.take()
                            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                    )
                })?;
                if literal_area {
                    return Ok(area_result);
                }
                let Some(source) = self.prepare_binary_match_source()? else {
                    return Ok(None);
                };
                let Some(bytes) = source.copy_aligned_window(requested_start, requested_len)?
                else {
                    return Ok(None);
                };
                let read = read.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return Ok(Some(read(&bytes)));
            }
            DecodedExecutionWord::NonValue => {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => return Ok(None),
        };

        self.with_published_source(|source| {
            let (space, object_start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if kind != DirectKind::Boxed {
                return Ok(None);
            }
            let header = match source
                .word(space, object_start)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .decode_control()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                ObjectStorageControl::Header(header) => header,
                _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
            };
            if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) {
                return Ok(None);
            }
            let (window, descriptor) = source
                .validate_binary_window_with_lease(space, object_start, header)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if header.kind() != ObjectKind::Binary || !window.bit_len.is_multiple_of(8) {
                return Ok(None);
            }

            let byte_len = usize::try_from(window.bit_len / 8)
                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
            let len = requested_len.unwrap_or(byte_len);
            let Some(requested_end) = requested_start.checked_add(len) else {
                return Ok(None);
            };
            if requested_end > byte_len {
                return Ok(None);
            }

            if let (Some(bit_start), Some(descriptor)) = (window.bit_start, descriptor) {
                if !bit_start.is_multiple_of(8) {
                    let requested_bit_start = u64::try_from(requested_start)
                        .ok()
                        .and_then(|start| start.checked_mul(8))
                        .and_then(|start| bit_start.checked_add(start))
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    let requested_bits = u64::try_from(len)
                        .ok()
                        .and_then(|len| len.checked_mul(8))
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    #[cfg(any(test, feature = "test-observability"))]
                    if crate::binary_window_allocation_fault::refuse_normalization_reserve(len) {
                        return Err(RegionSetTermProjectionRejection::Allocation);
                    }
                    let mut aligned = Vec::new();
                    aligned
                        .try_reserve_exact(len)
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    aligned.resize(len, 0);
                    copy_bits(
                        &mut aligned,
                        0,
                        descriptor.owner().accessible_bytes(),
                        requested_bit_start,
                        requested_bits,
                    );
                    return Ok(Some(read(&aligned)));
                }
                let value_start = usize::try_from(bit_start / 8)
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                let backing_start = value_start
                    .checked_add(requested_start)
                    .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                let backing_end = backing_start
                    .checked_add(len)
                    .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                let bytes = descriptor
                    .owner()
                    .accessible_bytes()
                    .get(backing_start..backing_end)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return Ok(Some(read(bytes)));
            }
            if window.bit_start.is_some() || window.lease.is_some() || byte_len > 64 {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }

            let mut inline = [0_u8; 64];
            for (index, byte) in inline.iter_mut().take(byte_len).enumerate() {
                let word_index = object_start
                    .checked_add(3)
                    .and_then(|data_start| data_start.checked_add(index / 8))
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let word = source
                    .word(space, word_index)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .raw();
                *byte = (word >> (56 - (index % 8) * 8)) as u8;
            }
            Ok(Some(read(&inline[requested_start..requested_end])))
        })
    }

    /// Retain aligned byte input without keeping a resident storage borrow.
    ///
    /// Non-binaries, unaligned windows and inputs above `maximum_bytes`
    /// return `None`. Inline payloads use fixed storage; leased payloads
    /// clone only the original backing owner.
    ///
    /// # Errors
    /// Rejects malformed storage or a backing owner that cannot be pinned.
    #[doc(hidden)]
    pub fn retain_binary_input(
        &self,
        maximum_bytes: usize,
    ) -> Result<Option<RegionSetBinaryInput>, RegionSetTermProjectionRejection> {
        let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        self.with_published_source(
            |source| match self.word.decode().map_err(|_| malformed())? {
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (space, start, _) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| malformed())?;
                    let ObjectStorageControl::Header(header) = source
                        .word(space, start)
                        .map_err(|_| malformed())?
                        .decode_control()
                        .map_err(|_| malformed())?
                    else {
                        return Err(malformed());
                    };
                    if header.kind() != ObjectKind::Binary {
                        return Ok(None);
                    }
                    let (window, lease) = source
                        .validate_binary_window_with_lease(space, start, header)
                        .map_err(|_| malformed())?;
                    if !window.bit_len.is_multiple_of(8) {
                        return Ok(None);
                    }
                    let len = usize::try_from(window.bit_len / 8).map_err(|_| malformed())?;
                    if len > maximum_bytes {
                        return Ok(None);
                    }
                    if let Some(lease) = lease {
                        return RegionSetBinaryInput::leased(
                            lease.owner(),
                            window.bit_start.ok_or_else(malformed)?,
                            window.bit_len,
                            maximum_bytes,
                        );
                    }
                    if len > 64 || window.bit_start.is_some() || window.lease.is_some() {
                        return Err(malformed());
                    }
                    let mut bytes = [0; 64];
                    for (index, byte) in bytes[..len].iter_mut().enumerate() {
                        let bits = source
                            .word(space, start + 3 + index / 8)
                            .map_err(|_| malformed())?
                            .raw();
                        *byte = (bits >> (56 - index % 8 * 8)) as u8;
                    }
                    Ok(Some(RegionSetBinaryInput::inline(bytes, len)))
                }
                DecodedExecutionWord::External(reference) => {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| malformed())?;
                    let Some(view) =
                        literal_area_object_view(self.owner, source, reference, reference.kind())?
                    else {
                        return Ok(None);
                    };
                    if view.shape() != FragmentObjectShape::Binary {
                        return Ok(None);
                    }
                    let projection = view
                        .area()
                        .joined_binary_projection(view.root())
                        .map_err(|_| malformed())?;
                    let (kind, bit_len) = validate_fragment_binary_projection(&projection)
                        .map_err(|_| malformed())?;
                    if kind != ObjectKind::Binary || !bit_len.is_multiple_of(8) {
                        return Ok(None);
                    }
                    let len = usize::try_from(bit_len / 8).map_err(|_| malformed())?;
                    if len > maximum_bytes {
                        return Ok(None);
                    }
                    match projection {
                        JoinedFragmentBinaryProjection::Leased {
                            owner, bit_start, ..
                        } => RegionSetBinaryInput::leased(
                            owner.read(),
                            bit_start,
                            bit_len,
                            maximum_bytes,
                        ),
                        JoinedFragmentBinaryProjection::Inline { data, .. } => {
                            if len > 64 {
                                return Err(malformed());
                            }
                            let mut bytes = [0; 64];
                            for (index, byte) in bytes[..len].iter_mut().enumerate() {
                                let bits = data
                                    .get(index / 8)
                                    .ok_or_else(malformed)?
                                    .scalar_payload_bits();
                                *byte = (bits >> (56 - index % 8 * 8)) as u8;
                            }
                            Ok(Some(RegionSetBinaryInput::inline(bytes, len)))
                        }
                    }
                }
                DecodedExecutionWord::NonValue => Err(malformed()),
                _ => Ok(None),
            },
        )
    }

    /// Copy one whole-byte resident binary into host-owned bytes.
    ///
    /// Partial bitstrings and non-binary values return `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when storage is malformed, byte extent
    /// conversion overflows, or the output buffer cannot be allocated.
    pub fn as_binary_bytes(&self) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        self.with_binary_bytes(|source| {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(source.len())
                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
            bytes.extend_from_slice(source);
            Ok(bytes)
        })?
        .transpose()
    }

    /// Copy a whole-byte bitstring view into aligned host-owned bytes.
    ///
    /// The backing bit offset may be unaligned. Partial-byte and non-bitstring
    /// values return `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the source window is malformed, or
    /// an allocation rejection if the aligned byte buffer cannot be prepared.
    pub fn copy_aligned_bitstring_bytes(
        &self,
    ) -> Result<Option<Vec<u8>>, RegionSetTermProjectionRejection> {
        if let Some(bytes) =
            self.with_literal_area_object(|view| copy_literal_area_bitstring(&view))?
        {
            return Ok(bytes);
        }
        self.prepare_binary_match_source()?
            .map(|source| source.copy_aligned_bytes())
            .transpose()
            .map(|bytes| bytes.flatten())
    }

    /// Return the exact bit extent of one resident binary, bitstring, or
    /// match context's remaining window.
    ///
    /// This sizing-only projection copies no payload and exposes no owner or
    /// storage coordinate.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the binary or match-context source is
    /// malformed for this owner, or semantic projection preparation fails.
    pub fn bitstring_bit_len(&self) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        if let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            let one_based_slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference(one_based_slot)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentMatchContext {
                let source = LiveB5Source::open(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let ResidentDescriptorView::MatchContext(context) = self
                    .owner
                    .project_descriptor(qualified)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                else {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                };
                source
                    .validate_match_context_source(context, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return context
                    .bit_end
                    .checked_sub(context.bit_position.get())
                    .map(Some)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
        }
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_binary_bit_len(&source).map_err(map_live_semantic_rejection)
    }

    /// Classify this binary's source layout for OTP's iovec payload split.
    ///
    /// The result contains no resident word, lease, or backing coordinate.
    /// A non-bitstring value returns `None`. Allocation refusal leaves the
    /// original source intact for a yielding caller to retry.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the binary or match-context source is
    /// malformed for this owner, or semantic projection preparation fails.
    pub fn etf_iovec_scattered_payload(
        &self,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        let Some(bit_len) = self.bitstring_bit_len()? else {
            return Ok(None);
        };
        if bit_len <= BINARY_INLINE_BITS_LIMIT {
            return Ok(Some(false));
        }
        Ok(self
            .prepare_binary_match_source()?
            .map(|source| source.etf_iovec_scattered_payload()))
    }

    /// Observe whether a bitstring uses inline heap storage.
    ///
    /// Inline bitstrings correspond to OTP heap binaries. Leased windows and
    /// match contexts correspond to OTP sub binaries, including short writable
    /// windows. This observes qualified storage, not the visible byte length.
    /// Non-bitstrings return `None`; no owner or descriptor escapes the borrow.
    ///
    /// # Errors
    /// Returns a projection rejection if the current owner, window or descriptor
    /// does not satisfy its canonical storage contract.
    pub fn bitstring_is_inline(&self) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        self.with_published_source(|source| {
            let decoded = self
                .word
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let reference = match decoded {
                DecodedExecutionWord::Direct(reference) => reference,
                DecodedExecutionWord::External(reference) => {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let slot = NonZeroU32::new(reference.owner_slot())
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let qualified = self
                        .owner
                        .descriptor_reference_in_source(slot, Some(source))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                        let view = literal_area_object_view(
                            self.owner,
                            source,
                            reference,
                            reference.kind(),
                        )?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        return Ok(literal_area_binary_info(&view)?.map(|binary| binary.inline));
                    }
                    let ResidentDescriptorView::MatchContext(context) = self
                        .owner
                        .project_descriptor_in_source(qualified, Some(source))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    else {
                        return Ok(None);
                    };
                    source
                        .validate_match_context_source(context, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    return Ok(Some(false));
                }
                DecodedExecutionWord::NonValue => {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                _ => return Ok(None),
            };
            let (space, start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if kind != DirectKind::Boxed {
                return Ok(None);
            }
            let header = match source
                .word(space, start)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .decode_control()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            {
                ObjectStorageControl::Header(header)
                    if matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) =>
                {
                    header
                }
                ObjectStorageControl::Header(_) => return Ok(None),
                _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
            };
            let window = source
                .validate_binary_window(space, start, header)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(window.lease.is_none()))
        })
    }

    /// Return the byte size of the allocation referenced by a bitstring.
    ///
    /// OTP reports the retained BinRef allocation for a leased window, even
    /// when its visible slice is shorter. An inline bitstring has no BinRef,
    /// so its complete-byte count excludes a partial final byte. The result
    /// carries no lease or owner coordinate outside this lexical borrow.
    /// Loan-backed references reuse their checked geometry; standalone
    /// references validate the full descriptor directory before projection.
    ///
    /// # Errors
    ///
    /// Returns `OwnerStorageMalformed` if the binary window, match context, or
    /// retained lease does not satisfy this owner's projection contract.
    pub fn bitstring_referenced_byte_size(
        &self,
    ) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        let opened;
        let source = match self.source {
            Some(source) => source,
            None => {
                opened = LiveB5Source::open(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                &opened
            }
        };
        let projection_source = Some(source);
        let mut source_word = self.word;
        if let DecodedExecutionWord::External(reference) = source_word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let slot = NonZeroU32::new(reference.owner_slot())
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(slot, projection_source)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                let view =
                    literal_area_object_view(self.owner, source, reference, reference.kind())?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                return match literal_area_binary_info(&view)? {
                    Some(binary) if binary.inline => Ok(Some(binary.bit_len / 8)),
                    Some(binary) => u64::try_from(
                        binary
                            .retained_byte_charge
                            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                    )
                    .map(Some)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
                    None => Ok(None),
                };
            }
            let ResidentDescriptorView::MatchContext(context) = self
                .owner
                .project_descriptor_in_source(qualified, projection_source)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            else {
                return Ok(None);
            };
            source
                .validate_match_context_source(context, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            source_word = context.source;
        }
        if let DecodedExecutionWord::External(reference) = source_word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            let view = literal_area_object_view(self.owner, source, reference, reference.kind())?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            return match literal_area_binary_info(&view)? {
                Some(binary) if binary.inline => Ok(Some(binary.bit_len / 8)),
                Some(binary) => u64::try_from(
                    binary
                        .retained_byte_charge
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                )
                .map(Some)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed),
                None => Ok(None),
            };
        }
        let DecodedExecutionWord::Direct(reference) = source_word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        let (space, object_start, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if kind != DirectKind::Boxed {
            return Ok(None);
        }
        let header = match source
            .word(space, object_start)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_control()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            ObjectStorageControl::Header(header)
                if matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) =>
            {
                header
            }
            ObjectStorageControl::Header(_) => return Ok(None),
            _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        let window = source
            .validate_binary_window(space, object_start, header)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(lease) = window.lease else {
            return Ok(Some(window.bit_len / 8));
        };
        let slot = u32::try_from(lease.slot_index)
            .ok()
            .and_then(|slot| slot.checked_add(1))
            .and_then(NonZeroU32::new)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let qualified = self
            .owner
            .descriptor_reference_in_source(slot, projection_source)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if qualified.generation != lease.slot_generation
            || qualified.kind != DescriptorRecordKind::ResidentBinaryLease
        {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        let ResidentDescriptorView::BinaryLease(descriptor) = self
            .owner
            .project_descriptor_in_source(qualified, projection_source)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        if descriptor.generation() != lease.generation
            || descriptor.retained_words() != lease.retained_words
        {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        u64::try_from(descriptor.owner().referenced_byte_size())
            .map(Some)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)
    }

    /// Stream one selected resident bitstring prefix into reserved tail bytes.
    ///
    /// # Errors
    ///
    /// Returns an outer projection rejection if the source is malformed or
    /// semantic scratch cannot be prepared. The inner result reports binary
    /// builder input and capacity errors.
    pub fn push_bitstring_into(
        &self,
        builder: &mut BinaryBuilder<'_>,
        size_bits: Option<usize>,
        unit: u32,
    ) -> Result<Result<u64, BuildError>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_push_binary(&source, builder, size_bits, unit).map_err(map_live_semantic_rejection)
    }

    /// Stream one selected resident integer into reserved tail bytes.
    ///
    /// # Errors
    ///
    /// Returns an outer projection rejection if the source is malformed or
    /// semantic scratch cannot be prepared. The inner result reports binary
    /// builder input and capacity errors.
    pub fn push_integer_into(
        &self,
        builder: &mut BinaryBuilder<'_>,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_push_integer(&source, builder, bits, flags).map_err(map_live_semantic_rejection)
    }

    /// Stream one selected resident number as a float into reserved tail bytes.
    ///
    /// # Errors
    ///
    /// Returns an outer projection rejection if the source is malformed or
    /// semantic scratch cannot be prepared. The inner result reports binary
    /// builder input and capacity errors.
    pub fn push_float_into(
        &self,
        builder: &mut BinaryBuilder<'_>,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        lexical_push_float(&source, builder, bits, flags).map_err(map_live_semantic_rejection)
    }

    /// Return the byte length of one whole-byte resident binary view.
    ///
    /// This includes a byte-aligned match context's remaining window. Partial
    /// bitstrings and every non-binary family return `Ok(None)`. No backing,
    /// lease identity, or owner capability escapes the projection.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when resident storage is malformed or
    /// the byte extent cannot fit the host address space.
    pub fn binary_len(&self) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        let source = LiveRegionSemanticSource::new(self.owner, self.word)
            .map_err(map_live_semantic_rejection)?;
        let SemanticValue::Scalar(SemanticScalar::Binary(binary)) =
            source.root_value().map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        if !binary.bit_len().is_multiple_of(8) {
            return Ok(None);
        }
        usize::try_from(binary.bit_len() / 8)
            .map(Some)
            .map_err(|_| RegionSetTermProjectionRejection::Allocation)
    }

    /// Copy one exact resident binary byte window into a caller-owned buffer.
    ///
    /// `Ok(false)` means the root is not a whole-byte binary view or the
    /// requested window is outside its exact extent. The destination remains
    /// byte-for-byte unchanged on every false or error result. Work and scratch
    /// allocation are bounded by the inline representation limit. Leased
    /// windows copy directly from their retained backing without scratch.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when resident storage is malformed.
    pub fn copy_binary_window(
        &self,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.with_binary_window(start, destination.len(), |source| {
            destination.copy_from_slice(source);
        })
        .map(|window| window.is_some())
    }

    /// Select one existing Direct HAMT leaf under this map loan.
    ///
    /// The original map root must remain retained until every selected entry
    /// is published. Flat storage and an invalid packed child rank are
    /// distinct outcomes, so a valid Flat map keeps its ordinary iterator.
    ///
    /// # Errors
    /// Rejects malformed owner storage or a non-map root.
    #[doc(hidden)]
    pub fn prepare_map_iteration_run(
        &self,
        path: [u64; 2],
        reverse: bool,
    ) -> Result<PreparedResidentMapIterationSelection, RegionSetTermProjectionRejection> {
        if !matches!(self.class()?, LexicalTermClass::Map { .. }) {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        self.with_published_source(|source| {
            let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
            let semantic =
                LiveRegionSemanticSource::from_open_source(self.owner, source, self.word)
                    .map_err(|_| malformed())?;
            let SemanticValue::Object(object) = semantic.root_value().map_err(|_| malformed())?
            else {
                return Err(malformed());
            };
            if let Some((root, pair_count)) =
                semantic.direct_hamt_root(object).map_err(|_| malformed())?
            {
                return super::map_allocation::select_direct_hamt_iteration(
                    source, root, pair_count, path, reverse,
                )
                .map(|run| {
                    run.map_or(
                        PreparedResidentMapIterationSelection::InvalidPath,
                        PreparedResidentMapIterationSelection::Run,
                    )
                })
                .map_err(|_| malformed());
            }
            let DecodedExecutionWord::External(reference) =
                self.word.decode().map_err(|_| malformed())?
            else {
                return Ok(PreparedResidentMapIterationSelection::Flat);
            };
            source
                .validate_external(
                    reference,
                    RelocationWordLocation::Root(reference.word_offset() as usize),
                )
                .map_err(|_| malformed())?;
            if reference.kind() != ExternalKind::Boxed {
                return Err(malformed());
            }
            let slot = NonZeroU32::new(reference.owner_slot()).ok_or_else(malformed)?;
            let qualified = self
                .owner
                .descriptor_reference_in_source(slot, Some(source))
                .map_err(|_| malformed())?;
            match qualified.kind {
                DescriptorRecordKind::ResidentLiteralArea => {
                    let kind = LiteralAreaMapAllocationView::public_root_kind(
                        source,
                        reference,
                        RelocationWordLocation::Root(reference.word_offset() as usize),
                    )
                    .map_err(|_| malformed())?;
                    if matches!(
                        kind,
                        Some(
                            DirectMapAllocationKind::FlatMap { .. }
                                | DirectMapAllocationKind::HamtHead { .. }
                        )
                    ) {
                        Ok(PreparedResidentMapIterationSelection::Flat)
                    } else {
                        Err(malformed())
                    }
                }
                _ => Err(malformed()),
            }
        })
    }

    /// Hash this lexical root under the same exact law used by resident
    /// equality buckets.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the resident graph is malformed or
    /// the bounded semantic workspace cannot be prepared.
    pub fn exact_hash(&self) -> Result<u64, RegionSetTermProjectionRejection> {
        self.exact_hash_with_limit(MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
    }

    pub(super) fn exact_hash_with_limit(
        &self,
        configured_known_payload_bytes: usize,
    ) -> Result<u64, RegionSetTermProjectionRejection> {
        let operation = PreparedSemanticOperation::try_prepare_with_limit(
            |_budget| {
                Ok(SocketMessageSource {
                    live: self.semantic_source()?,
                })
            },
            configured_known_payload_bytes,
        )
        .map_err(map_live_semantic_rejection)?;
        semantic_hash_prepared_operation(&operation)
            .map(|(hash, _)| hash)
            .map_err(map_live_semantic_rejection)
    }

    #[cfg(test)]
    pub(super) fn semantic_equal_with_limit(
        &self,
        other: &RegionSetTermRef<'_>,
        relation: SemanticEquality,
        configured_known_payload_bytes: usize,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let operation = PreparedSemanticOperation::try_prepare_with_limit(
            |_budget| Ok((self.semantic_source()?, other.semantic_source()?)),
            configured_known_payload_bytes,
        )
        .map_err(map_live_semantic_rejection)?;
        semantic_equal_prepared_operation(&operation, relation)
            .map(|(equal, _)| equal)
            .map_err(map_live_semantic_rejection)
    }

    /// Lend one tuple's checked coordinate for several projections.
    ///
    /// The coordinate remains qualified only while this immutable source
    /// borrow is live. Non-tuples return `Ok(None)`.
    ///
    /// # Errors
    /// Returns a projection rejection for malformed tuple storage.
    pub fn with_tuple<R>(
        &self,
        read: impl for<'loan> FnOnce(RegionSetTupleRef<'loan>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        if self.word == ExecutionWord::empty_tuple() {
            qualified_immediate_term_class(self.owner, self.word, self.source)
                .map_err(map_live_semantic_rejection)?;
            return Ok(Some(read(RegionSetTupleRef {
                owner: self.owner,
                source: self.source,
                coordinate: None,
                arity: 0,
                _thread_bound: PhantomData,
            })));
        }
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let DecodedExecutionWord::Direct(reference) = decoded else {
            let DecodedExecutionWord::External(reference) = decoded else {
                return Ok(None);
            };
            return self.with_published_source(|source| {
                let Some(view) =
                    literal_area_object_view(self.owner, source, reference, ExternalKind::Boxed)?
                else {
                    return Ok(None);
                };
                if view.shape() != FragmentObjectShape::Tuple {
                    return Ok(None);
                }
                let arity = view
                    .physical_words()
                    .checked_sub(1)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                Ok(Some(read(RegionSetTupleRef {
                    owner: self.owner,
                    source: Some(source),
                    coordinate: Some(RegionSetTupleCoordinate::LiteralArea {
                        reference,
                        generation: view.generation(),
                    }),
                    arity,
                    _thread_bound: PhantomData,
                })))
            });
        };
        if reference.kind() != DirectKind::Boxed {
            return Ok(None);
        }
        self.with_published_source(|source| {
            let Some((space, start, arity)) = self.direct_tuple_in_source(source, reference)?
            else {
                return Ok(None);
            };
            Ok(Some(read(RegionSetTupleRef {
                owner: self.owner,
                source: Some(source),
                coordinate: Some(RegionSetTupleCoordinate::Direct(space, start)),
                arity,
                _thread_bound: PhantomData,
            })))
        })
    }

    /// Project the arity of one direct tuple.
    ///
    /// Returns `Ok(None)` for every other term family.
    ///
    /// # Errors
    /// Returns a projection rejection when the root or tuple descriptor is
    /// malformed for this exact owner.
    pub fn tuple_arity(&self) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        self.with_tuple(|tuple| tuple.arity())
    }

    /// Lend one direct tuple element inside this exact owner borrow.
    ///
    /// Returns `Ok(None)` for every other term family. The child view cannot
    /// escape the higher-ranked callback.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed tuple storage or an index
    /// outside the tuple's exact arity.
    pub fn with_tuple_element<R>(
        &self,
        index: usize,
        read: impl for<'child> FnOnce(RegionSetTermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        self.with_tuple(|tuple| tuple.with_element(index, read))?
            .transpose()
    }

    /// Copy one tuple child into an unpublished slot under this exact read loan.
    ///
    /// The original published source qualifies the selected child's locus and
    /// backing before the output changes. No child word or source borrow is
    /// returned, and rejection leaves the output unchanged.
    ///
    /// # Errors
    /// Returns the original tuple, index or child qualification rejection.
    #[doc(hidden)]
    pub fn project_tuple_element_into(
        &self,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.with_tuple_element(index, |child| {
            child.with_published_source(|source| {
                match child
                    .word
                    .decode()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                {
                    DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::LocalPid { .. }
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil => {}
                    DecodedExecutionWord::NonValue => {
                        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                    }
                    DecodedExecutionWord::Direct(reference) => {
                        source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    }
                    DecodedExecutionWord::External(reference) => {
                        source
                            .validate_external(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    }
                }
                *output_slot = child.word;
                Ok(())
            })
        })?
        .transpose()
        .map(|selected| selected.is_some())
    }

    /// Hash a pair of atoms when its complete lexical work fits this slice.
    ///
    /// Returns the digest and the shared OTP stream's actual work charge.
    /// Other shapes and insufficient budgets return `None`.
    ///
    /// # Errors
    ///
    /// Returns the existing scoped tuple or atom projection rejection.
    pub fn try_exact_hash_atom_pair(
        &self,
        work_budget: usize,
    ) -> Result<Option<(u64, usize)>, RegionSetTermProjectionRejection> {
        let work_budget = work_budget.min(64);
        if work_budget == 0 || self.tuple_arity()? != Some(2) {
            return Ok(None);
        }
        let left = self.with_tuple_element(0, |child| child.atom_registry_index())?;
        let right = self.with_tuple_element(1, |child| child.atom_registry_index())?;
        let (Some(left), Some(right)) = (left.flatten(), right.flatten()) else {
            return Ok(None);
        };
        let left = crate::atom_registry::resolve(left)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let right = crate::atom_registry::resolve(right)
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(crate::execution_word::otp_internal_hash::otp_internal_hash_fixed_atom_tuple_with_budget(
            &[left.name(), right.name()],
            work_budget,
        ))
    }

    /// Hash a qualified immediate `ExecutionWord` (`Small`, `Atom`, `Nil`) with
    /// zero `RegionSetOwner` borrow. Non-immediate words return `Ok(None)`.
    #[doc(hidden)]
    #[inline]
    pub fn try_exact_hash_immediate_word(
        word: ExecutionWord,
    ) -> Result<Option<(u64, usize)>, RegionSetTermProjectionRejection> {
        use crate::execution_word::otp_internal_hash::{
            otp_atom_word, otp_ihash_mix64, otp_nil_word, otp_small_word,
        };
        match word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Small(val) => Ok(Some((otp_ihash_mix64(otp_small_word(val)), 1))),
            DecodedExecutionWord::Nil => Ok(Some((otp_ihash_mix64(otp_nil_word()), 1))),
            DecodedExecutionWord::Atom(index) => {
                if crate::atom_registry::resolve(index).is_none() {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                Ok(Some((otp_ihash_mix64(otp_atom_word(index)), 1)))
            }
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            _ => Ok(None),
        }
    }

    /// Hash a bounded non-map term on the stack without allocating a lexical
    /// workspace. Returns `Ok(None)` when the term contains a non-empty map or
    /// exceeds `work_budget`.
    #[doc(hidden)]
    pub fn try_exact_hash_bounded(
        &self,
        work_budget: usize,
    ) -> Result<Option<(u64, usize)>, RegionSetTermProjectionRejection> {
        use crate::execution_word::otp_internal_hash::{
            otp_atom_word, otp_ihash_mix64, otp_internal_hash_source_bounded, otp_nil_word,
            otp_small_word,
        };
        if work_budget == 0 {
            return Ok(None);
        }
        match self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Small(val) => Ok(Some((otp_ihash_mix64(otp_small_word(val)), 1))),
            DecodedExecutionWord::Nil => Ok(Some((otp_ihash_mix64(otp_nil_word()), 1))),
            DecodedExecutionWord::Atom(index) => {
                if crate::atom_registry::resolve(index).is_none() {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                Ok(Some((otp_ihash_mix64(otp_atom_word(index)), 1)))
            }
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            _ => otp_internal_hash_source_bounded(
                &self
                    .semantic_source()
                    .map_err(map_live_semantic_rejection)?,
                work_budget.min(64),
            )
            .map_err(map_live_semantic_rejection),
        }
    }

    /// Return the exact length of a proper list when its length is at most
    /// `limit`. Improper lists, non-lists, and longer lists return `Ok(None)`.
    #[doc(hidden)]
    pub fn proper_list_len_bounded(
        &self,
        limit: usize,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        match decoded {
            DecodedExecutionWord::Nil => Ok(Some(0)),
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            DecodedExecutionWord::Direct(r) if r.kind() == DirectKind::Cons => {
                if limit == 0 {
                    return Ok(None);
                }
                self.proper_list_len_in_source(limit)
            }
            DecodedExecutionWord::External(r) if r.kind() == ExternalKind::Cons => {
                if limit == 0 {
                    return Ok(None);
                }
                self.proper_list_len_in_source(limit)
            }
            _ => Ok(None),
        }
    }

    fn proper_list_len_in_source(
        &self,
        limit: usize,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        self.with_published_source(|source| {
            let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
            let mut count = 0_usize;
            let mut word = self.word;
            loop {
                match word.decode().map_err(|_| malformed())? {
                    DecodedExecutionWord::Nil => return Ok(Some(count)),
                    DecodedExecutionWord::Direct(reference)
                        if reference.kind() == DirectKind::Cons =>
                    {
                        if count == limit {
                            return Ok(None);
                        }
                        let (space, start, kind) = source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| malformed())?;
                        if kind != DirectKind::Cons {
                            return Err(malformed());
                        }
                        word = source
                            .word(space, start + 1)
                            .map_err(|_| malformed())?
                            .decode_execution()
                            .map_err(|_| malformed())?;
                        count += 1;
                    }
                    DecodedExecutionWord::External(reference)
                        if reference.kind() == ExternalKind::Cons =>
                    {
                        if count == limit {
                            return Ok(None);
                        }
                        let view = literal_area_object_view(
                            self.owner,
                            source,
                            reference,
                            ExternalKind::Cons,
                        )?
                        .ok_or_else(malformed)?;
                        if view.shape() != FragmentObjectShape::Cons || view.physical_words() != 2 {
                            return Err(malformed());
                        }
                        word = view
                            .public_value_at(1, RelocationWordLocation::Root(0))
                            .map_err(|_| malformed())?
                            .ok_or_else(malformed)?;
                        count += 1;
                    }
                    DecodedExecutionWord::NonValue => return Err(malformed()),
                    _ => return Ok(None),
                }
            }
        })
    }

    /// Test exact membership (`=:=`) across at most `limit` spine cells of a
    /// list, returning `Some((found, visited_cells))` when decided before
    /// hitting an improper tail or exceeding `limit`.
    #[doc(hidden)]
    pub fn exact_member_bounded(
        &self,
        elem: &RegionSetTermRef<'_>,
        limit: usize,
    ) -> Result<Option<(bool, usize)>, RegionSetTermProjectionRejection> {
        if !core::ptr::eq(self.owner, elem.owner) {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let elem_decoded = elem
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if matches!(
            (&decoded, &elem_decoded),
            (DecodedExecutionWord::NonValue, _) | (_, DecodedExecutionWord::NonValue)
        ) {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        }
        match decoded {
            DecodedExecutionWord::Nil => return Ok(Some((false, 0))),
            DecodedExecutionWord::Direct(r) if r.kind() == DirectKind::Cons => {}
            DecodedExecutionWord::External(r) if r.kind() == ExternalKind::Cons => {}
            _ => return Ok(None),
        }
        if limit == 0 {
            return Ok(None);
        }
        let elem_is_unique_immediate = matches!(
            elem_decoded,
            DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::LocalPid { .. }
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::EmptyTuple
        );
        self.with_published_source(|source| {
            let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
            let elem_ref = RegionSetTermRef {
                owner: self.owner,
                word: elem.word,
                source: Some(source),
                _thread_bound: PhantomData,
            };
            let mut count = 0_usize;
            let mut word = self.word;
            loop {
                let (head, tail) = match word.decode().map_err(|_| malformed())? {
                    DecodedExecutionWord::Nil => return Ok(Some((false, count))),
                    DecodedExecutionWord::Direct(reference)
                        if reference.kind() == DirectKind::Cons =>
                    {
                        if count == limit {
                            return Ok(None);
                        }
                        let (space, start, kind) = source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| malformed())?;
                        if kind != DirectKind::Cons {
                            return Err(malformed());
                        }
                        let head = source
                            .word(space, start)
                            .map_err(|_| malformed())?
                            .decode_execution()
                            .map_err(|_| malformed())?;
                        let tail = source
                            .word(space, start + 1)
                            .map_err(|_| malformed())?
                            .decode_execution()
                            .map_err(|_| malformed())?;
                        (head, tail)
                    }
                    DecodedExecutionWord::External(reference)
                        if reference.kind() == ExternalKind::Cons =>
                    {
                        if count == limit {
                            return Ok(None);
                        }
                        let view = literal_area_object_view(
                            self.owner,
                            source,
                            reference,
                            ExternalKind::Cons,
                        )?
                        .ok_or_else(malformed)?;
                        if view.shape() != FragmentObjectShape::Cons || view.physical_words() != 2 {
                            return Err(malformed());
                        }
                        let location = RelocationWordLocation::Root(0);
                        let head = view
                            .public_value_at(0, location)
                            .map_err(|_| malformed())?
                            .ok_or_else(malformed)?;
                        let tail = view
                            .public_value_at(1, location)
                            .map_err(|_| malformed())?
                            .ok_or_else(malformed)?;
                        (head, tail)
                    }
                    DecodedExecutionWord::NonValue => return Err(malformed()),
                    _ => return Ok(None),
                };
                count += 1;
                if head == elem.word {
                    return Ok(Some((true, count)));
                }
                if !elem_is_unique_immediate {
                    let head_decoded = head.decode().map_err(|_| malformed())?;
                    let head_is_unique_immediate = matches!(
                        head_decoded,
                        DecodedExecutionWord::Small(_)
                            | DecodedExecutionWord::LocalPid { .. }
                            | DecodedExecutionWord::Atom(_)
                            | DecodedExecutionWord::Nil
                            | DecodedExecutionWord::EmptyTuple
                    );
                    if !head_is_unique_immediate {
                        self.owner
                            .validate_decoded_owner_term_in_source(head_decoded, Some(source))
                            .map_err(|_| malformed())?;
                        let head_ref = RegionSetTermRef {
                            owner: self.owner,
                            word: head,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        };
                        if head_ref.equal_synchronous(&elem_ref, SemanticEquality::Exact)? {
                            return Ok(Some((true, count)));
                        }
                    }
                }
                word = tail;
            }
        })
    }

    /// Project a valid `phash2/2` or `phash/2` range `[1, 2^32]` when encoded
    /// as a small integer.
    #[doc(hidden)]
    pub fn portable_hash_range_u64(&self) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        match self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Small(val) if (1..=(1_i64 << 32)).contains(&val) => {
                Ok(Some(val as u64))
            }
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
            _ => Ok(None),
        }
    }

    /// Compute the exact OTP 32-bit portable hash synchronously when the term
    /// uses strictly fewer than 128 portable-hash work units (so zero
    /// continuation reductions apply) and contains no maps, funs, or native
    /// records.
    #[doc(hidden)]
    pub fn try_portable_hash_bounded(
        &self,
        algorithm: RegionSetPortableHashAlgorithm,
    ) -> Result<Option<u32>, RegionSetTermProjectionRejection> {
        const MAX_WORK: usize = 127;
        const MAX_STACK: usize = 32;

        #[derive(Clone, Copy)]
        enum BoundedTask {
            Word(ExecutionWord),
            DirectFields {
                space: DirectSpace,
                next_index: usize,
                end_index: usize,
            },
            End,
        }

        fn push_event(
            stream: &mut PortableHashStream,
            event: PortableHashEvent<'_>,
            work: &mut usize,
        ) -> Result<bool, RegionSetTermProjectionRejection> {
            if *work >= MAX_WORK {
                return Ok(false);
            }
            match stream.accept(event) {
                Ok(()) => {
                    *work += 1;
                    Ok(true)
                }
                Err(PortableHashEventRejection::NeedCapacity { required }) => {
                    if stream.try_reserve_events(required.max(8)).is_err() {
                        return Ok(false);
                    }
                    match stream.accept(event) {
                        Ok(()) => {
                            *work += 1;
                            Ok(true)
                        }
                        Err(_) => Ok(false),
                    }
                }
                Err(_) => Ok(false),
            }
        }

        let alg = match algorithm {
            RegionSetPortableHashAlgorithm::Hash2 => {
                if let Ok(core) = self.owner.live_header()
                    && core.validate_geometry().is_ok()
                    && let Some(hash) = direct_fast_ops::try_phash2_direct_in_core(core, self.word)
                {
                    return Ok(Some(hash));
                }
                PortableHashAlgorithm::Hash2
            }
            RegionSetPortableHashAlgorithm::Legacy => PortableHashAlgorithm::Legacy,
        };
        let mut stream = PortableHashStream::new(alg);
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        match decoded {
            DecodedExecutionWord::Small(value) => {
                let mut work = 0;
                if !push_event(&mut stream, PortableHashEvent::Integer(value), &mut work)? {
                    return Ok(None);
                }
                return Ok(stream.finish().ok());
            }
            DecodedExecutionWord::Nil => {
                let mut work = 0;
                if !push_event(&mut stream, PortableHashEvent::Nil, &mut work)? {
                    return Ok(None);
                }
                return Ok(stream.finish().ok());
            }
            DecodedExecutionWord::Atom(index) => {
                let atom = crate::atom_registry::resolve(index)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let mut work = 0;
                if !push_event(
                    &mut stream,
                    PortableHashEvent::Atom(atom.name().as_bytes()),
                    &mut work,
                )? {
                    return Ok(None);
                }
                return Ok(stream.finish().ok());
            }
            DecodedExecutionWord::NonValue => {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            }
            _ => {}
        }

        self.with_published_source(|source| {
            let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
            let mut stack = [BoundedTask::End; MAX_STACK];
            stack[0] = BoundedTask::Word(self.word);
            let mut sp = 1_usize;
            let mut work = 0_usize;

            while sp > 0 {
                sp -= 1;
                match stack[sp] {
                    BoundedTask::End => {
                        if !push_event(&mut stream, PortableHashEvent::End, &mut work)? {
                            return Ok(None);
                        }
                    }
                    BoundedTask::DirectFields {
                        space,
                        next_index,
                        end_index,
                    } => {
                        if work >= MAX_WORK {
                            return Ok(None);
                        }
                        work += 1;
                        let child = source
                            .word(space, next_index)
                            .map_err(|_| malformed())?
                            .decode_execution()
                            .map_err(|_| malformed())?;
                        let has_more = next_index + 1 < end_index;
                        let needed = 1 + usize::from(has_more);
                        if sp + needed > MAX_STACK {
                            return Ok(None);
                        }
                        if has_more {
                            stack[sp] = BoundedTask::DirectFields {
                                space,
                                next_index: next_index + 1,
                                end_index,
                            };
                            sp += 1;
                        }
                        stack[sp] = BoundedTask::Word(child);
                        sp += 1;
                    }
                    BoundedTask::Word(word) => match word.decode().map_err(|_| malformed())? {
                        DecodedExecutionWord::LocalPid { id, .. } => {
                            if !push_event(&mut stream, PortableHashEvent::Pid(id), &mut work)? {
                                return Ok(None);
                            }
                        }
                        DecodedExecutionWord::Small(value) => {
                            if !push_event(
                                &mut stream,
                                PortableHashEvent::Integer(value),
                                &mut work,
                            )? {
                                return Ok(None);
                            }
                        }
                        DecodedExecutionWord::Atom(index) => {
                            let atom =
                                crate::atom_registry::resolve(index).ok_or_else(malformed)?;
                            if !push_event(
                                &mut stream,
                                PortableHashEvent::Atom(atom.name().as_bytes()),
                                &mut work,
                            )? {
                                return Ok(None);
                            }
                        }
                        DecodedExecutionWord::Nil => {
                            if !push_event(&mut stream, PortableHashEvent::Nil, &mut work)? {
                                return Ok(None);
                            }
                        }
                        DecodedExecutionWord::EmptyTuple => {
                            if sp + 1 > MAX_STACK {
                                return Ok(None);
                            }
                            stack[sp] = BoundedTask::End;
                            sp += 1;
                            if !push_event(
                                &mut stream,
                                PortableHashEvent::BeginTuple { arity: 0 },
                                &mut work,
                            )? {
                                return Ok(None);
                            }
                        }
                        DecodedExecutionWord::NonValue => return Err(malformed()),
                        DecodedExecutionWord::Direct(reference) => {
                            let (space, start, kind) = source
                                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                                .map_err(|_| malformed())?;
                            match kind {
                                DirectKind::Cons => {
                                    if sp + 2 > MAX_STACK {
                                        return Ok(None);
                                    }
                                    stack[sp] = BoundedTask::End;
                                    stack[sp + 1] = BoundedTask::DirectFields {
                                        space,
                                        next_index: start,
                                        end_index: start + 2,
                                    };
                                    sp += 2;
                                    if !push_event(
                                        &mut stream,
                                        PortableHashEvent::BeginCons,
                                        &mut work,
                                    )? {
                                        return Ok(None);
                                    }
                                }
                                DirectKind::Boxed => {
                                    let header = LiveRegionSemanticSource::direct_header(
                                        source, space, start,
                                    )
                                    .map_err(|_| malformed())?;
                                    match header.kind() {
                                        ObjectKind::Ref => {
                                            let payload = source
                                                .direct_ref_payload(space, start, header)
                                                .map_err(|_| malformed())?;
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::Reference(payload.ids()[0]),
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                        }
                                        ObjectKind::BigInt => {
                                            let view = source
                                                .direct_bigint_view(space, start, header)
                                                .map_err(|_| malformed())?;
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::BeginBigInteger {
                                                    negative: view.is_negative(),
                                                    limb_count: view.limb_count(),
                                                },
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                            for limb in view.iter_limbs() {
                                                if !push_event(
                                                    &mut stream,
                                                    PortableHashEvent::BigIntegerLimb(limb),
                                                    &mut work,
                                                )? {
                                                    return Ok(None);
                                                }
                                            }
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::EndBigInteger,
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                        }
                                        ObjectKind::Float => {
                                            let bits = source
                                                .direct_float_bits(space, start, header)
                                                .map_err(|_| malformed())?;
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::Float(f64::from_bits(bits)),
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                        }
                                        ObjectKind::Tuple => {
                                            let arity = usize::try_from(header.payload_words())
                                                .map_err(|_| malformed())?;
                                            let needed = 1 + usize::from(arity != 0);
                                            if sp + needed > MAX_STACK {
                                                return Ok(None);
                                            }
                                            stack[sp] = BoundedTask::End;
                                            sp += 1;
                                            if arity != 0 {
                                                stack[sp] = BoundedTask::DirectFields {
                                                    space,
                                                    next_index: start + 1,
                                                    end_index: start + 1 + arity,
                                                };
                                                sp += 1;
                                            }
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::BeginTuple { arity },
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                        }
                                        ObjectKind::Binary | ObjectKind::BitBinary => {
                                            let semantic =
                                                LiveRegionSemanticSource::from_open_source(
                                                    self.owner, source, word,
                                                )
                                                .map_err(map_live_semantic_rejection)?;
                                            let SemanticValue::Scalar(SemanticScalar::Binary(
                                                binary,
                                            )) = semantic
                                                .root_value()
                                                .map_err(map_live_semantic_rejection)?
                                            else {
                                                return Err(malformed());
                                            };
                                            let bit_len = binary.bit_len();
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::BeginBitString { bit_len },
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                            let mut next_bit = 0_u64;
                                            while next_bit < bit_len {
                                                let Some((bits, width)) =
                                                    binary.chunk_bits(next_bit)
                                                else {
                                                    return Err(malformed());
                                                };
                                                if !push_event(
                                                    &mut stream,
                                                    PortableHashEvent::BitStringChunk {
                                                        bits,
                                                        width,
                                                    },
                                                    &mut work,
                                                )? {
                                                    return Ok(None);
                                                }
                                                next_bit = next_bit
                                                    .checked_add(u64::from(width))
                                                    .ok_or_else(malformed)?;
                                            }
                                            if !push_event(
                                                &mut stream,
                                                PortableHashEvent::EndBitString,
                                                &mut work,
                                            )? {
                                                return Ok(None);
                                            }
                                        }
                                        _ => return Ok(None),
                                    }
                                }
                            }
                        }
                        DecodedExecutionWord::External(reference) => {
                            let descriptor = LiveRegionSemanticSource::qualified_descriptor(
                                self.owner, source, reference,
                            )
                            .map_err(map_live_semantic_rejection)?;
                            match descriptor.kind {
                                DescriptorRecordKind::ResidentPid => {
                                    let ResidentDescriptorView::Pid(value) = self
                                        .owner
                                        .project_descriptor_in_source(descriptor, Some(source))
                                        .map_err(|_| malformed())?
                                    else {
                                        return Err(malformed());
                                    };
                                    if !push_event(
                                        &mut stream,
                                        PortableHashEvent::Pid(value.identity.id()),
                                        &mut work,
                                    )? {
                                        return Ok(None);
                                    }
                                }
                                DescriptorRecordKind::ResidentPort => {
                                    let ResidentDescriptorView::Port(value) = self
                                        .owner
                                        .project_descriptor_in_source(descriptor, Some(source))
                                        .map_err(|_| malformed())?
                                    else {
                                        return Err(malformed());
                                    };
                                    if !push_event(
                                        &mut stream,
                                        PortableHashEvent::Port(value.identity.id()),
                                        &mut work,
                                    )? {
                                        return Ok(None);
                                    }
                                }
                                DescriptorRecordKind::ResidentRef
                                | DescriptorRecordKind::ResidentMagicRef => {
                                    let id = match self
                                        .owner
                                        .project_descriptor_in_source(descriptor, Some(source))
                                        .map_err(|_| malformed())?
                                    {
                                        ResidentDescriptorView::Ref(value) => {
                                            value.identity.ids().first().copied().unwrap_or(0)
                                        }
                                        ResidentDescriptorView::MagicRef(value) => {
                                            value.identity.ids().first().copied().unwrap_or(0)
                                        }
                                        _ => return Err(malformed()),
                                    };
                                    if !push_event(
                                        &mut stream,
                                        PortableHashEvent::Reference(id),
                                        &mut work,
                                    )? {
                                        return Ok(None);
                                    }
                                }
                                _ => return Ok(None),
                            }
                        }
                    },
                }
            }
            Ok(stream.finish().ok())
        })
    }

    /// Lend the head and tail of one direct cons cell.
    ///
    /// Returns `Ok(None)` for every other term family. Both child views share
    /// this exact owner borrow and cannot escape the higher-ranked callback.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the cons root or either child word
    /// is malformed for this exact owner.
    pub fn with_cons<R>(
        &self,
        read: impl for<'child> FnOnce(RegionSetTermRef<'child>, RegionSetTermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        match decoded {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Cons => self
                .with_published_source(|source| {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if kind != DirectKind::Cons {
                        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                    }
                    let head = source
                        .word(space, start)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let tail = source
                        .word(space, start + 1)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    Ok(Some(read(
                        RegionSetTermRef {
                            owner: self.owner,
                            word: head,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        },
                        RegionSetTermRef {
                            owner: self.owner,
                            word: tail,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        },
                    )))
                }),
            DecodedExecutionWord::External(reference) if reference.kind() == ExternalKind::Cons => {
                self.with_published_source(|source| {
                    let malformed = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
                    let view = literal_area_object_view(
                        self.owner,
                        source,
                        reference,
                        ExternalKind::Cons,
                    )?
                    .ok_or_else(malformed)?;
                    if view.shape() != FragmentObjectShape::Cons || view.physical_words() != 2 {
                        return Err(malformed());
                    }
                    let location = RelocationWordLocation::Root(0);
                    let head = view
                        .public_value_at(0, location)
                        .map_err(|_| malformed())?
                        .ok_or_else(malformed)?;
                    let tail = view
                        .public_value_at(1, location)
                        .map_err(|_| malformed())?
                        .ok_or_else(malformed)?;
                    Ok(Some(read(
                        RegionSetTermRef {
                            owner: self.owner,
                            word: head,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        },
                        RegionSetTermRef {
                            owner: self.owner,
                            word: tail,
                            source: Some(source),
                            _thread_bound: PhantomData,
                        },
                    )))
                })
            }
            _ => Ok(None),
        }
    }

    /// Lend one list spine sequentially without exposing a resident word.
    ///
    /// Every element and an optional improper tail remain inside one
    /// higher-ranked callback invocation. The walk is iterative, retains the
    /// exact owner borrow, detects an actual repeated cons coordinate, and
    /// stops at `element_limit`. Returning `false` from the visitor stops
    /// before inspecting another spine cell.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when a traversed cons cell is malformed
    /// for the exact owner.
    pub fn visit_list(
        &self,
        element_limit: usize,
        mut visit: impl for<'child> FnMut(RegionSetListItem<'child>) -> bool,
    ) -> Result<RegionSetListVisit, RegionSetTermProjectionRejection> {
        const INLINE_VISITED_CAP: usize = 16;
        let mut word = self.word;
        let mut elements = 0usize;
        let mut inline_visited = [None; INLINE_VISITED_CAP];
        let mut inline_len = 0usize;
        let mut spilled_visited: Option<HashSet<_>> = None;
        let mut opened = None;

        loop {
            let decoded = word
                .decode()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            if decoded == DecodedExecutionWord::Nil {
                return Ok(RegionSetListVisit::Proper { elements });
            }
            let is_cons = matches!(
                decoded,
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Cons
            ) || matches!(
                decoded,
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Cons
            );
            if !is_cons {
                let tail = RegionSetTermRef {
                    owner: self.owner,
                    word,
                    source: self.source.or(opened.as_ref()),
                    _thread_bound: PhantomData,
                };
                if !visit(RegionSetListItem::ImproperTail(tail)) {
                    return Ok(RegionSetListVisit::Stopped { elements });
                }
                return Ok(RegionSetListVisit::Improper { elements });
            }
            if elements == element_limit {
                return Ok(RegionSetListVisit::Limit { elements });
            }
            let source = if let Some(source) = self.source {
                source
            } else {
                if opened.is_none() {
                    opened = Some(
                        LiveB5Source::open_region_set_detach(self.owner)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                    );
                }
                opened
                    .as_ref()
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            };
            let cell = RegionSetTermRef {
                owner: self.owner,
                word,
                source: Some(source),
                _thread_bound: PhantomData,
            };
            let (head, tail) = cell
                .cons_words()?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let identity = cell.walk_compound_identity(DirectKind::Cons)?;
            if let Some(visited) = spilled_visited.as_mut() {
                visited
                    .try_reserve(1)
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                if !visited.insert(identity) {
                    return Ok(RegionSetListVisit::Cycle { elements });
                }
            } else {
                if inline_visited[..inline_len].contains(&Some(identity)) {
                    return Ok(RegionSetListVisit::Cycle { elements });
                }
                if inline_len < INLINE_VISITED_CAP {
                    inline_visited[inline_len] = Some(identity);
                    inline_len += 1;
                } else {
                    let mut visited = HashSet::new();
                    visited
                        .try_reserve(INLINE_VISITED_CAP + 16)
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    for slot in inline_visited.into_iter().flatten() {
                        visited.insert(slot);
                    }
                    visited.insert(identity);
                    spilled_visited = Some(visited);
                }
            }
            elements += 1;
            if !visit(RegionSetListItem::Element(RegionSetTermRef {
                owner: self.owner,
                word: head,
                source: Some(source),
                _thread_bound: PhantomData,
            })) {
                return Ok(RegionSetListVisit::Stopped { elements });
            }
            word = tail;
        }
    }

    /// Walk caller-selected tuple and list edges with no semantic depth cap.
    ///
    /// The lower owner keeps every execution word and direct coordinate
    /// private. `visit` receives only higher-ranked lexical values and owned
    /// structural roles. The work stack and active-path set reserve before
    /// mutation. A repeated owner-validated compound coordinate reports
    /// [`RegionSetTermWalkVisit::Cycle`]; shared acyclic descendants remain
    /// valid after their first path leaves.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed owner storage, allocation
    /// failure, an invalid tuple ordinal, or a child directive that does not
    /// match the current value.
    pub fn walk_selected(
        &self,
        mut visit: impl for<'child> FnMut(RegionSetTermWalkEvent<'child>) -> RegionSetTermWalkControl,
    ) -> Result<RegionSetTermWalkVisit, RegionSetTermProjectionRejection> {
        let mut stack = Vec::new();
        stack
            .try_reserve(1)
            .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
        stack.push(RegionSetTermWalkFrame::Enter {
            word: self.word,
            edge: RegionSetTermWalkEdge::Root,
        });
        let mut active = HashSet::new();
        let mut entered = 0usize;

        while let Some(frame) = stack.pop() {
            match frame {
                RegionSetTermWalkFrame::Enter { word, edge } => {
                    entered = entered
                        .checked_add(1)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    let value = RegionSetTermRef {
                        owner: self.owner,
                        word,
                        source: None,
                        _thread_bound: PhantomData,
                    };
                    let control = visit(RegionSetTermWalkEvent::Enter { edge, value });
                    match control {
                        RegionSetTermWalkControl::Skip => {}
                        RegionSetTermWalkControl::Stop => {
                            return Ok(RegionSetTermWalkVisit::Stopped { entered });
                        }
                        RegionSetTermWalkControl::TupleElement { index } => {
                            let current = RegionSetTermRef {
                                owner: self.owner,
                                word,
                                source: None,
                                _thread_bound: PhantomData,
                            };
                            let child = current.tuple_element_word(index)?.ok_or(
                                RegionSetTermProjectionRejection::TraversalControlMismatch,
                            )?;
                            let identity = current.walk_compound_identity(DirectKind::Boxed)?;
                            active
                                .try_reserve(1)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            if !active.insert(identity) {
                                return Ok(RegionSetTermWalkVisit::Cycle { entered });
                            }
                            stack
                                .try_reserve(2)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            stack.push(RegionSetTermWalkFrame::Leave { edge, identity });
                            stack.push(RegionSetTermWalkFrame::Enter {
                                word: child,
                                edge: RegionSetTermWalkEdge::TupleElement { index },
                            });
                        }
                        RegionSetTermWalkControl::ListCell => {
                            let current = RegionSetTermRef {
                                owner: self.owner,
                                word,
                                source: None,
                                _thread_bound: PhantomData,
                            };
                            let (head, tail) = current.cons_words()?.ok_or(
                                RegionSetTermProjectionRejection::TraversalControlMismatch,
                            )?;
                            let identity = current.walk_compound_identity(DirectKind::Cons)?;
                            active
                                .try_reserve(1)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            if !active.insert(identity) {
                                return Ok(RegionSetTermWalkVisit::Cycle { entered });
                            }
                            stack
                                .try_reserve(3)
                                .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                            stack.push(RegionSetTermWalkFrame::Leave { edge, identity });
                            stack.push(RegionSetTermWalkFrame::Enter {
                                word: tail,
                                edge: RegionSetTermWalkEdge::ListTail,
                            });
                            stack.push(RegionSetTermWalkFrame::Enter {
                                word: head,
                                edge: RegionSetTermWalkEdge::ListHead,
                            });
                        }
                    }
                }
                RegionSetTermWalkFrame::Leave { edge, identity } => {
                    if !active.remove(&identity) {
                        return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                    }
                    match visit(RegionSetTermWalkEvent::Leave { edge }) {
                        RegionSetTermWalkControl::Skip => {}
                        RegionSetTermWalkControl::Stop => {
                            return Ok(RegionSetTermWalkVisit::Stopped { entered });
                        }
                        RegionSetTermWalkControl::TupleElement { .. }
                        | RegionSetTermWalkControl::ListCell => {
                            return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
                        }
                    }
                }
            }
        }
        Ok(RegionSetTermWalkVisit::Complete { entered })
    }

    fn walk_compound_identity(
        &self,
        expected: DirectKind,
    ) -> Result<RegionSetTermWalkIdentity, RegionSetTermProjectionRejection> {
        let decoded = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        self.with_published_source(|source| match decoded {
            DecodedExecutionWord::Direct(reference) => {
                if reference.kind() != expected {
                    return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
                }
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if kind != expected {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                Ok(RegionSetTermWalkIdentity::Direct(space, start))
            }
            DecodedExecutionWord::External(reference) => {
                let expected_external = match expected {
                    DirectKind::Boxed => ExternalKind::Boxed,
                    DirectKind::Cons => ExternalKind::Cons,
                };
                if reference.kind() != expected_external {
                    return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
                }
                let view =
                    literal_area_object_view(self.owner, source, reference, expected_external)?
                        .ok_or(RegionSetTermProjectionRejection::TraversalControlMismatch)?;
                let shape_matches = match expected {
                    DirectKind::Boxed => view.shape() == FragmentObjectShape::Tuple,
                    DirectKind::Cons => view.shape() == FragmentObjectShape::Cons,
                };
                if !shape_matches {
                    return Err(RegionSetTermProjectionRejection::TraversalControlMismatch);
                }
                Ok(RegionSetTermWalkIdentity::LiteralArea {
                    reference,
                    generation: view.generation(),
                })
            }
            _ => Err(RegionSetTermProjectionRejection::TraversalControlMismatch),
        })
    }

    pub(super) fn cons_words(
        &self,
    ) -> Result<Option<(ExecutionWord, ExecutionWord)>, RegionSetTermProjectionRejection> {
        self.with_published_source(|source| owner_read::cons_fields_in_core(source.core, self.word))
    }

    /// Lend one ordinary reference identity inside this exact owner borrow.
    ///
    /// Payload-bearing MagicRef and every other family return `Ok(None)`.
    /// The identity cannot escape the higher-ranked callback.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the external reference or its
    /// owner-joined descriptor is malformed.
    pub fn with_ordinary_ref<R>(
        &self,
        read: impl for<'identity> FnOnce(&'identity Ref) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        if let DecodedExecutionWord::Direct(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            && reference.kind() == DirectKind::Boxed
        {
            return self.with_published_source(|source| {
                let (space, start, _) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let header = LiveRegionSemanticSource::direct_header(source, space, start)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if header.kind() != ObjectKind::Ref {
                    return Ok(None);
                }
                let payload = source
                    .direct_ref_payload(space, start, header)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let identity = Ref::from_internal(source.core.vm.clone(), payload.ids());
                Ok(Some(read(&identity)))
            });
        }
        let mut read = Some(read);
        if let Some(result) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Ref {
                return Ok(None);
            }
            let identity = view
                .area()
                .clone_external_identity_for_term(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let B5ExternalIdentityHandoff::Ref(identity) = identity else {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            };
            let callback = read
                .take()
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(callback(&identity)))
        })? {
            return Ok(result);
        }
        let read = read.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(descriptor) = self.external_descriptor()? else {
            return Ok(None);
        };
        match descriptor {
            ResidentDescriptorView::Ref(descriptor) => Ok(Some(read(&descriptor.identity))),
            ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_)
            | ResidentDescriptorView::NativeRecord(_) => Ok(None),
        }
    }

    /// Return the 3-word identity of an internal ordinary reference, if this term is one.
    ///
    /// External references, magic references, and non-reference terms return `None`.
    #[must_use]
    pub fn internal_ref_words(&self) -> Option<[u32; 3]> {
        match self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Ref
                || view
                    .area()
                    .fragment_storage()
                    .external_identity_projection(view.root())
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .is_some()
            {
                return Ok(None);
            }
            let payload = view
                .area()
                .fragment_storage()
                .identity_projection(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(match payload {
                crate::vm_identity::ValidatedLocalIdentityPayload::Reference { words, len: 3 } => {
                    Some([words[0], words[1], words[2]])
                }
                _ => None,
            })
        }) {
            Ok(Some(words)) => return words,
            Ok(None) => {}
            Err(_) => return None,
        }
        let descriptor = self.external_descriptor().ok()??;
        match descriptor {
            ResidentDescriptorView::Ref(descriptor) if descriptor.identity.is_internal() => {
                Some(descriptor.identity.words())
            }
            _ => None,
        }
    }

    /// Visit every internal ordinary reference in this retained term graph.
    ///
    /// Direct private HAMT links and immutable literal-area map links are
    /// followed through their checked typed allocation views. The callback
    /// receives only local three-word reference identities; external and
    /// payload-bearing MagicRef values are excluded.
    ///
    /// # Errors
    ///
    /// Returns OwnerStorageMalformed for a stale source, invalid typed link,
    /// malformed public field, or unsupported owner record.
    #[doc(hidden)]
    pub fn visit_internal_refs(
        &self,
        mut visit: impl FnMut([u32; 3]),
    ) -> Result<(), RegionSetTermProjectionRejection> {
        self.with_published_source(|source| {
            visit_internal_refs_in_source(self.owner, source, self.word, &mut visit)
        })
    }

    /// Lend one payload-bearing reference shell inside this exact owner borrow.
    ///
    /// Ordinary references and every non-reference family return `Ok(None)`.
    /// Neither the identity nor its opaque payload can escape the
    /// higher-ranked callback.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the external reference or its
    /// owner-joined descriptor is malformed.
    pub fn with_magic_ref<R>(
        &self,
        read: impl for<'reference> FnOnce(&'reference Ref, &'reference MagicPayload) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let mut read = Some(read);
        if let Some(result) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::MagicRef {
                return Ok(None);
            }
            let projection = view
                .area()
                .joined_magic_projection(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let callback = read
                .take()
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(callback(projection.identity, projection.payload)))
        })? {
            return Ok(result);
        }
        let read = read.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(descriptor) = self.external_descriptor()? else {
            return Ok(None);
        };
        match descriptor {
            ResidentDescriptorView::MagicRef(descriptor) => {
                Ok(Some(read(&descriptor.identity, &descriptor.payload)))
            }
            ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_)
            | ResidentDescriptorView::NativeRecord(_) => Ok(None),
        }
    }

    /// Lend one canonical PID identity inside this exact owner borrow.
    ///
    /// Ports, references (including aliases), and every non-PID family return
    /// `Ok(None)` without invoking `read`. The identity cannot escape the
    /// higher-ranked callback.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection before invoking `read` when the external
    /// descriptor or its owner-joined storage is malformed.
    pub fn with_pid<R>(
        &self,
        read: impl for<'identity> FnOnce(&'identity Pid) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        if let DecodedExecutionWord::LocalPid { id, serial } = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            let vm = match self.source {
                Some(source) => source.core.vm.clone(),
                None => {
                    let core = self
                        .owner
                        .live_header()
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    core.validate_geometry()
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    core.vm.clone()
                }
            };
            let identity = Pid::from_internal(vm, id, serial);
            return Ok(Some(read(&identity)));
        }
        let mut read = Some(read);
        if let Some(result) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Pid {
                return Ok(None);
            }
            let identity = view
                .area()
                .clone_external_identity_for_term(view.root())
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            let B5ExternalIdentityHandoff::Pid(identity) = identity else {
                return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
            };
            let callback = read
                .take()
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            Ok(Some(callback(&identity)))
        })? {
            return Ok(result);
        }
        let read = read.ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(descriptor) = self.external_descriptor()? else {
            return Ok(None);
        };
        match descriptor {
            ResidentDescriptorView::Pid(descriptor) => Ok(Some(read(&descriptor.identity))),
            ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_)
            | ResidentDescriptorView::NativeRecord(_) => Ok(None),
        }
    }

    pub(super) fn external_descriptor(
        &self,
    ) -> Result<Option<ResidentDescriptorView<'_>>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        let opened;
        let source = match self.source {
            Some(source) => source,
            None => {
                // Standalone views retain their original complete-source
                // opening and its refusal precedence.
                opened = LiveB5Source::open(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                &opened
            }
        };
        source
            .validate_external(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let one_based_slot = NonZeroU32::new(reference.owner_slot())
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let qualified = self
            .owner
            .descriptor_reference_in_source(one_based_slot, Some(source))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        self.owner
            .project_descriptor_in_source(qualified, Some(source))
            .map(Some)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)
    }

    /// The descriptor of an external PID or Port word, or `None` for every
    /// other value. Other descriptor kinds (hash-array maps, funs) have no
    /// plain projection and take no part in local identity comparison.
    fn global_export_identity(
        &self,
    ) -> Result<Option<(u32, u32, u32)>, RegionSetTermProjectionRejection> {
        let invalid = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        let DecodedExecutionWord::External(reference) =
            self.word.decode().map_err(|_| invalid())?
        else {
            return Ok(None);
        };
        if let Some(identity) = self.with_literal_area_object(|view| {
            if view.shape() != FragmentObjectShape::Fun {
                return Ok(None);
            }
            let fun = view
                .area()
                .fragment_storage()
                .fun_projection(view.root())
                .map_err(|_| invalid())?;
            Ok((fun.carrier == FunCarrier::GlobalExport).then_some((
                fun.module.index(),
                fun.function.index(),
                fun.arity,
            )))
        })? {
            return Ok(identity);
        }
        let opened;
        let source = match self.source {
            Some(source) => source,
            None => {
                opened = LiveB5Source::open(self.owner).map_err(|_| invalid())?;
                &opened
            }
        };
        source
            .with_validated_external(
                reference,
                RelocationWordLocation::Root(0),
                |_, plan, record| {
                    if plan.kind == DescriptorRecordKind::ResidentFun {
                        let fun = record.fun();
                        fun.validate_marker(source.marker())
                            .map_err(|_| invalid())?;
                        return Ok((fun.carrier == FunCarrier::GlobalExport).then_some((
                            fun.module.index(),
                            fun.function.index(),
                            fun.arity,
                        )));
                    }
                    Ok(None)
                },
            )
            .map_err(|_| invalid())?
    }

    fn external_identity_descriptor(
        &self,
    ) -> Result<Option<ResidentDescriptorView<'_>>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        let opened;
        let source = match self.source {
            Some(source) => source,
            None => {
                opened = LiveB5Source::open(self.owner)
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                &opened
            }
        };
        source
            .validate_external(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let one_based_slot = NonZeroU32::new(reference.owner_slot())
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let qualified = self
            .owner
            .descriptor_reference_in_source(one_based_slot, Some(source))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if !matches!(
            qualified.kind,
            DescriptorRecordKind::ResidentPid | DescriptorRecordKind::ResidentPort
        ) {
            return Ok(None);
        }
        self.owner
            .project_descriptor_in_source(qualified, Some(source))
            .map(Some)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)
    }

    pub(super) fn tuple_element_word(
        &self,
        index: usize,
    ) -> Result<Option<ExecutionWord>, RegionSetTermProjectionRejection> {
        self.with_tuple_element(index, |child| child.word)
    }

    pub(super) fn detached_message_role(
        &self,
    ) -> Result<RegionSetDetachedMessageRolePlan, RegionSetTermProjectionRejection> {
        match self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            DecodedExecutionWord::Small(value) => Ok(RegionSetDetachedMessageRolePlan::Inline(
                DetachedInlineTerm::Small(value),
            )),
            DecodedExecutionWord::Atom(index) => {
                let atom = crate::atom_registry::resolve(index)
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                    .atom_index()
                    .clone();
                Ok(RegionSetDetachedMessageRolePlan::Inline(
                    DetachedInlineTerm::Atom(atom),
                ))
            }
            DecodedExecutionWord::EmptyTuple => Ok(RegionSetDetachedMessageRolePlan::Inline(
                DetachedInlineTerm::EmptyTuple,
            )),
            DecodedExecutionWord::Nil => Ok(RegionSetDetachedMessageRolePlan::Inline(
                DetachedInlineTerm::Nil,
            )),
            DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Direct(_)
            | DecodedExecutionWord::External(_) => {
                Ok(RegionSetDetachedMessageRolePlan::Compound(self.word))
            }
            DecodedExecutionWord::NonValue => {
                Err(RegionSetTermProjectionRejection::OwnerStorageMalformed)
            }
        }
    }

    /// Observe exact binary-key collision facts from this original map.
    ///
    /// Roots report recomputed
    /// semantic hashes and exact equality of the actual borrowed keys. No key,
    /// backing owner, or source coordinate leaves this read.
    ///
    /// `candidate_limit` bounds the complete map scan before inspecting
    /// candidates.
    ///
    /// # Errors
    /// Returns a lookup limit or the ordinary source projection rejection.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the diagnostic returns only paired scalar hash and equality facts"
    )]
    pub fn snapshot_binary_map_key_pair(
        &self,
        left: &[u8],
        right: &[u8],
        candidate_limit: usize,
    ) -> Result<Option<([Option<u64>; 2], [u64; 2], bool)>, RegionSetMapLookupRejection> {
        let socket = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(map_live_semantic_rejection)?,
        };
        let SemanticValue::Object(map) =
            socket.root_value().map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = socket
            .object_header(map)
            .map_err(map_live_semantic_rejection)?
        else {
            return Ok(None);
        };
        let find = |bytes: &[u8]| -> Result<
            Option<(Option<u64>, SemanticBinary<'_>)>,
            RegionSetMapLookupRejection,
        > {
            let key = LexicalMapKey::Binary(bytes);
            let matched = |value| match value {
                SemanticValue::Scalar(SemanticScalar::Binary(binary))
                    if key.matches(&SemanticValue::Scalar(SemanticScalar::Binary(binary))) =>
                {
                    Some(binary)
                }
                _ => None,
            };
            if pair_count > candidate_limit {
                return Err(RegionSetMapLookupRejection::Limit {
                    pair_count,
                    limit: candidate_limit,
                });
            }
            let mut selected = None;
            socket
                .visit_map_pairs(map, pair_count, &mut |_index, value, _| {
                    if let Some(binary) = matched(value) {
                        selected = Some((None, binary));
                        return Ok(false);
                    }
                    Ok(true)
                })
                .map_err(map_live_semantic_rejection)?;
            Ok(selected)
        };
        let Some((left_stored, left)) = find(left)? else {
            return Ok(None);
        };
        let Some((right_stored, right)) = find(right)? else {
            return Ok(None);
        };
        let left = SemanticScalar::Binary(left);
        let right = SemanticScalar::Binary(right);
        let hashes = [
            otp_internal_hash_scalar(&left).map_err(map_live_semantic_rejection)?,
            otp_internal_hash_scalar(&right).map_err(map_live_semantic_rejection)?,
        ];
        Ok(Some((
            [left_stored, right_stored],
            hashes,
            scalar_equal_with(&left, &right, SemanticEquality::Exact),
        )))
    }

    fn with_published_source<R>(
        &self,
        read: impl FnOnce(&LiveB5Source<'_>) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        if let Some(source) = self.source {
            read(source)
        } else {
            let source = LiveB5Source::open_region_set_detach(self.owner)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
            read(&source)
        }
    }

    fn with_literal_area_object<R>(
        &self,
        read: impl for<'source> FnOnce(
            LiteralAreaObjectView<'source>,
        ) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let DecodedExecutionWord::External(reference) = self
            .word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(None);
        };
        self.with_published_source(|source| {
            let Some(view) =
                literal_area_object_view(self.owner, source, reference, reference.kind())?
            else {
                return Ok(None);
            };
            read(view).map(Some)
        })
    }

    fn direct_tuple_in_source(
        &self,
        source: &LiveB5Source<'_>,
        reference: DirectReference,
    ) -> Result<Option<(DirectSpace, usize, usize)>, RegionSetTermProjectionRejection> {
        // The caller decodes this same immutable view before lending its source.
        // Exact owner coordinates and the current header remain qualified below.
        if reference.kind() != DirectKind::Boxed {
            return Ok(None);
        }
        let (space, start, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if kind != DirectKind::Boxed {
            return Ok(None);
        }
        let header = match source
            .word(space, start)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_control()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple => header,
            _ => return Ok(None),
        };
        let arity = usize::try_from(header.payload_words())
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        Ok(Some((space, start, arity)))
    }
}

impl RegionSetTupleRef<'_> {
    /// Arity proven by this exact tuple coordinate.
    #[must_use]
    pub const fn arity(&self) -> usize {
        self.arity
    }

    /// Lend one tuple child through the same immutable source.
    ///
    /// # Errors
    /// Returns a projection rejection when the index is outside this tuple or
    /// its checked storage is malformed.
    pub fn with_element<R>(
        &self,
        index: usize,
        read: impl for<'child> FnOnce(RegionSetTermRef<'child>) -> R,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        if index >= self.arity {
            return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                index,
                arity: self.arity,
            });
        }
        let coordinate = self
            .coordinate
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = self
            .source
            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let word = match coordinate {
            RegionSetTupleCoordinate::Direct(space, start) => source
                .word(space, start + 1 + index)
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .decode_execution()
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
            RegionSetTupleCoordinate::LiteralArea {
                reference,
                generation,
            } => {
                let view =
                    literal_area_object_view(self.owner, source, reference, ExternalKind::Boxed)?
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                if view.generation() != generation
                    || view.shape() != FragmentObjectShape::Tuple
                    || self.arity.checked_add(1) != Some(view.physical_words())
                {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                view.public_value_at(
                    index
                        .checked_add(1)
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                    RelocationWordLocation::Root(0),
                )
                .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            }
        };
        Ok(read(RegionSetTermRef {
            owner: self.owner,
            word,
            source: Some(source),
            _thread_bound: PhantomData,
        }))
    }
}

#[cfg(test)]
mod binary_window_tests {
    use super::*;
    use crate::{ModuleLiteralInput, VmIdentityRuntimeOwner, atom_registry};

    #[test]
    fn literal_area_binary_window_reads_inline_and_leased_subranges() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (domain_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let mut cases = vec![Vec::new(), b"id".to_vec(), b"active".to_vec()];
        for len in (9..=64).chain([65, 128]) {
            cases.push((0..len).map(|index| index as u8).collect());
        }
        let literals = cases
            .iter()
            .cloned()
            .map(erly_etf::Term::Binary)
            .collect::<Vec<_>>();
        let inputs = literals
            .iter()
            .map(ModuleLiteralInput::etf)
            .collect::<Vec<_>>();
        let cohort = lease
            .activate_module_literal_image(
                &inputs,
                crate::ModuleLiteralActivationIdentity::new(
                    core::num::NonZeroU64::new(1).unwrap(),
                    core::num::NonZeroU64::new(1).unwrap(),
                ),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        cohort.enable_literal_area_admission_for_test();
        let selections = cohort
            .roles()
            .iter()
            .map(|role| cohort.select_role(role).unwrap())
            .collect();
        let batch = crate::ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            selections, &lease,
        )
        .unwrap();
        let mut owner = RegionSetOwner::build_empty(&lease).unwrap();
        let commit = owner
            .install_prepared_same_vm_module_literal_batch(
                &lease,
                Box::new([]),
                batch,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        {
            let source = LiveB5Source::open(&owner).unwrap();
            for (root, expected) in commit.exported_roots.iter().zip(&cases) {
                let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                    panic!("binary retains its literal area");
                };
                let view =
                    literal_area_object_view(&owner, &source, reference, ExternalKind::Boxed)
                        .unwrap()
                        .unwrap();
                let projection = view.area().joined_binary_projection(view.root()).unwrap();
                assert_eq!(
                    matches!(projection, JoinedFragmentBinaryProjection::Inline { .. }),
                    expected.len() <= 64,
                );
                assert_eq!(
                    copy_literal_area_bitstring(&view).unwrap(),
                    Some(expected.clone())
                );
                assert_eq!(
                    with_literal_area_binary_window(&view, 0, None, |bytes| bytes.to_vec())
                        .unwrap(),
                    Some(expected.clone()),
                );
                for (start, len) in [
                    (0, expected.len()),
                    (expected.len() / 2, expected.len() - expected.len() / 2),
                    (expected.len(), 0),
                    (0, 0),
                ] {
                    assert_eq!(
                        with_literal_area_binary_window(&view, start, Some(len), |bytes| {
                            if let JoinedFragmentBinaryProjection::Leased {
                                owner, bit_start, ..
                            } = &projection
                            {
                                let base = usize::try_from(bit_start / 8).unwrap();
                                assert_eq!(
                                    bytes.as_ptr(),
                                    owner.accessible_bytes()[base + start..].as_ptr()
                                );
                            }
                            bytes.to_vec()
                        })
                        .unwrap(),
                        Some(expected[start..start + len].to_vec()),
                    );
                    let (result, attempts) =
                        crate::with_binary_window_normalization_allocation_failure(|| {
                            with_literal_area_binary_window(&view, start, Some(len), |bytes| {
                                assert!(bytes.is_empty())
                            })
                        });
                    if len == 0 {
                        // Empty normalization needs no allocation and still invokes its callback.
                        assert_eq!(result, Ok(Some(())));
                        assert_eq!(attempts, 0);
                    } else {
                        assert_eq!(result, Err(RegionSetTermProjectionRejection::Allocation));
                        assert_eq!(attempts, 1);
                    }
                }
                for (start, len) in [(expected.len(), 1), (usize::MAX, 1)] {
                    assert_eq!(
                        with_literal_area_binary_window(&view, start, Some(len), |_| panic!(
                            "invalid read"
                        ))
                        .unwrap(),
                        None,
                    );
                }
            }
        }
        owner.close();
        domain_owner.begin_close();
    }
}
