//! Qualified resident selections for message measurement and cursor copying.

use super::*;
use crate::execution_word::region_set::storage::detach::RegionSetResidentFields;

#[derive(Clone, Copy)]
enum MessageAction {
    Unchanged(ExecutionWord),
    Direct,
    Map(DirectMapAllocationKind),
    Cold(DescriptorRecordKind),
    Binary(ValidatedBinaryWindow),
    Literal,
}

#[derive(Clone, Copy)]
pub(super) struct MessageNode {
    fields: Option<RegionSetResidentFields>,
    action: MessageAction,
    direct_words: usize,
    cold_slots: usize,
    allocation_words: usize,
    source_work: usize,
    prices_send: bool,
}

impl MessageNode {
    fn unchanged(word: ExecutionWord) -> Self {
        Self {
            fields: None,
            action: MessageAction::Unchanged(word),
            direct_words: 0,
            cold_slots: 0,
            allocation_words: 0,
            source_work: 1,
            prices_send: true,
        }
    }

    fn field_count(self) -> usize {
        self.fields.map_or(0, |fields| fields.field_count)
    }
}

fn rejected(error: RegionSetFragmentDetachRejection) -> RegionSetTermBuildRejection {
    match error {
        RegionSetFragmentDetachRejection::AllocationFailure => {
            RegionSetTermBuildRejection::Allocation
        }
        RegionSetFragmentDetachRejection::Capacity => RegionSetTermBuildRejection::Capacity,
        RegionSetFragmentDetachRejection::TermDomain(error) => {
            RegionSetTermBuildRejection::TermDomain(error)
        }
        _ => RegionSetTermBuildRejection::InvalidBuiltTerm,
    }
}

fn map_extent(kind: DirectMapAllocationKind) -> (usize, usize, usize, FragmentObjectShape) {
    match kind {
        DirectMapAllocationKind::FlatMap { pair_count } => (
            pair_count + 3,
            pair_count + 3,
            pair_count + 1,
            FragmentObjectShape::FlatMap,
        ),
        DirectMapAllocationKind::HamtHead { bitmap, .. } => (
            3 + bitmap.count_ones() as usize,
            2 + bitmap.count_ones() as usize,
            bitmap.count_ones() as usize,
            FragmentObjectShape::HamtMap,
        ),
        DirectMapAllocationKind::Bitmap { bitmap } => (
            2 + bitmap.count_ones() as usize,
            1 + bitmap.count_ones() as usize,
            bitmap.count_ones() as usize,
            FragmentObjectShape::HamtMap,
        ),
        DirectMapAllocationKind::Leaf => (2, 2, 2, FragmentObjectShape::Cons),
        DirectMapAllocationKind::Collision { entry_count } => (
            1 + entry_count,
            1 + entry_count,
            entry_count,
            FragmentObjectShape::Tuple,
        ),
    }
}

// This describes the exact selected source allocation. It retains no source
// borrow and grants no publication or read authority beyond the current loan.
fn describe_message_node(
    source: &LiveB5Source<'_>,
    selection: RegionSetDetachSelection,
    same_owner: bool,
    payload: bool,
) -> Result<Option<MessageNode>, RegionSetTermBuildRejection> {
    let bad = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let location = RelocationWordLocation::Root(0);
    let coordinate = RegionSetDetachSource::Resident(source)
        .coordinate(selection, location)
        .map_err(rejected)?;
    let Some(coordinate) = coordinate else {
        return selection
            .resident_word()
            .map(MessageNode::unchanged)
            .map(Some)
            .map_err(rejected);
    };
    let mut fields = RegionSetResidentFields {
        selection,
        coordinate,
        shape: FragmentObjectShape::Tuple,
        field_count: 0,
    };
    let mut node = MessageNode {
        fields: None,
        action: MessageAction::Direct,
        direct_words: 0,
        cold_slots: 0,
        allocation_words: 0,
        source_work: 1,
        prices_send: true,
    };
    if let RegionSetDetachSelection::PrivateMap(link) = selection {
        let kind = match link {
            DirectMapAllocationLink::Process { kind, .. } => kind,
            DirectMapAllocationLink::LiteralArea {
                reference, kind, ..
            } => {
                if !same_owner {
                    return Ok(None);
                }
                // OTP copy.c tests literal membership before decoding boxed
                // headers, including private HAMT nodes and collision leaves.
                if payload {
                    let word = ExecutionWord::external(
                        reference.kind(),
                        reference.owner_slot(),
                        reference.word_offset(),
                    )
                    .map_err(|_| bad())?;
                    return Ok(Some(MessageNode::unchanged(word)));
                }
                kind
            }
        };
        let plan = detach_private_map_plan(source, link).map_err(rejected)?;
        let (physical, semantic, count, shape) = map_extent(kind);
        if physical != plan.fragment_span || count != plan.field_count || shape != plan.shape {
            return Err(bad());
        }
        fields.shape = shape;
        fields.field_count = count;
        node.action = MessageAction::Map(kind);
        node.direct_words = physical;
        node.allocation_words = semantic;
        node.source_work = physical
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        node.fields = Some(fields);
        return Ok(Some(node));
    }
    let word = selection.resident_word().map_err(rejected)?;
    match coordinate {
        RegionSetDetachCoordinate::LocalPid { .. } => {
            return Ok(Some(MessageNode::unchanged(word)));
        }
        RegionSetDetachCoordinate::Direct { space, index } => {
            let plan = match detach_direct_plan(source, space, index) {
                Ok(plan) => plan,
                Err(RegionSetFragmentDetachRejection::UnsupportedFamily(_)) => return Ok(None),
                Err(error) => return Err(rejected(error)),
            };
            let end = index
                .checked_add(plan.source_span)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let live_len = match space {
                DirectSpace::Young => source.descriptor.young_len,
                DirectSpace::Old => source.descriptor.old_len,
            };
            if end > live_len {
                return Err(bad());
            }
            fields.shape = plan.shape;
            fields.field_count = plan.field_count;
            node.source_work = plan
                .source_span
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if let Some(map) = DirectMapAllocationView::at(source, space, index)
                .map_err(map_term_build_relocation_rejection)?
            {
                let kind = map.kind();
                if map.is_private() {
                    return Err(bad());
                }
                if matches!(kind, DirectMapAllocationKind::FlatMap { pair_count } if pair_count > 32)
                {
                    return Ok(None);
                }
                let (physical, semantic, count, shape) = map_extent(kind);
                if physical != plan.source_span || count != plan.field_count || shape != plan.shape
                {
                    return Err(bad());
                }
                node.action = MessageAction::Map(kind);
                node.direct_words = physical;
                node.allocation_words = semantic;
            } else if let Some(window) = plan.binary_window {
                node.action = MessageAction::Binary(window);
                if window.lease.is_some() {
                    node.direct_words = 6;
                    node.cold_slots = 1;
                    node.allocation_words = ERL_REFC_BITS_WORDS;
                } else {
                    let words = usize::try_from(window.bit_len.div_ceil(64))
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    node.direct_words = words
                        .checked_add(3)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    node.allocation_words = words
                        .checked_add(2)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
            } else {
                node.direct_words =
                    if fields.shape == FragmentObjectShape::Tuple && fields.field_count == 0 {
                        0
                    } else {
                        plan.source_span
                    };
                node.allocation_words = if fields.shape == FragmentObjectShape::Ref {
                    let header = LiveRegionSemanticSource::direct_header(source, space, index)
                        .map_err(|_| bad())?;
                    source
                        .direct_ref_payload(space, index, header)
                        .map_err(map_term_build_relocation_rejection)?
                        .semantic_words()
                } else if fields.shape == FragmentObjectShape::BigInt {
                    let header = LiveRegionSemanticSource::direct_header(source, space, index)
                        .map_err(|_| bad())?;
                    source
                        .direct_bigint_view(space, index, header)
                        .map_err(map_term_build_relocation_rejection)?
                        .semantic_words()
                } else {
                    node.direct_words
                };
            }
        }
        RegionSetDetachCoordinate::Descriptor {
            slot_index,
            slot_generation,
            ..
        } => {
            let (slot, plan, record) = source.record_pointer(slot_index).map_err(|_| bad())?;
            if slot.generation != slot_generation {
                return Err(bad());
            }
            if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
                if !same_owner {
                    return Ok(None);
                }
                if payload {
                    return Ok(Some(MessageNode::unchanged(word)));
                }
                let DecodedExecutionWord::External(reference) = word.decode().map_err(|_| bad())?
                else {
                    return Err(bad());
                };
                if matches!(LiteralAreaMapAllocationView::public_root_kind(source, reference, location)
                    .map_err(map_term_build_relocation_rejection)?, Some(DirectMapAllocationKind::FlatMap { pair_count }) if pair_count > 32)
                {
                    return Ok(None);
                }
                return describe_literal_message_node(source, word, fields).map(Some);
            }
            let ordinary = record
                .ordinary_heap_words()
                .map_err(map_term_build_relocation_rejection)?;
            if same_owner
                && ordinary == 0
                && matches!(
                    plan.kind,
                    DescriptorRecordKind::ResidentPid | DescriptorRecordKind::ResidentPort
                )
            {
                return Ok(Some(MessageNode::unchanged(word)));
            }
            if same_owner
                && payload
                && plan.kind == DescriptorRecordKind::ResidentFun
                && record.fun().carrier == FunCarrier::GlobalExport
            {
                return Ok(Some(MessageNode::unchanged(word)));
            }
            if matches!(
                plan.kind,
                DescriptorRecordKind::Vacant | DescriptorRecordKind::ResidentBinaryLease
            ) {
                return Ok(None);
            }
            let descriptor = if plan.kind == DescriptorRecordKind::ResidentMatchContext {
                RegionSetDetachDescriptorPlan {
                    shape: FragmentObjectShape::Binary,
                    fragment_span: ERL_SUB_BITS_WORDS,
                    manifest: None,
                    field_count: 1,
                }
            } else {
                let DecodedExecutionWord::External(reference) = word.decode().map_err(|_| bad())?
                else {
                    return Err(bad());
                };
                detach_descriptor_plan(
                    source,
                    reference,
                    location,
                    slot_index,
                    slot_generation,
                    &mut 0,
                )
                .map_err(rejected)?
            };
            fields.shape = descriptor.shape;
            fields.field_count = descriptor.field_count;
            node.action = MessageAction::Cold(plan.kind);
            node.cold_slots = 1;
            node.allocation_words = if plan.kind == DescriptorRecordKind::ResidentFun && !payload {
                record
                    .fun()
                    .carrier
                    .literal_copy()
                    .heap_words(fields.field_count)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?
            } else {
                ordinary
            };
            node.prices_send = plan.kind != DescriptorRecordKind::ResidentMatchContext;
            if matches!(
                plan.kind,
                DescriptorRecordKind::ResidentFun | DescriptorRecordKind::ResidentNativeRecord
            ) {
                node.source_work = fields
                    .field_count
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
            }
        }
        RegionSetDetachCoordinate::Fragment { .. } | RegionSetDetachCoordinate::OriginalMap(_) => {
            return Err(bad());
        }
    }
    node.fields = Some(fields);
    Ok(Some(node))
}

fn describe_literal_message_node(
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
    mut fields: RegionSetResidentFields,
) -> Result<MessageNode, RegionSetTermBuildRejection> {
    let bad = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let DecodedExecutionWord::External(reference) = word.decode().map_err(|_| bad())? else {
        return Err(bad());
    };
    let location = RelocationWordLocation::Root(0);
    let view = LiteralAreaObjectView::at(source, reference, location)
        .map_err(map_term_build_relocation_rejection)?;
    let area = view.area();
    let root = view.root();
    let owner = area.select_internal_root(root).ok_or_else(bad)?;
    let (backing, projected) = owner.projection().map_err(|_| bad())?;
    if projected != root {
        return Err(bad());
    }
    fields.shape = view.shape();
    let mut node = MessageNode {
        fields: None,
        action: MessageAction::Literal,
        direct_words: 0,
        cold_slots: 0,
        allocation_words: 0,
        source_work: 1,
        prices_send: true,
    };
    match view.shape() {
        FragmentObjectShape::Cons | FragmentObjectShape::Tuple => {
            fields.field_count =
                view.physical_words() - usize::from(view.shape() == FragmentObjectShape::Tuple);
            node.direct_words =
                if view.shape() == FragmentObjectShape::Tuple && fields.field_count == 0 {
                    0
                } else {
                    view.physical_words()
                };
            node.allocation_words = node.direct_words;
            node.source_work = node
                .direct_words
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
            let kind = LiteralAreaMapAllocationView::public_root_kind(source, reference, location)
                .map_err(map_term_build_relocation_rejection)?
                .ok_or_else(bad)?;
            let map = LiteralAreaMapAllocationView::at(source, reference, kind, location)
                .map_err(map_term_build_relocation_rejection)?;
            let (physical, semantic, count, shape) = map_extent(kind);
            if physical != map.physical_words() || shape != fields.shape {
                return Err(bad());
            }
            node.action = MessageAction::Map(kind);
            node.direct_words = physical;
            node.allocation_words = semantic;
            fields.field_count = count;
        }
        FragmentObjectShape::Float => {
            node.direct_words = FLOAT_HEAP_WORDS;
            node.allocation_words = FLOAT_HEAP_WORDS;
        }
        FragmentObjectShape::BigInt => {
            let FragmentNumericProjection::BigInt { limbs, .. } =
                backing.numeric_projection(root).map_err(|_| bad())?
            else {
                return Err(bad());
            };
            node.direct_words = limbs
                .len()
                .checked_add(2)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            node.allocation_words = normalized_bigint_heap_words(limbs.len())
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        FragmentObjectShape::Ref | FragmentObjectShape::Pid | FragmentObjectShape::Port => {
            let words = if let Some(identity) = area
                .joined_external_identity_semantic(root)
                .map_err(|_| bad())?
            {
                identity.flat_copy_words()
            } else {
                let payload = backing.identity_projection(root).map_err(|_| bad())?;
                match payload.materialize(owner.vm()) {
                    LocalIdentityMaterialization::Ref(value) => {
                        node.direct_words =
                            LocalRefPayload::from_validated(payload)?.physical_words();
                        value.beam_heap_words()
                    }
                    LocalIdentityMaterialization::Pid(value) => value.beam_heap_words(),
                    LocalIdentityMaterialization::Port(value) => value.beam_heap_words(),
                }
            };
            if words == 0
                && matches!(
                    view.shape(),
                    FragmentObjectShape::Pid | FragmentObjectShape::Port
                )
            {
                return Ok(MessageNode::unchanged(word));
            }
            node.cold_slots = usize::from(node.direct_words == 0);
            node.allocation_words =
                usize::try_from(words).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        }
        FragmentObjectShape::Resource | FragmentObjectShape::MagicRef => {
            node.cold_slots = 1;
            node.allocation_words = ERTS_MAGIC_REF_WORDS;
        }
        FragmentObjectShape::Fun => {
            let fun = backing.fun_projection(root).map_err(|_| bad())?;
            fields.field_count = fun.env.len();
            node.cold_slots = 1;
            node.allocation_words = fun
                .carrier
                .literal_copy()
                .heap_words(fun.env.len())
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        FragmentObjectShape::NativeRecord => {
            let native = backing.native_record_projection(root).map_err(|_| bad())?;
            fields.field_count = native.physical_children.len();
            node.cold_slots = 1;
            node.allocation_words = fields
                .field_count
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
        }
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
            let binary = area.joined_binary_semantic_view(root).map_err(|_| bad())?;
            node.allocation_words = usize::try_from(binary.flat_copy_words())
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            if matches!(
                owner.joined_binary_projection(root).map_err(|_| bad())?,
                JoinedFragmentBinaryProjection::Leased { .. }
            ) {
                node.direct_words = 6;
                node.cold_slots = 1;
            } else {
                node.direct_words = usize::try_from(binary.bit_len().div_ceil(64))
                    .ok()
                    .and_then(|words| words.checked_add(3))
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
            }
        }
    }
    node.fields = Some(fields);
    Ok(node)
}

#[derive(Clone, Copy)]
pub(super) struct MessageReader<'a> {
    peer: Option<&'a LiveB5Source<'a>>,
    payload: bool,
}

#[derive(Clone, Copy)]
pub(super) struct MessageSource<'a> {
    reader: MessageReader<'a>,
    selection: RegionSetDetachSelection,
}

impl<'a> MessageReader<'a> {
    fn read<T>(
        self,
        cursor: &YoungCursor<'_>,
        read: impl FnOnce(&LiveB5Source<'_>) -> Result<T, YoungAllocError>,
    ) -> Result<T, YoungAllocError> {
        match self.peer {
            Some(source) => read(source),
            None => cursor.with_source(read)?,
        }
    }

    pub(super) fn child(
        self,
        cursor: &YoungCursor<'_>,
        fields: RegionSetResidentFields,
        index: usize,
    ) -> Result<MessageSource<'a>, YoungAllocError> {
        let selection = self.read(cursor, |source| {
            fields
                .field(source, index)
                .map(|(selection, _)| selection)
                .map_err(|error| rejected(error).into())
        })?;
        Ok(MessageSource {
            reader: self,
            selection,
        })
    }

    pub(super) fn retains_private_child(
        self,
        cursor: &YoungCursor<'_>,
        fields: RegionSetResidentFields,
        index: usize,
        word: ExecutionWord,
    ) -> Result<bool, YoungAllocError> {
        if self.peer.is_some() || !self.payload {
            return Ok(false);
        }
        let Ok(DecodedExecutionWord::External(candidate)) = word.decode() else {
            return Ok(false);
        };
        self.read(cursor, |source| {
            let (selection, _) = fields.field(source, index).map_err(|error| YoungAllocError::from(rejected(error)))?;
            Ok(matches!(selection,
                RegionSetDetachSelection::PrivateMap(DirectMapAllocationLink::LiteralArea { reference, .. })
                if reference == candidate))
        })
    }
}

impl<'a> MessageSource<'a> {
    pub(super) fn begin(
        self,
        cursor: &mut YoungCursor<'_>,
    ) -> Result<CopyStep<'a>, YoungAllocError> {
        let node = self
            .reader
            .read(cursor, |source| {
                describe_message_node(
                    source,
                    self.selection,
                    self.reader.peer.is_none(),
                    self.reader.payload,
                )
                .map_err(YoungAllocError::from)
            })?
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if let MessageAction::Unchanged(word) = node.action {
            return Ok(CopyStep::Value(word));
        }
        let fields = node.fields.ok_or_else(|| invalid(()))?;
        let destination = match node.action {
            MessageAction::Unchanged(_) => unreachable!(),
            MessageAction::Direct => {
                let word = if fields.shape == FragmentObjectShape::Cons {
                    cursor.alloc_cons(ExecutionWord::nil(), ExecutionWord::nil())?
                } else if fields.shape == FragmentObjectShape::Tuple {
                    cursor.alloc_tuple_with(fields.field_count, |_, _| Ok(ExecutionWord::nil()))?
                } else if fields.shape == FragmentObjectShape::Ref {
                    let payload = self.reader.read(cursor, |source| {
                        let RegionSetDetachCoordinate::Direct { space, index } = fields.coordinate
                        else {
                            return Err(invalid(()));
                        };
                        let header = LiveRegionSemanticSource::direct_header(source, space, index)
                            .map_err(invalid)?;
                        source
                            .direct_ref_payload(space, index, header)
                            .map_err(invalid)
                    })?;
                    return cursor.alloc_local_ref(payload).map(CopyStep::Value);
                } else if fields.shape == FragmentObjectShape::Float {
                    let bits = self.reader.read(cursor, |source| {
                        let RegionSetDetachCoordinate::Direct { space, index } = fields.coordinate
                        else {
                            return Err(invalid(()));
                        };
                        let header = LiveRegionSemanticSource::direct_header(source, space, index)
                            .map_err(invalid)?;
                        source
                            .direct_float_bits(space, index, header)
                            .map_err(invalid)
                    })?;
                    return cursor
                        .alloc_float(f64::from_bits(bits))
                        .map(CopyStep::Value);
                } else if fields.shape == FragmentObjectShape::BigInt {
                    let mut inline_limbs = [0_u64; 16];
                    let (sign, inline_len, spilled) = self.reader.read(cursor, |source| {
                        let RegionSetDetachCoordinate::Direct { space, index } = fields.coordinate
                        else {
                            return Err(invalid(()));
                        };
                        let header = LiveRegionSemanticSource::direct_header(source, space, index)
                            .map_err(invalid)?;
                        let view = source
                            .direct_bigint_view(space, index, header)
                            .map_err(invalid)?;
                        let len = view.limb_count();
                        if len <= inline_limbs.len() {
                            for (dst, limb) in inline_limbs[..len].iter_mut().zip(view.iter_limbs())
                            {
                                *dst = limb;
                            }
                            Ok((view.sign, len, None))
                        } else {
                            Ok((view.sign, 0, Some(view.to_boxed_limbs()?)))
                        }
                    })?;
                    let limbs = match &spilled {
                        Some(boxed) => &boxed[..],
                        None => &inline_limbs[..inline_len],
                    };
                    return cursor.alloc_bigint_limbs(sign, limbs).map(CopyStep::Value);
                } else {
                    return Err(invalid(()));
                };
                if fields.field_count == 0 {
                    return Ok(CopyStep::Value(word));
                }
                let first = cursor.fresh_copy_index(word)?
                    + usize::from(fields.shape == FragmentObjectShape::Tuple);
                if fields.shape == FragmentObjectShape::Cons {
                    CopyDestination::Cons { word, first }
                } else {
                    CopyDestination::Direct { word, first }
                }
            }
            MessageAction::Map(DirectMapAllocationKind::FlatMap { pair_count }) => {
                let (start, word) = cursor.reserve_flat_map(pair_count)?;
                CopyDestination::FlatHead {
                    word,
                    first: start + 2,
                    pair_count,
                }
            }
            MessageAction::Map(kind) => cursor.begin_copied_hamt_node(kind)?,
            MessageAction::Binary(window) => {
                return self
                    .copy_binary(cursor, fields, window)
                    .map(CopyStep::Value);
            }
            MessageAction::Cold(kind) => {
                let payload = if matches!(
                    kind,
                    DescriptorRecordKind::ResidentFun | DescriptorRecordKind::ResidentNativeRecord
                ) {
                    cursor.copied_children_payload(fields.field_count)?
                } else {
                    Box::new([])
                };
                let record = self.reader.read(cursor, |source| {
                    let RegionSetDetachCoordinate::Descriptor {
                        slot_index,
                        slot_generation,
                        ..
                    } = fields.coordinate
                    else {
                        return Err(invalid(()));
                    };
                    let (slot, plan, record) =
                        source.record_pointer(slot_index).map_err(invalid)?;
                    if slot.generation != slot_generation || plan.kind != kind {
                        return Err(invalid(()));
                    }
                    Ok(match kind {
                        DescriptorRecordKind::ResidentRef => ColdRecord::prepare(
                            ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                                identity: record.reference().identity.clone(),
                            }),
                            &capture_allocator(),
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                        DescriptorRecordKind::ResidentPid => {
                            ColdRecord::ExternalPid(ResidentPidDescriptor {
                                identity: record.pid().identity.clone(),
                            })
                        }
                        DescriptorRecordKind::ResidentPort => {
                            ColdRecord::Port(ResidentPortDescriptor {
                                identity: record.port().identity.clone(),
                            })
                        }
                        DescriptorRecordKind::ResidentResource => ColdRecord::prepare(
                            ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(
                                record.resource().resource.clone(),
                            )),
                            &capture_allocator(),
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                        DescriptorRecordKind::ResidentMagicRef => ColdRecord::prepare(
                            ResidentDescriptorInput::MagicRef(
                                ContainedMagicRefDescriptor::deferred(
                                    record.magic_ref().identity.clone(),
                                    record.magic_ref().payload.clone(),
                                ),
                            ),
                            &capture_allocator(),
                        )
                        .map_err(invalid)?,
                        DescriptorRecordKind::ResidentFun => {
                            let fun = record.fun();
                            let fun = ResidentFunDescriptor {
                                module: fun.module.clone(),
                                function: fun.function.clone(),
                                creator: fun.creator.clone(),
                                children: ResidentChildren::new(payload),
                                new_uniq: fun.new_uniq,
                                arity: fun.arity,
                                fun_label: fun.fun_label,
                                index: fun.index,
                                old_index: fun.old_index,
                                old_uniq: fun.old_uniq,
                                carrier: if self.reader.payload {
                                    fun.carrier
                                } else {
                                    fun.carrier.literal_copy()
                                },
                            };
                            fun.validate_marker(source.marker()).map_err(invalid)?;
                            ColdRecord::prepare(
                                ResidentDescriptorInput::Fun(fun),
                                &capture_allocator(),
                            )
                            .map_err(invalid)?
                        }
                        DescriptorRecordKind::ResidentNativeRecord => ColdRecord::NativeRecord(
                            ResidentNativeRecordDescriptor::new(payload).map_err(invalid)?,
                        ),
                        DescriptorRecordKind::ResidentMatchContext => {
                            let context = record.match_context();
                            ColdRecord::MatchContext(
                                ResidentMatchContextDescriptor::new(
                                    ExecutionWord::nil(),
                                    context.bit_position.get(),
                                    context.bit_end,
                                )
                                .map_err(invalid)?,
                            )
                        }
                        _ => return Err(invalid(())),
                    })
                })?;
                let word = cursor.alloc_cold_record(record)?;
                cursor.copied_cold_destination(word)?
            }
            MessageAction::Literal => return self.copy_literal(cursor, node),
        };
        Ok(CopyStep::Frame(CopyFrame {
            children: CopyChildren::Message {
                reader: self.reader,
                fields,
            },
            destination,
            count: fields.field_count,
            next: 0,
        }))
    }

    fn copy_binary(
        self,
        cursor: &mut YoungCursor<'_>,
        fields: RegionSetResidentFields,
        window: ValidatedBinaryWindow,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let kind = if window.bit_len.is_multiple_of(8) {
            ObjectKind::Binary
        } else {
            ObjectKind::BitBinary
        };
        let RegionSetDetachCoordinate::Direct { space, index } = fields.coordinate else {
            return Err(invalid(()));
        };
        if window.lease.is_some() {
            let record = self.reader.read(cursor, |source| {
                let ObjectStorageControl::Header(header) = source
                    .word(space, index)
                    .map_err(invalid)?
                    .decode_control()
                    .map_err(invalid)?
                else {
                    return Err(invalid(()));
                };
                let (_, lease) = source
                    .validate_binary_window_with_lease(space, index, header)
                    .map_err(invalid)?;
                let lease = lease.ok_or_else(|| invalid(()))?;
                let mut descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
                    BinaryLeaseGeneration::Young,
                    lease.owner().clone_pinned_exact().map_err(invalid)?,
                );
                descriptor.writable_epoch = lease.writable_epoch();
                descriptor.validate().map_err(invalid)?;
                ColdRecord::prepare(
                    ResidentDescriptorInput::BinaryLease(descriptor),
                    &capture_allocator(),
                )
                .map_err(|_| RegionSetTermBuildRejection::Allocation.into())
            })?;
            let (_, generation) = cursor.next_cold_slot()?;
            let lease = cursor.alloc_cold_record(record)?;
            cursor.alloc_leased_binary_window(
                window.bit_len,
                window.bit_start.ok_or_else(|| invalid(()))?,
                lease,
                generation.get(),
            )
        } else {
            let words = usize::try_from(window.bit_len.div_ceil(64))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            cursor.alloc_inline_binary_from(kind, window.bit_len, words + 2, |cursor, offset| {
                self.reader.read(cursor, |source| {
                    source
                        .word(space, index + 3 + offset)
                        .map(|word| word.raw())
                        .map_err(invalid)
                })
            })
        }
    }

    fn copy_literal(
        self,
        cursor: &mut YoungCursor<'_>,
        node: MessageNode,
    ) -> Result<CopyStep<'a>, YoungAllocError> {
        let fields = node.fields.ok_or_else(|| invalid(()))?;
        let owner = self.reader.read(cursor, |source| {
            let word = fields
                .selection
                .resident_word()
                .map_err(|error| YoungAllocError::from(rejected(error)))?;
            let DecodedExecutionWord::External(reference) = word.decode().map_err(invalid)? else {
                return Err(invalid(()));
            };
            let view =
                LiteralAreaObjectView::at(source, reference, RelocationWordLocation::Root(0))
                    .map_err(invalid)?;
            view.area()
                .select_internal_root(view.root())
                .ok_or_else(|| invalid(()))
        })?;
        let (backing, root) = owner.projection().map_err(invalid)?;
        let destination = match fields.shape {
            FragmentObjectShape::Cons | FragmentObjectShape::Tuple => {
                let word = if fields.shape == FragmentObjectShape::Cons {
                    cursor.alloc_cons(ExecutionWord::nil(), ExecutionWord::nil())?
                } else {
                    cursor.alloc_tuple_with(fields.field_count, |_, _| Ok(ExecutionWord::nil()))?
                };
                if fields.field_count == 0 {
                    return Ok(CopyStep::Value(word));
                }
                let first = cursor.fresh_copy_index(word)?
                    + usize::from(fields.shape == FragmentObjectShape::Tuple);
                if fields.shape == FragmentObjectShape::Cons {
                    CopyDestination::Cons { word, first }
                } else {
                    CopyDestination::Direct { word, first }
                }
            }
            FragmentObjectShape::Fun => {
                let fun = backing.fun_projection(root).map_err(invalid)?;
                let creator = match fun.creator.map(|creator| creator.materialize(owner.vm())) {
                    Some(LocalIdentityMaterialization::Pid(pid)) => Some(pid),
                    None => None,
                    _ => return Err(invalid(())),
                };
                let fun = ResidentFunDescriptor {
                    module: fun.module,
                    function: fun.function,
                    creator,
                    children: ResidentChildren::new(
                        cursor.copied_children_payload(fields.field_count)?,
                    ),
                    new_uniq: fun.new_uniq,
                    arity: fun.arity,
                    fun_label: fun.fun_label,
                    index: fun.index,
                    old_index: fun.old_index,
                    old_uniq: fun.old_uniq,
                    carrier: fun.carrier.literal_copy(),
                };
                fun.validate_marker(&cursor.core().marker)
                    .map_err(invalid)?;
                let record =
                    ColdRecord::prepare(ResidentDescriptorInput::Fun(fun), &capture_allocator())
                        .map_err(invalid)?;
                let word = cursor.alloc_cold_record(record)?;
                cursor.copied_cold_destination(word)?
            }
            FragmentObjectShape::NativeRecord => {
                let record = ResidentNativeRecordDescriptor::new(
                    cursor.copied_children_payload(fields.field_count)?,
                )
                .map_err(invalid)?;
                let word = cursor.alloc_cold_record(ColdRecord::NativeRecord(record))?;
                cursor.copied_cold_destination(word)?
            }
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                let word = match owner.joined_binary_projection(root).map_err(invalid)? {
                    JoinedFragmentBinaryProjection::Inline {
                        kind,
                        bit_len,
                        data,
                    } => cursor.alloc_inline_binary_words(
                        kind,
                        bit_len,
                        2 + data.len(),
                        |index| data[index].scalar_payload_bits(),
                    )?,
                    JoinedFragmentBinaryProjection::Leased {
                        bit_len,
                        bit_start,
                        owner,
                        ..
                    } => {
                        let (_, generation) = cursor.next_cold_slot()?;
                        let owner = owner.clone_pinned_exact().map_err(invalid)?;
                        let lease = cursor.alloc_binary_lease(
                            ResidentBinaryLeaseDescriptor::from_validated_owner(
                                BinaryLeaseGeneration::Young,
                                owner,
                            ),
                        )?;
                        cursor.alloc_leased_binary_window(
                            bit_len,
                            bit_start,
                            lease,
                            generation.get(),
                        )?
                    }
                };
                return Ok(CopyStep::Value(word));
            }
            _ => return cursor.copy_fragment_leaf(&owner, root).map(CopyStep::Value),
        };
        Ok(CopyStep::Frame(CopyFrame {
            children: CopyChildren::Message {
                reader: self.reader,
                fields,
            },
            destination,
            count: fields.field_count,
            next: 0,
        }))
    }
}

impl YoungCursor<'_> {
    pub(in crate::execution_word::region_set::storage) fn copy_message_root(
        &mut self,
        peer: Option<&LiveB5Source<'_>>,
        root: ExecutionWord,
        payload: bool,
    ) -> Result<ExecutionWord, YoungAllocError> {
        self.copy_cursor_value(CopyValue::Message(MessageSource {
            reader: MessageReader { peer, payload },
            selection: RegionSetDetachSelection::Resident(root),
        }))
    }
}

#[derive(Default)]
pub(in crate::execution_word::region_set::storage) struct MessageExtent {
    pub(in crate::execution_word::region_set::storage) direct_words: usize,
    pub(in crate::execution_word::region_set::storage) cold_slots: usize,
    pub(in crate::execution_word::region_set::storage) allocation_words: usize,
    pub(in crate::execution_word::region_set::storage) constructed_objects: usize,
    pub(in crate::execution_word::region_set::storage) prices_send: bool,
}

pub(in crate::execution_word::region_set::storage) enum MessageMeasure {
    Ready(MessageExtent),
    Miss,
    Unsupported,
}

#[derive(Clone, Copy)]
struct MeasureFrame {
    fields: RegionSetResidentFields,
    kind: MeasureFrameKind,
    next: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeasureFrameKind {
    Cons,
    FlatMap,
    Other,
}

impl MeasureFrame {
    fn new(node: MessageNode) -> Result<Self, RegionSetTermBuildRejection> {
        let fields = node
            .fields
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let kind = if ordinary_cons(node) {
            MeasureFrameKind::Cons
        } else if matches!(
            node.action,
            MessageAction::Map(DirectMapAllocationKind::FlatMap { .. })
        ) {
            MeasureFrameKind::FlatMap
        } else {
            MeasureFrameKind::Other
        };
        Ok(Self {
            fields,
            kind,
            next: 0,
        })
    }
}

fn ordinary_cons(node: MessageNode) -> bool {
    node.fields
        .is_some_and(|fields| fields.shape == FragmentObjectShape::Cons)
        && matches!(node.action, MessageAction::Direct | MessageAction::Literal)
}

fn validate_message_node(
    source: &LiveB5Source<'_>,
    node: MessageNode,
) -> Result<(), RegionSetTermBuildRejection> {
    if let Some(fields) = node.fields
        && let RegionSetDetachCoordinate::Direct { space, index } = fields.coordinate
    {
        let span = node
            .source_work
            .checked_sub(1)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let end = index
            .checked_add(span)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        for field in index + 1..end {
            if source
                .start(space, field)
                .map_err(map_term_build_relocation_rejection)?
                != DirectStartShape::Interior
            {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
        }
    }
    Ok(())
}

fn measure_child(
    source: &LiveB5Source<'_>,
    frame: MeasureFrame,
) -> Result<(RegionSetDetachSelection, bool), RegionSetTermBuildRejection> {
    let (selection, _) = frame.fields.field(source, frame.next).map_err(rejected)?;
    let metadata = frame.next == 0 && frame.kind == MeasureFrameKind::FlatMap;
    Ok((selection, metadata))
}

impl YoungCursor<'_> {
    // The fixed source stack never allocates graph scratch. A deeper nested
    // attempt retains the existing detached or complete-inventory fallback.
    // Ordinary list spines reuse one frame, independently of list length.
    #[allow(
        clippy::too_many_arguments,
        reason = "the original source, fit limits and work allowance remain independent"
    )]
    pub(in crate::execution_word::region_set::storage) fn measure_message_root(
        source: &LiveB5Source<'_>,
        root: ExecutionWord,
        same_owner: bool,
        payload: bool,
        direct_limit: usize,
        cold_limit: usize,
        work_budget: Option<usize>,
        work_performed: &mut usize,
    ) -> Result<MessageMeasure, RegionSetTermBuildRejection> {
        let mut extent = MessageExtent {
            prices_send: true,
            ..MessageExtent::default()
        };
        let mut frames = SmallVec::<[MeasureFrame; 16]>::new();
        let mut selection = RegionSetDetachSelection::Resident(root);
        let mut metadata = false;
        loop {
            if work_budget.is_some_and(|budget| *work_performed >= budget) {
                return Ok(MessageMeasure::Miss);
            }
            let Some(node) = describe_message_node(source, selection, same_owner, payload)? else {
                return Ok(MessageMeasure::Unsupported);
            };
            if work_budget
                .is_some_and(|budget| node.source_work > budget.saturating_sub(*work_performed))
            {
                return Ok(MessageMeasure::Miss);
            }
            *work_performed = work_performed.saturating_add(node.source_work);
            extent.direct_words = extent
                .direct_words
                .checked_add(node.direct_words)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            extent.cold_slots = extent
                .cold_slots
                .checked_add(node.cold_slots)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            extent.allocation_words = extent
                .allocation_words
                .checked_add(node.allocation_words)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            extent.prices_send &= node.prices_send;
            if !metadata
                && !matches!(selection, RegionSetDetachSelection::PrivateMap(_))
                && !matches!(node.action, MessageAction::Unchanged(_))
            {
                extent.constructed_objects = extent
                    .constructed_objects
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
            }
            if extent.direct_words > direct_limit || extent.cold_slots > cold_limit {
                return Ok(MessageMeasure::Miss);
            }
            validate_message_node(source, node)?;
            if node.field_count() > 0 {
                let frame = MeasureFrame::new(node)?;
                if let Some(parent) = frames.last_mut()
                    && parent.next == 1
                    && parent.kind == MeasureFrameKind::Cons
                    && frame.kind == MeasureFrameKind::Cons
                {
                    *parent = frame;
                } else {
                    if frames.len() == frames.inline_size() {
                        return Ok(MessageMeasure::Miss);
                    }
                    frames.push(frame);
                }
                (selection, metadata) = measure_child(source, frame)?;
                continue;
            }
            loop {
                let Some(parent) = frames.last_mut() else {
                    return Ok(MessageMeasure::Ready(extent));
                };
                parent.next += 1;
                if parent.next < parent.fields.field_count {
                    (selection, metadata) = measure_child(source, *parent)?;
                    break;
                }
                frames.pop();
            }
        }
    }
}
