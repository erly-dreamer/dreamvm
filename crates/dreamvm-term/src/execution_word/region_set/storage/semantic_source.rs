//! Live, socket-message and rooted semantic sources over a resident owner.

#![forbid(unsafe_code)]

use super::map_allocation::{direct_hamt_child, direct_hamt_leaf_pair, node_kind};
use super::*;
use crate::execution_word::fragment_lifecycle::JoinedFragmentLocalMagicIdentityRejection;
use crate::execution_word::otp_internal_hash::{OtpHashEntryRole, OtpMapHashPath};
use crate::execution_word::persistent_map_store::{ResidentMapHashChild, ResidentMapHashNode};
use crate::execution_word::structural_fragment::{
    FragmentBackingV1, FragmentNumericProjection, FragmentStructuralHamtNodeKind,
};
use crate::otp_hamt::OtpHamtHashNodeTag;

impl RootedSemanticParentProjectionCache {
    pub(super) fn new() -> Self {
        Self { entry: None }
    }

    pub(super) fn get_or_project<'descriptor, Error>(
        &mut self,
        role: usize,
        word: ExecutionWord,
        project: impl FnOnce()
            -> Result<(LiveSemanticObject, Option<&'descriptor HamtDescriptor>), Error>,
        reproject_hybrid: impl FnOnce(DescriptorReference) -> Result<&'descriptor HamtDescriptor, Error>,
    ) -> Result<(LiveSemanticObject, Option<&'descriptor HamtDescriptor>), Error> {
        if let Some(entry) = self
            .entry
            .filter(|entry| entry.role == role && entry.word == word)
        {
            #[cfg(test)]
            ROOTED_SEMANTIC_PARENT_PROJECTION_HITS.with(|hits| hits.set(hits.get() + 1));
            let hybrid_descriptor = reproject_hybrid(entry.reference)?;
            return Ok((
                LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(
                    entry.reference,
                )),
                Some(hybrid_descriptor),
            ));
        }

        #[cfg(test)]
        ROOTED_SEMANTIC_PARENT_PROJECTION_MISSES.with(|misses| misses.set(misses.get() + 1));
        let (object, hybrid_descriptor) = project()?;
        let reference = match (hybrid_descriptor, object) {
            (
                Some(_),
                LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(reference)),
            ) if reference.kind == DescriptorRecordKind::HamtMap => Some(reference),
            _ => None,
        };
        if let Some(reference) = reference {
            self.entry = Some(RootedHybridParentProjection {
                role,
                word,
                reference,
            });
        }
        Ok((object, hybrid_descriptor))
    }
}

#[cfg(test)]
impl Drop for RootBankPairSecondChildFaultGuard {
    fn drop(&mut self) {
        FAIL_NEXT_ROOT_BANK_PAIR_SECOND_CHILD.with(|armed| armed.set(false));
        ROOT_BANK_PAIR_SECOND_CHILD_FAULT_TRIGGERED.with(|triggered| triggered.set(false));
    }
}

#[cfg(test)]
pub(super) fn arm_root_bank_pair_second_child_fault() -> RootBankPairSecondChildFaultGuard {
    FAIL_NEXT_ROOT_BANK_PAIR_SECOND_CHILD.with(|armed| armed.set(true));
    ROOT_BANK_PAIR_SECOND_CHILD_FAULT_TRIGGERED.with(|triggered| triggered.set(false));
    RootBankPairSecondChildFaultGuard
}

#[cfg(test)]
pub(super) fn take_root_bank_pair_second_child_fault_triggered() -> bool {
    ROOT_BANK_PAIR_SECOND_CHILD_FAULT_TRIGGERED.with(|triggered| triggered.replace(false))
}

#[cfg(test)]
pub(super) fn take_root_bank_pair_second_child_fault() -> bool {
    let fail = FAIL_NEXT_ROOT_BANK_PAIR_SECOND_CHILD.with(|armed| armed.replace(false));
    if fail {
        ROOT_BANK_PAIR_SECOND_CHILD_FAULT_TRIGGERED.with(|triggered| triggered.set(true));
    }
    fail
}

/// Classify only immediate families after the same owner and VM checks used
/// by semantic projection. Other words retain the full projection path.
pub(super) fn qualified_immediate_term_class(
    owner: &RegionSetOwner,
    word: ExecutionWord,
    published: Option<&LiveB5Source<'_>>,
) -> Result<Option<LexicalTermClass>, PersistentMapRejection> {
    let Ok(
        decoded @ (DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil
        | DecodedExecutionWord::NonValue),
    ) = word.decode()
    else {
        return Ok(None);
    };
    qualified_decoded_immediate_term_class(owner, decoded, published)
}

/// Qualify an already decoded immediate without repeating word decoding.
///
/// The published-source and canonical checks intentionally match
/// `qualified_immediate_term_class`; callers that already decoded the exact
/// word can share that qualification without opening another reader.
pub(super) fn qualified_decoded_immediate_term_class(
    owner: &RegionSetOwner,
    decoded: DecodedExecutionWord,
    published: Option<&LiveB5Source<'_>>,
) -> Result<Option<LexicalTermClass>, PersistentMapRejection> {
    if !matches!(
        decoded,
        DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue
    ) {
        return Ok(None);
    }
    let opened;
    let source = match published {
        Some(source) => source,
        None => {
            opened = LiveB5Source::open_region_set_detach(owner)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            &opened
        }
    };
    source
        .ensure_domain_live()
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
    // Immediates are canonical by decode: the word decoder rejects an
    // out-of-range small or atom index, and atom words are minted only from
    // registry indexes. Under a segment that is the whole proof; a source
    // without one keeps the redundant re-check.
    let class = match decoded {
        DecodedExecutionWord::Small(value) => {
            if source.domain_pinned {
                debug_assert!(CanonicalSmall::new(value).is_ok());
            } else {
                CanonicalSmall::new(value)?;
            }
            LexicalTermClass::Integer
        }
        DecodedExecutionWord::Atom(index) => {
            if source.domain_pinned {
                debug_assert!(crate::atom_registry::resolve(index).is_some());
            } else {
                crate::atom_registry::resolve(index)
                    .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?;
            }
            LexicalTermClass::Atom
        }
        DecodedExecutionWord::EmptyTuple => LexicalTermClass::Tuple { arity: 0 },
        DecodedExecutionWord::Nil => LexicalTermClass::Nil,
        DecodedExecutionWord::NonValue => return Err(PersistentMapRejection::InvalidFragmentWord),
        _ => unreachable!("only selected immediate kinds enter classification"),
    };
    Ok(Some(class))
}

impl<'owner> core::ops::Deref for LiveRegionSemanticStorage<'owner> {
    type Target = LiveB5Source<'owner>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(source) => source,
            Self::Borrowed(source) => source,
        }
    }
}

impl<'owner> LiveRegionSemanticSource<'owner> {
    pub(super) fn new(
        owner: &'owner RegionSetOwner,
        root: ExecutionWord,
    ) -> Result<Self, PersistentMapRejection> {
        let source = LiveB5Source::open_region_set_detach(owner)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(Self {
            owner,
            source: LiveRegionSemanticStorage::Owned(source),
            root,

            wire_identity: std::cell::OnceCell::new(),
        })
    }

    pub(super) fn from_open_source(
        owner: &'owner RegionSetOwner,
        source: &'owner LiveB5Source<'owner>,
        root: ExecutionWord,
    ) -> Result<Self, PersistentMapRejection> {
        Ok(Self {
            owner,
            source: LiveRegionSemanticStorage::Borrowed(source),
            root,

            wire_identity: std::cell::OnceCell::new(),
        })
    }

    /// Qualify a public FlatMap root across direct, literal-area, and cold storage.
    /// The exact typed map header supplies the pair count after its family is known.
    pub(super) fn flat_map_root_pair_count(&self) -> Result<Option<usize>, PersistentMapRejection> {
        let flat = match self
            .root
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        {
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, _) = self
                    .source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                matches!(
                    DirectMapAllocationView::at(&self.source, space, start)
                        .map_err(map_direct_hamt_semantic_rejection)?
                        .map(|view| view.kind()),
                    Some(DirectMapAllocationKind::FlatMap { .. })
                )
            }
            DecodedExecutionWord::External(reference) => {
                if let Some((_, _, root)) = self.literal_area_binding(reference)? {
                    if root.shape() == FragmentObjectShape::FlatMap {
                        matches!(
                            LiteralAreaMapAllocationView::public_value_kind(
                                &self.source,
                                reference,
                                RelocationWordLocation::Root(reference.word_offset() as usize),
                            )
                            .map_err(map_direct_hamt_semantic_rejection)?,
                            Some(DirectMapAllocationKind::FlatMap { .. })
                        )
                    } else {
                        false
                    }
                } else {
                    self.qualified_descriptor_view(reference)?.0.kind
                        == DescriptorRecordKind::ResidentFlatMap
                }
            }
            _ => false,
        };
        if !flat {
            return Ok(None);
        }
        let SemanticValue::Object(LiveSemanticObject::Resident(object)) = self.root_value()? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let SemanticObjectHeader::Map { pair_count, .. } = self.resident_object_header(object)?
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        Ok(Some(pair_count))
    }

    /// This VM's wire identity, read on first use and kept for the operation.
    fn local_wire_identity(&self) -> Result<(Atom, u32), PersistentMapRejection> {
        self.wire_identity
            .get_or_init(|| {
                self.source
                    .marker()
                    .current_vm_wire_identity()
                    .map_err(|_| ())
            })
            .clone()
            .map_err(|()| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn direct_hamt_pair(
        &self,
        root: DirectHamtNodeRef,
        pair_index: usize,
    ) -> Result<[ExecutionWord; 2], PersistentMapRejection> {
        let DirectMapAllocationKind::HamtHead { map_size, .. } = node_kind(root) else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        if pair_index >= map_size {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let mut cursor = DirectHamtPairCursor::new(map_size);
        for index in 0..=pair_index {
            let pair = cursor
                .next_pair(&self.source, root)
                .map_err(map_direct_hamt_semantic_rejection)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if index == pair_index {
                return Ok(pair);
            }
        }
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn direct_hamt_root(
        &self,
        object: LiveSemanticObject,
    ) -> Result<Option<(DirectHamtNodeRef, usize)>, PersistentMapRejection> {
        match object {
            LiveSemanticObject::Resident(LiveResidentSemanticObject::Direct { space, start }) => {
                let Some(view) = DirectMapAllocationView::at(&self.source, space, start)
                    .map_err(map_direct_hamt_semantic_rejection)?
                else {
                    return Ok(None);
                };
                let DirectMapAllocationKind::HamtHead { map_size, .. } = view.kind() else {
                    return Ok(None);
                };
                if view.is_private() {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(Some((
                    DirectHamtNodeRef::Process {
                        space,
                        start,
                        kind: view.kind(),
                    },
                    map_size,
                )))
            }
            LiveSemanticObject::Resident(LiveResidentSemanticObject::LiteralArea {
                reference,
                generation,
            }) => {
                let Some((current_generation, _area, root)) =
                    self.literal_area_binding(reference)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                if current_generation != generation {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let kind = LiteralAreaMapAllocationView::public_value_kind(
                    &self.source,
                    reference,
                    RelocationWordLocation::Root(reference.word_offset() as usize),
                )
                .map_err(map_direct_hamt_semantic_rejection)?;
                let Some(head_kind @ DirectMapAllocationKind::HamtHead { map_size, .. }) = kind
                else {
                    return Ok(None);
                };
                if root.shape() != FragmentObjectShape::HamtMap {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(Some((
                    DirectHamtNodeRef::LiteralArea {
                        reference,
                        generation,
                        kind: head_kind,
                    },
                    map_size,
                )))
            }
            LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(_))
            | LiveSemanticObject::Store { .. } => Ok(None),
        }
    }

    fn direct_hamt_hash_node(
        object: LiveSemanticObject,
        root: DirectHamtNodeRef,
        map_size: usize,
    ) -> ResidentMapHashNode<LiveSemanticObject> {
        let DirectMapAllocationKind::HamtHead { bitmap, .. } = node_kind(root) else {
            unreachable!("the direct Hamt hash root was checked as a public head");
        };
        ResidentMapHashNode::new(
            object,
            [0; 16],
            0,
            OtpHamtHashNodeTag::HeadBitmap { size: map_size },
            bitmap.count_ones() as usize,
        )
    }

    pub(super) fn direct_hamt_hash_child(
        &self,
        node: ResidentMapHashNode<LiveSemanticObject>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'_, LiveSemanticObject>, PersistentMapRejection> {
        let (root, map_size) = self
            .direct_hamt_root(node.object())?
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if !matches!(node.tag(), OtpHamtHashNodeTag::HeadBitmap { size } if size == map_size)
            && node.depth() == 0
        {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let depth = usize::from(node.depth());
        if depth > 16 || index >= node.child_count() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let mut current = root;
        for &ordinal in &node.path()[..depth] {
            current = direct_hamt_child(&self.source, current, usize::from(ordinal))
                .map_err(map_direct_hamt_semantic_rejection)?;
        }
        let kind = node_kind(current);
        let (tag, child_count) = match kind {
            DirectMapAllocationKind::HamtHead { bitmap, map_size } => (
                OtpHamtHashNodeTag::HeadBitmap { size: map_size },
                bitmap.count_ones() as usize,
            ),
            DirectMapAllocationKind::Bitmap { bitmap } => {
                (OtpHamtHashNodeTag::Bitmap, bitmap.count_ones() as usize)
            }
            DirectMapAllocationKind::Collision { entry_count } => (
                OtpHamtHashNodeTag::Collision { len: entry_count },
                entry_count,
            ),
            DirectMapAllocationKind::FlatMap { .. } | DirectMapAllocationKind::Leaf => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        };
        if !hash_node_tag_matches(tag, node.tag()) || child_count != node.child_count() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let child = direct_hamt_child(&self.source, current, index)
            .map_err(map_direct_hamt_semantic_rejection)?;
        match node_kind(child) {
            DirectMapAllocationKind::Leaf => {
                let [key, value] = direct_hamt_leaf_pair(&self.source, child)
                    .map_err(map_direct_hamt_semantic_rejection)?;
                Ok(ResidentMapHashChild::Entry {
                    key: self.word_value(key)?,
                    value: self.word_value(value)?,
                })
            }
            child_kind @ (DirectMapAllocationKind::Bitmap { .. }
            | DirectMapAllocationKind::Collision { .. }) => {
                let child_depth = depth
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                match child_kind {
                    DirectMapAllocationKind::Bitmap { .. } if child_depth < 16 => {}
                    DirectMapAllocationKind::Collision { .. } if child_depth == 16 => {}
                    _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
                }
                let mut path = node.path();
                *path
                    .get_mut(depth)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)? =
                    u8::try_from(index).map_err(|_| PersistentMapRejection::CounterOverflow)?;
                let (child_tag, child_count) = match child_kind {
                    DirectMapAllocationKind::Bitmap { bitmap } => {
                        (OtpHamtHashNodeTag::Bitmap, bitmap.count_ones() as usize)
                    }
                    DirectMapAllocationKind::Collision { entry_count } => (
                        OtpHamtHashNodeTag::Collision { len: entry_count },
                        entry_count,
                    ),
                    _ => unreachable!("the child was matched as an internal Hamt node"),
                };
                Ok(ResidentMapHashChild::Node(ResidentMapHashNode::new(
                    node.object(),
                    path,
                    u8::try_from(child_depth)
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                    child_tag,
                    child_count,
                )))
            }
            DirectMapAllocationKind::HamtHead { .. } | DirectMapAllocationKind::FlatMap { .. } => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }
}

fn hash_node_tag_matches(left: OtpHamtHashNodeTag, right: OtpHamtHashNodeTag) -> bool {
    match (left, right) {
        (
            OtpHamtHashNodeTag::HeadArray16 { size: left },
            OtpHamtHashNodeTag::HeadArray16 { size: right },
        ) => left == right,
        (
            OtpHamtHashNodeTag::HeadBitmap { size: left },
            OtpHamtHashNodeTag::HeadBitmap { size: right },
        ) => left == right,
        (OtpHamtHashNodeTag::Bitmap, OtpHamtHashNodeTag::Bitmap) => true,
        (
            OtpHamtHashNodeTag::Collision { len: left },
            OtpHamtHashNodeTag::Collision { len: right },
        ) => left == right,
        _ => false,
    }
}

fn fragment_hamt_hash_node<'source>(
    object: SocketMessageObject<'source>,
    backing: &FragmentBackingV1,
    current: ResolvedFragmentRoot,
    path: [u8; 16],
    depth: u8,
) -> Result<ResidentMapHashNode<SocketMessageObject<'source>>, PersistentMapRejection> {
    let projection = backing
        .structural_hamt_node(current)
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
    let tag = match projection.kind {
        FragmentStructuralHamtNodeKind::Head { map_size, .. } if depth == 0 => {
            OtpHamtHashNodeTag::HeadBitmap { size: map_size }
        }
        FragmentStructuralHamtNodeKind::Bitmap { .. } if depth > 0 => OtpHamtHashNodeTag::Bitmap,
        FragmentStructuralHamtNodeKind::Collision { pair_count } if depth > 0 => {
            OtpHamtHashNodeTag::Collision { len: pair_count }
        }
        _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
    };
    Ok(ResidentMapHashNode::new(
        object,
        path,
        depth,
        tag,
        projection.children.len(),
    ))
}

pub(super) fn map_direct_hamt_semantic_rejection(
    rejection: B5RelocationRejection,
) -> PersistentMapRejection {
    match rejection {
        B5RelocationRejection::TraversalAllocationFailure => PersistentMapRejection::Storage {
            stage: "direct HAMT semantic traversal",
        },
        _ => PersistentMapRejection::InvalidFragmentProjection,
    }
}

impl<'owner> LiveRegionSemanticSource<'owner> {
    pub(super) fn direct_header(
        source: &LiveB5Source<'_>,
        space: DirectSpace,
        start: usize,
    ) -> Result<crate::execution_word::ObjectHeader, PersistentMapRejection> {
        match source
            .word(space, start)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
            .decode_control()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
        {
            ObjectStorageControl::Header(header) => Ok(header),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn qualified_descriptor_view(
        &self,
        reference: crate::execution_word::ExternalReference,
    ) -> Result<
        (
            DescriptorReference,
            Result<ResidentDescriptorView<'_>, B5ProjectionRejection>,
        ),
        PersistentMapRejection,
    > {
        let core = self
            .owner
            .live_header()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        if !core::ptr::eq(self.source.core, core) {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        self.source
            .with_validated_external(
                reference,
                RelocationWordLocation::Root(0),
                |slot, plan, record| {
                    let (owner_generation, scope_epoch) = self
                        .owner
                        .owner_identity()
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    let qualified = DescriptorReference {
                        one_based_slot: NonZeroU32::new(reference.owner_slot())
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                        owner_generation,
                        scope_epoch,
                        generation: slot.generation,
                        kind: plan.kind,
                    };
                    Ok((
                        qualified,
                        self.owner.project_descriptor_at_checked_locus(
                            qualified, slot, plan.kind, record,
                        ),
                    ))
                },
            )
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
    }

    fn literal_area_binding(
        &self,
        reference: ExternalReference,
    ) -> Result<
        Option<(
            DescriptorSlotGeneration,
            &'owner ResidentLiteralArea,
            ResolvedFragmentRoot,
        )>,
        PersistentMapRejection,
    > {
        match self
            .source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
        {
            Ok((slot, area)) => {
                let root = area
                    .resolve_external_root(reference)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(Some((slot.generation, area, root)))
            }
            Err(_) => Ok(None),
        }
    }

    fn literal_area_object_source(
        &self,
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
    ) -> Result<(&'owner ResidentLiteralArea, ResolvedFragmentRoot), PersistentMapRejection> {
        let Some((current_generation, area, root)) = self.literal_area_binding(reference)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        if current_generation != generation
            || area
                .fragment_storage()
                .is_private_map_allocation(root)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
        {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        Ok((area, root))
    }

    fn literal_area_execution_value(
        &self,
        reference: ExternalReference,
        word: FragmentStorageWord,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        LiteralAreaObjectView::at(
            &self.source,
            reference,
            RelocationWordLocation::Root(reference.word_offset() as usize),
        )
        .and_then(|view| {
            view.execution_value(
                word,
                RelocationWordLocation::Root(reference.word_offset() as usize),
            )
        })
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn literal_area_flat_pair_position(
        &self,
        area: &ResidentLiteralArea,
        root: ResolvedFragmentRoot,
        pair_count: usize,
        semantic_pair: usize,
        reference: ExternalReference,
    ) -> Result<usize, PersistentMapRejection> {
        if semantic_pair >= pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        match area
            .module_literal_map_lineage()
            .and_then(|lineage| lineage.flat_order(root))
        {
            Some(order) if order.len() == pair_count => order
                .get(semantic_pair)
                .copied()
                .filter(|physical| *physical < pair_count)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
            Some(_) => Err(PersistentMapRejection::InvalidFragmentProjection),
            None => {
                let words = area
                    .object_words(root)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let key_tuple_word = *words
                    .get(2)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let key_tuple = self.literal_area_execution_value(reference, key_tuple_word)?;
                let SemanticValue::Object(LiveSemanticObject::Resident(keys)) =
                    self.word_value(key_tuple)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Self::flat_map_pair_position(pair_count, semantic_pair, |pair| {
                    self.resident_loader_field_word(keys, pair)
                })
            }
        }
    }

    fn literal_area_resident_object(
        &self,
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
        area: &ResidentLiteralArea,
        root: ResolvedFragmentRoot,
    ) -> Result<LiveResidentSemanticObject, PersistentMapRejection> {
        if area
            .fragment_storage()
            .is_private_map_allocation(root)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
        {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        match root.shape() {
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                let kind = LiteralAreaMapAllocationView::public_value_kind(
                    &self.source,
                    reference,
                    RelocationWordLocation::Root(0),
                )
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if !matches!(
                    (root.shape(), kind),
                    (
                        FragmentObjectShape::FlatMap,
                        DirectMapAllocationKind::FlatMap { .. }
                    ) | (
                        FragmentObjectShape::HamtMap,
                        DirectMapAllocationKind::HamtHead { .. }
                    )
                ) {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
            }
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::Cons => {}
            FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        }
        Ok(LiveResidentSemanticObject::LiteralArea {
            reference,
            generation,
        })
    }

    fn literal_area_value(
        &self,
        reference: ExternalReference,
    ) -> Result<Option<SemanticValue<'_, LiveSemanticObject>>, PersistentMapRejection> {
        let Some((generation, area, root)) = self.literal_area_binding(reference)? else {
            return Ok(None);
        };
        let shape = root.shape();
        let value = match shape {
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap => SemanticValue::Object(
                LiveSemanticObject::Resident(self.literal_area_resident_object(
                    reference,
                    generation,
                    area,
                    root,
                )?),
            ),
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                match area.fragment_storage().numeric_projection(root).map_err(|_| {
                    PersistentMapRejection::InvalidFragmentProjection
                })? {
                    FragmentNumericProjection::FloatBits(bits) => {
                        SemanticValue::Scalar(SemanticScalar::Float(
                            ExactFiniteFloat::from_bits(bits)?,
                        ))
                    }
                    FragmentNumericProjection::BigInt { sign, limbs } => {
                        SemanticValue::Scalar(SemanticScalar::BigInt(
                            CanonicalBigInt::from_fragment(sign, limbs)?,
                        ))
                    }
                }
            }
            FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => {
                if let Some(identity) = area
                    .joined_external_identity_semantic(root)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                {
                    SemanticValue::Scalar(SemanticScalar::ExternalIdentity(identity))
                } else {
                    SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                        SemanticLocalIdentity::from_validated(
                            area.fragment_storage()
                                .identity_projection(root)
                                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                        ),
                    ))
                }
            }
            FragmentObjectShape::Resource => SemanticValue::Scalar(SemanticScalar::Resource(
                SemanticResourceIdentity::Fragment(
                    area.joined_resource_identity(root)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                ),
            )),
            FragmentObjectShape::MagicRef => SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                SemanticLocalIdentity::from_validated(
                    area.joined_local_magic_identity(root)
                        .map_err(|rejection| match rejection {
                            JoinedFragmentLocalMagicIdentityRejection::ExternalIdentityProvenance => {
                                PersistentMapRejection::ExternalIdentityProvenance
                            }
                            JoinedFragmentLocalMagicIdentityRejection::Manifest(_)
                            | JoinedFragmentLocalMagicIdentityRejection::ForeignVm => {
                                PersistentMapRejection::InvalidFragmentProjection
                            }
                        })?
                        .into_payload(),
                ),
            )),
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                let view = area
                    .joined_binary_semantic_view(root)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if !matches!(
                    (shape, view.kind()),
                    (FragmentObjectShape::Binary, ObjectKind::Binary)
                        | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                ) {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                SemanticValue::Scalar(SemanticScalar::Binary(SemanticBinary::Fragment(view)))
            }
        };
        Ok(Some(value))
    }

    pub(super) fn qualified_descriptor(
        owner: &RegionSetOwner,
        source: &LiveB5Source<'_>,
        reference: crate::execution_word::ExternalReference,
    ) -> Result<DescriptorReference, PersistentMapRejection> {
        source
            .validate_external(reference, RelocationWordLocation::Root(0))
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        owner
            .descriptor_reference_in_source(
                NonZeroU32::new(reference.owner_slot())
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                Some(source),
            )
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn wrap_store_value(
        descriptor: DescriptorReference,
        value: SemanticValue<'_, PreparedSemanticObject>,
    ) -> SemanticValue<'_, LiveSemanticObject> {
        match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(LiveSemanticObject::Store { descriptor, object })
            }
        }
    }

    // Retain the already qualified hybrid parent only through this preflight.
    // Detached maps still project through their original semantic store.
    pub(super) fn root_value_with_hybrid_descriptor(
        &self,
    ) -> Result<
        (
            SemanticValue<'_, LiveSemanticObject>,
            Option<&'owner HamtDescriptor>,
        ),
        PersistentMapRejection,
    > {
        let DecodedExecutionWord::External(reference) = self
            .root
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        else {
            return self.word_value(self.root).map(|value| (value, None));
        };
        if let Some(value) = self.literal_area_value(reference)? {
            return Ok((value, None));
        }
        let (qualified, projected) = self.qualified_descriptor_view(reference)?;
        if matches!(
            projected,
            Err(
                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                    kind: DescriptorRecordKind::HamtMap,
                }
            )
        ) {
            let descriptor = self
                .owner
                .project_hamt_descriptor_in_source(qualified, Some(&self.source))
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let value = match &descriptor.semantic {
                HamtSemanticAuthority::Detached { .. } => {
                    let (semantic, root) = descriptor.detached_semantic()?;
                    Self::wrap_store_value(qualified, semantic.root_value_at(root)?)
                }
                HamtSemanticAuthority::Hybrid { .. } => SemanticValue::Object(
                    LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(qualified)),
                ),
            };
            return Ok((
                value,
                matches!(descriptor.semantic, HamtSemanticAuthority::Hybrid { .. })
                    .then_some(descriptor),
            ));
        }
        self.descriptor_value(qualified, projected)
            .map(|value| (value, None))
    }

    pub(super) fn word_value(
        &self,
        word: ExecutionWord,
    ) -> Result<SemanticValue<'_, LiveSemanticObject>, PersistentMapRejection> {
        match word
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        {
            DecodedExecutionWord::Small(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                CanonicalSmall::new(value)?,
            ))),
            DecodedExecutionWord::Atom(index) => Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                crate::atom_registry::resolve(index)
                    .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?
                    .name(),
            ))),
            DecodedExecutionWord::EmptyTuple => {
                Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
            }
            DecodedExecutionWord::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            DecodedExecutionWord::NonValue => Err(PersistentMapRejection::InvalidFragmentWord),
            DecodedExecutionWord::Direct(reference) => {
                let (space, start, kind) = self
                    .source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                match kind {
                    DirectKind::Cons => Ok(SemanticValue::Object(LiveSemanticObject::Resident(
                        LiveResidentSemanticObject::Direct { space, start },
                    ))),
                    DirectKind::Boxed => {
                        let header = Self::direct_header(&self.source, space, start)?;
                        match header.kind() {
                            ObjectKind::Tuple | ObjectKind::FlatMap => {
                                Ok(SemanticValue::Object(LiveSemanticObject::Resident(
                                    LiveResidentSemanticObject::Direct { space, start },
                                )))
                            }
                            ObjectKind::HamtMap => {
                                let view = DirectMapAllocationView::at(&self.source, space, start)
                                    .map_err(map_direct_hamt_semantic_rejection)?
                                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                                if !matches!(view.kind(), DirectMapAllocationKind::HamtHead { .. })
                                    || view.is_private()
                                {
                                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                                }
                                Ok(SemanticValue::Object(LiveSemanticObject::Resident(
                                    LiveResidentSemanticObject::Direct { space, start },
                                )))
                            }
                            ObjectKind::Binary | ObjectKind::BitBinary => {
                                let window = self
                                    .source
                                    .validate_binary_window(space, start, header)
                                    .map_err(|_| {
                                        PersistentMapRejection::InvalidFragmentProjection
                                    })?;
                                if let Some(bit_start) = window.bit_start {
                                    let lease = window
                                        .lease
                                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                                    let one_based = u32::try_from(lease.slot_index)
                                        .ok()
                                        .and_then(|slot| slot.checked_add(1))
                                        .and_then(NonZeroU32::new)
                                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                                    let reference = self
                                        .owner
                                        .descriptor_reference_in_source(
                                            one_based,
                                            Some(&self.source),
                                        )
                                        .map_err(|_| {
                                            PersistentMapRejection::InvalidFragmentProjection
                                        })?;
                                    if reference.generation != lease.slot_generation {
                                        return Err(
                                            PersistentMapRejection::InvalidFragmentProjection,
                                        );
                                    }
                                    let ResidentDescriptorView::BinaryLease(descriptor) = self
                                        .owner
                                        .project_descriptor_in_source(reference, Some(&self.source))
                                        .map_err(|_| {
                                            PersistentMapRejection::InvalidFragmentProjection
                                        })?
                                    else {
                                        return Err(
                                            PersistentMapRejection::InvalidFragmentProjection,
                                        );
                                    };
                                    return Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                                        SemanticBinary::Leased {
                                            data: descriptor.owner.accessible_bytes(),
                                            bit_start,
                                            bit_len: window.bit_len,
                                        },
                                    )));
                                }
                                let index = u64::try_from(start)
                                    .map_err(|_| PersistentMapRejection::CounterOverflow)?;
                                let token = index
                                    .checked_mul(2)
                                    .and_then(|token| {
                                        token.checked_add(match space {
                                            DirectSpace::Young => 0,
                                            DirectSpace::Old => 1,
                                        })
                                    })
                                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                                Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                                    SemanticBinary::Source {
                                        source: self,
                                        token,
                                        bit_len: window.bit_len,
                                    },
                                )))
                            }
                            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
                        }
                    }
                }
            }
            DecodedExecutionWord::External(reference) => {
                if let Some(value) = self.literal_area_value(reference)? {
                    return Ok(value);
                }
                let (qualified, projected) = self.qualified_descriptor_view(reference)?;
                self.descriptor_value(qualified, projected)
            }
        }
    }

    fn descriptor_value<'value>(
        &'value self,
        qualified: DescriptorReference,
        projected: Result<ResidentDescriptorView<'value>, B5ProjectionRejection>,
    ) -> Result<SemanticValue<'value, LiveSemanticObject>, PersistentMapRejection> {
        match projected {
            Ok(ResidentDescriptorView::BigInt(value)) => Ok(SemanticValue::Scalar(
                SemanticScalar::BigInt(CanonicalBigInt::from_borrowed(
                    value.sign == ResidentBigIntSign::Negative,
                    &value.limbs,
                )?),
            )),
            Ok(ResidentDescriptorView::Float(value)) => Ok(SemanticValue::Scalar(
                SemanticScalar::Float(ExactFiniteFloat::from_bits(value.bits)?),
            )),
            Ok(ResidentDescriptorView::Ref(value)) => {
                Ok(SemanticValue::Scalar(SemanticScalar::CanonicalIdentity({
                    let (node, creation) = self.local_wire_identity()?;
                    SemanticCanonicalIdentity::reference(&value.identity, node, creation)?
                })))
            }
            Ok(ResidentDescriptorView::MagicRef(value)) => {
                Ok(SemanticValue::Scalar(SemanticScalar::CanonicalIdentity({
                    let (node, creation) = self.local_wire_identity()?;
                    SemanticCanonicalIdentity::reference(&value.identity, node, creation)?
                })))
            }
            Ok(ResidentDescriptorView::Port(value)) => {
                Ok(SemanticValue::Scalar(SemanticScalar::CanonicalIdentity({
                    let (node, creation) = self.local_wire_identity()?;
                    SemanticCanonicalIdentity::port(&value.identity, node, creation)
                })))
            }
            Ok(ResidentDescriptorView::Resource(value)) => Ok(SemanticValue::Scalar(
                SemanticScalar::Resource(SemanticResourceIdentity::Borrowed(&value.resource)),
            )),
            Ok(ResidentDescriptorView::Pid(value)) => {
                Ok(SemanticValue::Scalar(SemanticScalar::CanonicalIdentity({
                    let (node, creation) = self.local_wire_identity()?;
                    SemanticCanonicalIdentity::pid(&value.identity, node, creation)
                })))
            }
            Ok(ResidentDescriptorView::FlatMap(map)) => {
                if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
                    return Err(PersistentMapRejection::SemanticContract {
                        message: "live resident flat map is not canonical at build",
                    });
                }
                Ok(SemanticValue::Object(LiveSemanticObject::Resident(
                    LiveResidentSemanticObject::Descriptor(qualified),
                )))
            }
            Ok(ResidentDescriptorView::NativeRecord(_)) => Ok(SemanticValue::Object(
                LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(qualified)),
            )),
            Ok(
                ResidentDescriptorView::BinaryLease(_) | ResidentDescriptorView::MatchContext(_),
            ) => Err(PersistentMapRejection::InvalidFragmentProjection),
            Err(B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                kind: DescriptorRecordKind::ResidentFun,
            }) => Ok(SemanticValue::Object(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(qualified),
            ))),
            Err(B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                kind: DescriptorRecordKind::HamtMap,
            }) => {
                let descriptor = self
                    .owner
                    .project_hamt_descriptor_in_source(qualified, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                match &descriptor.semantic {
                    HamtSemanticAuthority::Detached { .. } => {
                        let (semantic, semantic_root) = descriptor.detached_semantic()?;
                        Ok(Self::wrap_store_value(
                            qualified,
                            semantic.root_value_at(semantic_root)?,
                        ))
                    }
                    HamtSemanticAuthority::Hybrid { .. } => {
                        Ok(SemanticValue::Object(LiveSemanticObject::Resident(
                            LiveResidentSemanticObject::Descriptor(qualified),
                        )))
                    }
                }
            }
            Err(_) => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn rooted_object_field_value(
        &self,
        word: ExecutionWord,
        index: usize,
    ) -> Result<SemanticValue<'_, LiveSemanticObject>, PersistentMapRejection> {
        let parent = self.word_value(word)?;
        let SemanticValue::Object(object) = parent else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.object_field_value(object, index)
    }

    fn rooted_object_loader_field_value(
        &self,
        word: ExecutionWord,
        index: usize,
    ) -> Result<SemanticValue<'_, LiveSemanticObject>, PersistentMapRejection> {
        let parent = self.word_value(word)?;
        let SemanticValue::Object(object) = parent else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.object_loader_field_value(object, index)
    }

    fn resident_object_header(
        &self,
        object: LiveResidentSemanticObject,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match object {
            LiveResidentSemanticObject::Direct { space, start } => {
                match self
                    .source
                    .start(space, start)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                {
                    DirectStartShape::Cons => Ok(SemanticObjectHeader::Cons),
                    DirectStartShape::Boxed => {
                        let header = Self::direct_header(&self.source, space, start)?;
                        match header.kind() {
                            ObjectKind::Tuple => Ok(SemanticObjectHeader::Tuple {
                                arity: usize::try_from(header.payload_words())
                                    .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                            }),
                            ObjectKind::FlatMap => {
                                let pair_count =
                                    self.direct_flat_map_pair_count(space, start, header)?;
                                Ok(SemanticObjectHeader::Map {
                                    pair_count,
                                    field_count: pair_count
                                        .checked_mul(2)
                                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                                })
                            }
                            ObjectKind::HamtMap => {
                                let view = DirectMapAllocationView::at(&self.source, space, start)
                                    .map_err(map_direct_hamt_semantic_rejection)?
                                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                                let DirectMapAllocationKind::HamtHead { map_size, .. } =
                                    view.kind()
                                else {
                                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                                };
                                Ok(SemanticObjectHeader::Map {
                                    pair_count: map_size,
                                    field_count: map_size
                                        .checked_mul(2)
                                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                                })
                            }
                            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
                        }
                    }
                    DirectStartShape::Interior | DirectStartShape::Vacant => {
                        Err(PersistentMapRejection::InvalidFragmentProjection)
                    }
                }
            }
            LiveResidentSemanticObject::LiteralArea {
                reference,
                generation,
            } => {
                let (area, root) = self.literal_area_object_source(reference, generation)?;
                match root.shape() {
                    FragmentObjectShape::Cons => Ok(SemanticObjectHeader::Cons),
                    FragmentObjectShape::Tuple => {
                        let words = area
                            .object_words(root)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let arity = words
                            .len()
                            .checked_sub(1)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        Ok(SemanticObjectHeader::Tuple { arity })
                    }
                    FragmentObjectShape::Fun => {
                        let fun = area
                            .fragment_storage()
                            .fun_projection(root)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        let module = crate::atom_registry::resolve(fun.module.index())
                            .map(|entry| entry.atom_index().atom().as_str())
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        Ok(match fun.carrier.kind() {
                            FunKind::Local => SemanticObjectHeader::FunLocal {
                                module,
                                index: fun.index,
                                old_uniq: fun.old_uniq,
                                arity: fun.arity,
                                env_count: fun.env.len(),
                            },
                            FunKind::External => SemanticObjectHeader::FunExternal {
                                module,
                                function: crate::atom_registry::resolve(fun.function.index())
                                    .map(|entry| entry.atom_index().atom().as_str())
                                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                                arity: fun.arity,
                            },
                        })
                    }
                    FragmentObjectShape::NativeRecord => {
                        let record = area
                            .fragment_storage()
                            .native_record_projection(root)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        Ok(SemanticObjectHeader::NativeRecord {
                            module: record.module_str(),
                            name: record.name_str(),
                            is_exported: record.is_exported,
                            field_count: record.field_count(),
                        })
                    }
                    FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                        let kind = LiteralAreaMapAllocationView::public_value_kind(
                            &self.source,
                            reference,
                            RelocationWordLocation::Root(reference.word_offset() as usize),
                        )
                        .map_err(map_direct_hamt_semantic_rejection)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let pair_count = match (root.shape(), kind) {
                            (
                                FragmentObjectShape::FlatMap,
                                DirectMapAllocationKind::FlatMap { pair_count },
                            )
                            | (
                                FragmentObjectShape::HamtMap,
                                DirectMapAllocationKind::HamtHead {
                                    map_size: pair_count,
                                    ..
                                },
                            ) => pair_count,
                            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
                        };
                        Ok(SemanticObjectHeader::Map {
                            pair_count,
                            field_count: pair_count
                                .checked_mul(2)
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        })
                    }
                    _ => Err(PersistentMapRejection::InvalidFragmentProjection),
                }
            }
            LiveResidentSemanticObject::Descriptor(reference) => match reference.kind {
                DescriptorRecordKind::ResidentFun => {
                    let fun = self
                        .owner
                        .project_fun_descriptor_in_source(reference, Some(&self.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    match fun.kind {
                        FunKind::Local => Ok(SemanticObjectHeader::FunLocal {
                            module: fun.module.atom().as_str(),
                            index: fun.index,
                            old_uniq: fun.old_uniq,
                            arity: fun.arity,
                            env_count: fun.environment.len(),
                        }),
                        FunKind::External => Ok(SemanticObjectHeader::FunExternal {
                            module: fun.module.atom().as_str(),
                            function: fun.function.atom().as_str(),
                            arity: fun.arity,
                        }),
                    }
                }
                DescriptorRecordKind::ResidentFlatMap => {
                    let ResidentDescriptorView::FlatMap(map) = self
                        .owner
                        .project_descriptor_in_source(reference, Some(&self.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
                        return Err(PersistentMapRejection::SemanticContract {
                            message: "live resident flat map is not canonical at build",
                        });
                    }
                    Ok(SemanticObjectHeader::Map {
                        pair_count: map.pair_count,
                        field_count: map.children.len(),
                    })
                }
                DescriptorRecordKind::HamtMap => {
                    let descriptor = self
                        .owner
                        .project_hamt_descriptor_in_source(reference, Some(&self.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    let pair_count = descriptor.logical_len()?;
                    let field_count = pair_count
                        .checked_mul(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    Ok(SemanticObjectHeader::Map {
                        pair_count,
                        field_count,
                    })
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    let ResidentDescriptorView::NativeRecord(record) = self
                        .owner
                        .project_descriptor_in_source(reference, Some(&self.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    let definition = ResidentNativeRecordDefinition::new(
                        NativeRecordDefinitionSource::Live(&self.source),
                        record.definition(),
                        record.field_count(),
                    )
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    Ok(SemanticObjectHeader::NativeRecord {
                        module: definition.module().atom().as_str(),
                        name: definition.name().atom().as_str(),
                        is_exported: definition.is_exported(),
                        field_count: record.field_count(),
                    })
                }
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            },
        }
    }

    pub(super) fn flat_map_physical_pair(
        map: &ResidentFlatMapDescriptor,
        canonical_pair: usize,
    ) -> Result<usize, PersistentMapRejection> {
        if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
            return Err(PersistentMapRejection::SemanticContract {
                message: "live resident flat map is not canonical at build",
            });
        }
        Self::flat_map_pair_position(map.pair_count, canonical_pair, |pair| {
            map.children
                .slots
                .get(pair * 2)
                .copied()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)
        })
    }

    fn flat_map_pair_position(
        pair_count: usize,
        canonical_pair: usize,
        mut key_at: impl FnMut(usize) -> Result<ExecutionWord, PersistentMapRejection>,
    ) -> Result<usize, PersistentMapRejection> {
        if canonical_pair >= pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        if pair_count <= 1
            || !matches!(
                key_at(canonical_pair)?
                    .decode()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
                DecodedExecutionWord::Atom(_)
            )
        {
            return Ok(canonical_pair);
        }
        // Physical Flat order differs from semantic order only in its atom run.
        let mut atom_start = None;
        let mut atom_end = 0;
        for pair in 0..pair_count {
            if matches!(
                key_at(pair)?
                    .decode()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
                DecodedExecutionWord::Atom(_)
            ) {
                atom_start.get_or_insert(pair);
                atom_end = pair + 1;
            } else if atom_start.is_some() {
                break;
            }
        }
        let start = atom_start.ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let count = atom_end - start;
        if count <= 1 {
            return Ok(canonical_pair);
        }
        const STACK_ATOMS: usize = 32;
        let mut stack = [None; STACK_ATOMS];
        let mut heap = Vec::new();
        let order = if count <= STACK_ATOMS {
            &mut stack[..count]
        } else {
            heap.try_reserve_exact(count)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "flat map atom order",
                })?;
            heap.resize(count, None);
            &mut heap[..]
        };
        for (offset, slot) in order.iter_mut().enumerate() {
            let pair = start + offset;
            let DecodedExecutionWord::Atom(index) = key_at(pair)?
                .decode()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            let entry = crate::atom_registry::resolve(index)
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?;
            *slot = Some((pair, entry));
        }
        order.sort_unstable_by(|left, right| {
            left.expect("the atom run is populated")
                .1
                .name()
                .cmp(right.expect("the atom run is populated").1.name())
        });
        Ok(order[canonical_pair - start]
            .expect("the atom run is populated")
            .0)
    }

    pub(super) fn flat_map_loader_field_word(
        map: &ResidentFlatMapDescriptor,
        index: usize,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
            return Err(PersistentMapRejection::SemanticContract {
                message: "live resident flat map is not canonical at build",
            });
        }
        let physical = if index < map.pair_count {
            index
                .checked_mul(2)
                .ok_or(PersistentMapRejection::CounterOverflow)?
        } else {
            index
                .checked_sub(map.pair_count)
                .and_then(|pair| pair.checked_mul(2))
                .and_then(|offset| offset.checked_add(1))
                .ok_or(PersistentMapRejection::CounterOverflow)?
        };
        map.children
            .slots
            .get(physical)
            .copied()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn flat_map_field_word(
        map: &ResidentFlatMapDescriptor,
        index: usize,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
            return Err(PersistentMapRejection::SemanticContract {
                message: "live resident flat map is not canonical at build",
            });
        }
        let total_fields = map
            .pair_count
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if index >= total_fields {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let (canonical_pair, is_value) = if index < map.pair_count {
            (index, false)
        } else {
            (index - map.pair_count, true)
        };
        let physical_pair = Self::flat_map_physical_pair(map, canonical_pair)?;
        let physical = physical_pair
            .checked_mul(2)
            .and_then(|offset| offset.checked_add(usize::from(is_value)))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        map.children
            .slots
            .get(physical)
            .copied()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn resident_field_word(
        &self,
        object: LiveResidentSemanticObject,
        index: usize,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        self.resident_field_word_order(object, index, false)
    }

    pub(super) fn resident_loader_field_word(
        &self,
        object: LiveResidentSemanticObject,
        index: usize,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        self.resident_field_word_order(object, index, true)
    }

    fn resident_field_word_order(
        &self,
        object: LiveResidentSemanticObject,
        index: usize,
        loader_order: bool,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        match object {
            LiveResidentSemanticObject::Direct { space, start } => {
                let (offset, count) = match self
                    .source
                    .start(space, start)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                {
                    DirectStartShape::Cons => (start, 2),
                    DirectStartShape::Boxed => {
                        let header = Self::direct_header(&self.source, space, start)?;
                        if header.kind() == ObjectKind::FlatMap {
                            let pair_count =
                                self.direct_flat_map_pair_count(space, start, header)?;
                            return self.direct_flat_map_field_word(
                                space,
                                start,
                                pair_count,
                                index,
                                loader_order,
                            );
                        }
                        if header.kind() == ObjectKind::HamtMap {
                            let view = DirectMapAllocationView::at(&self.source, space, start)
                                .map_err(map_direct_hamt_semantic_rejection)?
                                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                            let DirectMapAllocationKind::HamtHead { map_size, .. } = view.kind()
                            else {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            };
                            let field_count = map_size
                                .checked_mul(2)
                                .ok_or(PersistentMapRejection::CounterOverflow)?;
                            if index >= field_count {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            let (pair_index, value) = if index < map_size {
                                (index, false)
                            } else {
                                (index - map_size, true)
                            };
                            return self
                                .direct_hamt_pair(
                                    DirectHamtNodeRef::Process {
                                        space,
                                        start,
                                        kind: view.kind(),
                                    },
                                    pair_index,
                                )
                                .map(|pair| pair[usize::from(value)]);
                        }
                        if header.kind() != ObjectKind::Tuple {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        }
                        (
                            start + 1,
                            usize::try_from(header.payload_words())
                                .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                        )
                    }
                    DirectStartShape::Interior | DirectStartShape::Vacant => {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                };
                if index >= count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                self.source
                    .word(space, offset + index)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .decode_execution()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)
            }
            LiveResidentSemanticObject::LiteralArea {
                reference,
                generation,
            } => {
                let location = RelocationWordLocation::Root(reference.word_offset() as usize);
                let (area, root) = self.literal_area_object_source(reference, generation)?;
                match root.shape() {
                    FragmentObjectShape::Cons
                    | FragmentObjectShape::Tuple
                    | FragmentObjectShape::Fun => {
                        let first = match root.shape() {
                            FragmentObjectShape::Cons => 0,
                            FragmentObjectShape::Tuple => 1,
                            FragmentObjectShape::Fun => 1 + FRAGMENT_FUN_METADATA_WORDS,
                            _ => unreachable!("the outer match selected a sequence object"),
                        };
                        let physical = first
                            .checked_add(index)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        LiteralAreaObjectView::at(&self.source, reference, location)
                            .and_then(|view| {
                                view.public_value_at(physical, location)?
                                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
                            })
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                    }
                    FragmentObjectShape::NativeRecord => {
                        let record = area
                            .fragment_storage()
                            .native_record_projection(root)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        let word = record
                            .value(index)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        self.literal_area_execution_value(reference, word)
                    }
                    FragmentObjectShape::FlatMap => {
                        let kind = LiteralAreaMapAllocationView::public_value_kind(
                            &self.source,
                            reference,
                            location,
                        )
                        .map_err(map_direct_hamt_semantic_rejection)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let DirectMapAllocationKind::FlatMap { pair_count } = kind else {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        };
                        let field_count = pair_count
                            .checked_mul(2)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        if index >= field_count {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        }
                        let words = area
                            .object_words(root)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let (pair, is_value) = if loader_order {
                            if index < pair_count {
                                (index, false)
                            } else {
                                (index - pair_count, true)
                            }
                        } else if index < pair_count {
                            (
                                self.literal_area_flat_pair_position(
                                    area, root, pair_count, index, reference,
                                )?,
                                false,
                            )
                        } else {
                            (
                                self.literal_area_flat_pair_position(
                                    area,
                                    root,
                                    pair_count,
                                    index - pair_count,
                                    reference,
                                )?,
                                true,
                            )
                        };
                        let word = if is_value {
                            *words
                                .get(3 + pair)
                                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        } else {
                            let key_tuple_word = *words
                                .get(2)
                                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                            let key_tuple =
                                self.literal_area_execution_value(reference, key_tuple_word)?;
                            let SemanticValue::Object(LiveSemanticObject::Resident(keys)) =
                                self.word_value(key_tuple)?
                            else {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            };
                            return self.resident_loader_field_word(keys, pair);
                        };
                        self.literal_area_execution_value(reference, word)
                    }
                    FragmentObjectShape::HamtMap => {
                        let kind = LiteralAreaMapAllocationView::public_value_kind(
                            &self.source,
                            reference,
                            location,
                        )
                        .map_err(map_direct_hamt_semantic_rejection)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let DirectMapAllocationKind::HamtHead { map_size, .. } = kind else {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        };
                        let field_count = map_size
                            .checked_mul(2)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        if index >= field_count {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        }
                        let (pair_index, value) = if index < map_size {
                            (index, false)
                        } else {
                            (index - map_size, true)
                        };
                        let pair = self.direct_hamt_pair(
                            DirectHamtNodeRef::LiteralArea {
                                reference,
                                generation,
                                kind,
                            },
                            pair_index,
                        )?;
                        Ok(pair[usize::from(value)])
                    }
                    _ => Err(PersistentMapRejection::InvalidFragmentProjection),
                }
            }
            LiveResidentSemanticObject::Descriptor(reference) => match reference.kind {
                DescriptorRecordKind::ResidentFun => self
                    .owner
                    .project_fun_descriptor_in_source(reference, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .environment
                    .get(index)
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection),
                DescriptorRecordKind::ResidentFlatMap => {
                    let ResidentDescriptorView::FlatMap(map) = self
                        .owner
                        .project_descriptor_in_source(reference, Some(&self.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    if loader_order {
                        Self::flat_map_loader_field_word(map, index)
                    } else {
                        Self::flat_map_field_word(map, index)
                    }
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    let ResidentDescriptorView::NativeRecord(record) = self
                        .owner
                        .project_descriptor_in_source(reference, Some(&self.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    let definition = ResidentNativeRecordDefinition::new(
                        NativeRecordDefinitionSource::Live(&self.source),
                        record.definition(),
                        record.field_count(),
                    )
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    record
                        .values()
                        .get(
                            definition
                                .value_index(index)
                                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                        )
                        .copied()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)
                }
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            },
        }
    }

    fn direct_flat_map_pair_count(
        &self,
        space: DirectSpace,
        start: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<usize, PersistentMapRejection> {
        let payload = usize::try_from(header.payload_words())
            .map_err(|_| PersistentMapRejection::CounterOverflow)?;
        let pair_count = payload
            .checked_sub(2)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let stored_count = self
            .source
            .word(space, start + 1)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
            .raw();
        if u64::try_from(pair_count).ok() != Some(stored_count) {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let key_tuple_word = self
            .source
            .word(
                space,
                start
                    .checked_add(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
            .decode_execution()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
        if Self::direct_flat_map_keys_tuple_arity(&self.source, key_tuple_word)? != pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        Ok(pair_count)
    }

    pub(super) fn direct_flat_map_keys_tuple_arity(
        source: &LiveB5Source<'_>,
        key_tuple_word: ExecutionWord,
    ) -> Result<usize, PersistentMapRejection> {
        Ok(
            match key_tuple_word
                .decode()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
            {
                DecodedExecutionWord::EmptyTuple => 0,
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (keys_space, keys_start, _) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    if source
                        .start(keys_space, keys_start)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                        != DirectStartShape::Boxed
                    {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    let keys_header = Self::direct_header(source, keys_space, keys_start)?;
                    if keys_header.kind() != ObjectKind::Tuple {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    usize::try_from(keys_header.payload_words())
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Boxed =>
                {
                    let (_, area) = source
                        .literal_area_binding(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    let root = area
                        .resolve_external_root(reference)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    if root.shape() != FragmentObjectShape::Tuple
                        || area
                            .fragment_storage()
                            .is_private_map_allocation(root)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    area.object_words(root)
                        .and_then(|words| words.len().checked_sub(1))
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                }
                _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
            },
        )
    }

    fn direct_flat_map_field_word(
        &self,
        space: DirectSpace,
        start: usize,
        pair_count: usize,
        index: usize,
        loader_order: bool,
    ) -> Result<ExecutionWord, PersistentMapRejection> {
        let field_count = pair_count
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if index >= field_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let (pair, is_value) = if loader_order {
            if index < pair_count {
                (index, false)
            } else {
                (index - pair_count, true)
            }
        } else {
            let canonical_pair = if index < pair_count {
                index
            } else {
                index - pair_count
            };
            let physical_pair = Self::flat_map_pair_position(pair_count, canonical_pair, |pair| {
                self.direct_flat_map_field_word(space, start, pair_count, pair, true)
            })?;
            (physical_pair, index >= pair_count)
        };
        if is_value {
            return self
                .source
                .word(space, start + 3 + pair)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                .decode_execution()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord);
        }
        let keys = self
            .source
            .word(space, start + 2)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
            .decode_execution()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
        let SemanticValue::Object(LiveSemanticObject::Resident(keys)) = self.word_value(keys)?
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.resident_field_word(keys, pair)
    }

    fn object_loader_field_value(
        &self,
        object: LiveSemanticObject,
        index: usize,
    ) -> Result<SemanticValue<'_, LiveSemanticObject>, PersistentMapRejection> {
        match object {
            LiveSemanticObject::Resident(object) => {
                self.word_value(self.resident_loader_field_word(object, index)?)
            }
            LiveSemanticObject::Store { descriptor, object } => {
                let descriptor_ref = descriptor;
                let descriptor = self
                    .owner
                    .project_hamt_descriptor_in_source(descriptor, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                Ok(Self::wrap_store_value(
                    descriptor_ref,
                    semantic.object_loader_field_value_at(semantic_root, object, index)?,
                ))
            }
        }
    }
}

impl ExactMapKeySemanticSource for LiveRegionSemanticSource<'_> {
    type Object = LiveSemanticObject;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.word_value(self.root)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match object {
            LiveSemanticObject::Resident(object) => self.resident_object_header(object),
            LiveSemanticObject::Store { descriptor, object } => {
                let descriptor = self
                    .owner
                    .project_hamt_descriptor_in_source(descriptor, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                semantic.object_header_at(semantic_root, object)
            }
        }
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        match object {
            LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(reference))
                if reference.kind == DescriptorRecordKind::ResidentNativeRecord =>
            {
                let ResidentDescriptorView::NativeRecord(record) = self
                    .owner
                    .project_descriptor_in_source(reference, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                let definition = ResidentNativeRecordDefinition::new(
                    NativeRecordDefinitionSource::Live(&self.source),
                    record.definition(),
                    record.field_count(),
                )
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                definition
                    .field_name(index)
                    .map(|name| name.atom().as_str())
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)
            }
            LiveSemanticObject::Resident(LiveResidentSemanticObject::LiteralArea {
                reference,
                generation,
            }) => {
                let (area, root) = self.literal_area_object_source(reference, generation)?;
                let record = area
                    .fragment_storage()
                    .native_record_projection(root)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                record
                    .field_name_str(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)
            }
            LiveSemanticObject::Store { descriptor, object } => {
                let descriptor = self
                    .owner
                    .project_hamt_descriptor_in_source(descriptor, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                semantic.native_record_field_name_at(semantic_root, object, index)
            }
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match object {
            LiveSemanticObject::Resident(object) => {
                self.word_value(self.resident_field_word(object, index)?)
            }
            LiveSemanticObject::Store { descriptor, object } => {
                let descriptor_ref = descriptor;
                let descriptor = self
                    .owner
                    .project_hamt_descriptor_in_source(descriptor, Some(&self.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                Ok(Self::wrap_store_value(
                    descriptor_ref,
                    semantic.object_field_value_at(semantic_root, object, index)?,
                ))
            }
        }
    }

    fn visit_map_pairs<'source, Visit>(
        &'source self,
        object: Self::Object,
        pair_count: usize,
        visit: &mut Visit,
    ) -> Result<bool, PersistentMapRejection>
    where
        Visit: FnMut(
            usize,
            SemanticValue<'source, Self::Object>,
            SemanticValue<'source, Self::Object>,
        ) -> Result<bool, PersistentMapRejection>,
    {
        if let Some((root, map_size)) = self.direct_hamt_root(object)? {
            if map_size != pair_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            let mut cursor = DirectHamtPairCursor::new(pair_count);
            let mut pair = 0usize;
            while let Some([key, value]) = cursor
                .next_pair(&self.source, root)
                .map_err(map_direct_hamt_semantic_rejection)?
            {
                if !visit(pair, self.word_value(key)?, self.word_value(value)?)? {
                    return Ok(false);
                }
                pair = pair
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
            if pair != pair_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            return Ok(true);
        }
        for pair in 0..pair_count {
            let value_index = pair
                .checked_add(pair_count)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if !visit(
                pair,
                self.object_field_value(object, pair)?,
                self.object_field_value(object, value_index)?,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        let Some((root, map_size)) = self.direct_hamt_root(object)? else {
            return Ok(None);
        };
        Ok(Some(Self::direct_hamt_hash_node(object, root, map_size)))
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        self.direct_hamt_hash_child(node, index)
    }

    fn object_field_magic_resource(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        match object {
            LiveSemanticObject::Resident(object) => {
                let word = self.resident_field_word(object, index)?;
                match word
                    .decode()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
                {
                    DecodedExecutionWord::External(reference) => {
                        if let Some((_, area, root)) = self.literal_area_binding(reference)? {
                            if let Ok(projection) = area.joined_magic_projection(root)
                                && let Some(resource) =
                                    projection.payload.downcast_ref::<ResourceRef>()
                            {
                                return Ok(Some(SemanticResourceIdentity::Borrowed(resource)));
                            }
                            return Ok(None);
                        }
                        let (_, projected) = self.qualified_descriptor_view(reference)?;
                        if let Ok(ResidentDescriptorView::MagicRef(value)) = projected
                            && let Some(resource) = value.payload.downcast_ref::<ResourceRef>()
                        {
                            return Ok(Some(SemanticResourceIdentity::Borrowed(resource)));
                        }
                        Ok(None)
                    }
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }
}

impl SemanticBinarySource for LiveRegionSemanticSource<'_> {
    fn chunk_bits(&self, token: u64, start: u64) -> Option<(u64, u8)> {
        let space = if token & 1 == 0 {
            DirectSpace::Young
        } else {
            DirectSpace::Old
        };
        let object_start = usize::try_from(token >> 1).ok()?;
        let header = Self::direct_header(&self.source, space, object_start).ok()?;
        let window = self
            .source
            .validate_binary_window(space, object_start, header)
            .ok()?;
        // Leased windows use the borrowed semantic byte view. This source
        // token is constructed only for inline resident payloads.
        if window.bit_start.is_some() || start >= window.bit_len {
            return None;
        }
        let width = u8::try_from((window.bit_len - start).min(64)).ok()?;
        if width == 64 && start.is_multiple_of(64) {
            let word = self
                .source
                .word(
                    space,
                    object_start
                        .checked_add(3)?
                        .checked_add(usize::try_from(start / 64).ok()?)?,
                )
                .ok()?;
            return Some((word.raw(), width));
        }
        let mut chunk = 0_u64;
        for offset in 0..u64::from(width) {
            let absolute = start.checked_add(offset)?;
            let word = self
                .source
                .word(
                    space,
                    object_start
                        .checked_add(3)?
                        .checked_add(usize::try_from(absolute / 64).ok()?)?,
                )
                .ok()?
                .raw();
            let bit = (word >> (63 - (absolute % 64))) & 1;
            chunk |= bit << (63 - offset);
        }
        Some((chunk, width))
    }
}

impl<'source> SocketMessageSource<'source> {
    pub(super) fn word_value(
        &self,
        word: ExecutionWord,
    ) -> Result<SemanticValue<'_, SocketMessageObject<'source>>, PersistentMapRejection> {
        if let DecodedExecutionWord::External(reference) = word
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        {
            if let Some(value) = self.live.literal_area_value(reference)? {
                return Ok(match value {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(SocketMessageObject::Live(object))
                    }
                });
            }
            let qualified = LiveRegionSemanticSource::qualified_descriptor(
                self.live.owner,
                &self.live.source,
                reference,
            )?;
            if qualified.kind == DescriptorRecordKind::HamtMap {
                self.live
                    .owner
                    .project_hamt_descriptor(qualified)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                return Ok(SemanticValue::Object(SocketMessageObject::Live(
                    LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(qualified)),
                )));
            }
        }
        Ok(match self.live.word_value(word)? {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(SocketMessageObject::Live(object))
            }
        })
    }

    pub(super) fn origin_value(
        &self,
        descriptor: &HamtDescriptor,
        token: ResidentMapOriginToken,
        role: ResidentMapOriginRole,
    ) -> Result<SemanticValue<'_, SocketMessageObject<'source>>, PersistentMapRejection> {
        let qualified = self
            .live
            .source
            .qualify_resident_map_origin(descriptor, token, role, RelocationWordLocation::Root(0))
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        self.word_value(
            qualified
                .descriptor
                .child(qualified.offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
        )
    }

    pub(super) fn persistent_value(
        &self,
        root: &'source PersistentRoot,
    ) -> Result<SemanticValue<'_, SocketMessageObject<'source>>, PersistentMapRejection> {
        Ok(match socket_persistent_root_value(root)? {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(SocketMessageObject::Persistent(object))
            }
        })
    }
}

impl<'source> ExactMapKeySemanticSource for SocketMessageSource<'source> {
    type Object = SocketMessageObject<'source>;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.word_value(self.live.root)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match object {
            SocketMessageObject::Live(object) => self.live.object_header(object),
            SocketMessageObject::Persistent(object) => socket_persistent_header(object),
        }
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        match object {
            SocketMessageObject::Live(object) => self.live.native_record_field_name(object, index),
            SocketMessageObject::Persistent(object) => {
                socket_persistent_native_field(object, index)
            }
        }
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<
        Option<crate::otp_hamt::OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>,
        PersistentMapRejection,
    > {
        match object {
            SocketMessageObject::Persistent(SocketPersistentObject::Map(store)) => {
                Ok(store.semantic_hash_root_node())
            }
            SocketMessageObject::Live(LiveSemanticObject::Store { descriptor, object }) => {
                let descriptor = self
                    .live
                    .owner
                    .project_hamt_descriptor_in_source(descriptor, Some(&self.live.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (forest, root) = descriptor.detached_semantic()?;
                forest.map_hash_node_at(root, object)
            }
            SocketMessageObject::Live(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            )) if reference.kind == DescriptorRecordKind::HamtMap => {
                let descriptor = self
                    .live
                    .owner
                    .project_hamt_descriptor_in_source(reference, Some(&self.live.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(
                    matches!(descriptor.semantic, HamtSemanticAuthority::Detached { .. })
                        .then(|| descriptor.store.semantic_hash_root_node())
                        .flatten(),
                )
            }
            _ => Ok(None),
        }
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        if let SocketMessageObject::Live(LiveSemanticObject::Store { descriptor, object }) = map {
            let descriptor_ref = descriptor;
            let descriptor = self
                .live
                .owner
                .project_hamt_descriptor_in_source(descriptor, Some(&self.live.source))
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let (forest, root) = descriptor.detached_semantic()?;
            return Ok(
                match forest.map_hash_entry_at(root, object, path, index, role)? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => SemanticValue::Object(
                        SocketMessageObject::Live(LiveSemanticObject::Store {
                            descriptor: descriptor_ref,
                            object,
                        }),
                    ),
                },
            );
        }
        let store = match map {
            SocketMessageObject::Persistent(SocketPersistentObject::Map(store)) => store,
            SocketMessageObject::Live(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            )) if reference.kind == DescriptorRecordKind::HamtMap => {
                let descriptor = self
                    .live
                    .owner
                    .project_hamt_descriptor_in_source(reference, Some(&self.live.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                descriptor.detached_semantic()?;
                &descriptor.store
            }
            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
        };
        let node = path.resolve(
            store
                .semantic_hash_root_node()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
        )?;
        let Some(crate::otp_hamt::OtpHamtHashChild::Entry(entry)) = node.child(index) else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let root = match role {
            OtpHashEntryRole::Key => entry.key(),
            OtpHashEntryRole::Value => entry.value(),
        };
        Ok(match socket_persistent_root_value(root)? {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(SocketMessageObject::Persistent(object))
            }
        })
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        match object {
            SocketMessageObject::Live(object) => Ok(self
                .live
                .resident_map_hash_node(object)?
                .map(|node| node.map_object(SocketMessageObject::Live))),
            SocketMessageObject::Persistent(SocketPersistentObject::Fragment {
                root,
                resolved,
            }) if resolved.shape() == FragmentObjectShape::HamtMap => {
                Ok(Some(fragment_hamt_hash_node(
                    object,
                    socket_persistent_fragment_backing(root)?,
                    resolved,
                    [0; 16],
                    0,
                )?))
            }
            SocketMessageObject::Persistent(_) => Ok(None),
        }
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        match node.object() {
            SocketMessageObject::Live(object) => match self
                .live
                .resident_map_hash_child(node.map_object(|_| object), index)?
            {
                ResidentMapHashChild::Node(child) => Ok(ResidentMapHashChild::Node(
                    child.map_object(SocketMessageObject::Live),
                )),
                ResidentMapHashChild::Entry { key, value } => {
                    let wrap = |value| match value {
                        SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                        SemanticValue::Object(object) => {
                            SemanticValue::Object(SocketMessageObject::Live(object))
                        }
                    };
                    Ok(ResidentMapHashChild::Entry {
                        key: wrap(key),
                        value: wrap(value),
                    })
                }
            },
            SocketMessageObject::Persistent(SocketPersistentObject::Fragment {
                root,
                resolved,
            }) => {
                let backing = socket_persistent_fragment_backing(root)?;
                let depth = usize::from(node.depth());
                if depth > 16 || index >= node.child_count() {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let mut current = resolved;
                for &ordinal in &node.path()[..depth] {
                    current = backing
                        .structural_hamt_child(current, usize::from(ordinal))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                }
                let checked = fragment_hamt_hash_node(
                    node.object(),
                    backing,
                    current,
                    node.path(),
                    node.depth(),
                )?;
                if !hash_node_tag_matches(checked.tag(), node.tag())
                    || checked.child_count() != node.child_count()
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let child = backing
                    .structural_hamt_child(current, index)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let projection = backing
                    .structural_hamt_node(child)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if projection.kind == FragmentStructuralHamtNodeKind::Leaf {
                    let [key, value] = projection.children else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    let wrap = |value| match value {
                        SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                        SemanticValue::Object(object) => {
                            SemanticValue::Object(SocketMessageObject::Persistent(object))
                        }
                    };
                    return Ok(ResidentMapHashChild::Entry {
                        key: wrap(socket_persistent_fragment_word(root, *key)?),
                        value: wrap(socket_persistent_fragment_word(root, *value)?),
                    });
                }
                let child_depth = depth
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                if child_depth > 16 {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let mut path = node.path();
                path[depth] =
                    u8::try_from(index).map_err(|_| PersistentMapRejection::CounterOverflow)?;
                Ok(ResidentMapHashChild::Node(fragment_hamt_hash_node(
                    node.object(),
                    backing,
                    child,
                    path,
                    u8::try_from(child_depth)
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                )?))
            }
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match object {
            SocketMessageObject::Persistent(object) => {
                Ok(match socket_persistent_field(object, index)? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(SocketMessageObject::Persistent(object))
                    }
                })
            }
            SocketMessageObject::Live(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            )) if reference.kind == DescriptorRecordKind::HamtMap => {
                let descriptor = self
                    .live
                    .owner
                    .project_hamt_descriptor(reference)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if matches!(descriptor.semantic, HamtSemanticAuthority::Detached { .. }) {
                    let (forest, root) = descriptor.detached_semantic()?;
                    let SemanticValue::Object(map) = forest.root_value_at(root)? else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    return Ok(match forest.object_field_value_at(root, map, index)? {
                        SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                        SemanticValue::Object(object) => SemanticValue::Object(
                            SocketMessageObject::Live(LiveSemanticObject::Store {
                                descriptor: reference,
                                object,
                            }),
                        ),
                    });
                }
                let count = descriptor.logical_len()?;
                if index
                    >= count
                        .checked_mul(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let pair = index % count;
                let base_count = descriptor.store.len();
                if pair < base_count {
                    let mut checkpoint = PersistentMapSnapshotCheckpoint::Initial;
                    for selected_pair in 0..=pair {
                        match descriptor.store.representation_snapshot_borrowed_entry(
                            checkpoint,
                            PersistentMapSnapshotDirection::Forward,
                        )? {
                            PersistentMapSnapshotBorrowedSelection::Selected {
                                key,
                                value,
                                next_checkpoint,
                                ..
                            } => {
                                if selected_pair == pair {
                                    return self.persistent_value(if index < count {
                                        key
                                    } else {
                                        value
                                    });
                                }
                                checkpoint = next_checkpoint;
                            }
                            PersistentMapSnapshotBorrowedSelection::End { .. } => {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                        }
                    }
                    Err(PersistentMapRejection::InvalidFragmentProjection)
                } else {
                    let entry = descriptor
                        .origins
                        .entries()
                        .nth(pair - base_count)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let (token, role) = if index < count {
                        (*entry.key(), ResidentMapOriginRole::Key)
                    } else {
                        (*entry.value(), ResidentMapOriginRole::Value)
                    };
                    self.origin_value(descriptor, token, role)
                }
            }
            SocketMessageObject::Live(LiveSemanticObject::Resident(object)) => {
                self.word_value(self.live.resident_field_word(object, index)?)
            }
            SocketMessageObject::Live(object) => {
                Ok(match self.live.object_field_value(object, index)? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(SocketMessageObject::Live(object))
                    }
                })
            }
        }
    }

    fn visit_map_pairs<'borrow, Visit>(
        &'borrow self,
        object: Self::Object,
        pair_count: usize,
        visit: &mut Visit,
    ) -> Result<bool, PersistentMapRejection>
    where
        Visit: FnMut(
            usize,
            SemanticValue<'borrow, Self::Object>,
            SemanticValue<'borrow, Self::Object>,
        ) -> Result<bool, PersistentMapRejection>,
    {
        match object {
            SocketMessageObject::Live(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            )) if reference.kind == DescriptorRecordKind::HamtMap => {
                let descriptor = self
                    .live
                    .owner
                    .project_hamt_descriptor(reference)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if descriptor.logical_len()? != pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let base_count = descriptor.store.len();
                let mut pair = 0usize;
                let mut checkpoint = PersistentMapSnapshotCheckpoint::Initial;
                for _ in 0..base_count {
                    let PersistentMapSnapshotBorrowedSelection::Selected {
                        key,
                        value,
                        next_checkpoint,
                        ..
                    } = descriptor.store.representation_snapshot_borrowed_entry(
                        checkpoint,
                        PersistentMapSnapshotDirection::Forward,
                    )?
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    if !visit(
                        pair,
                        self.persistent_value(key)?,
                        self.persistent_value(value)?,
                    )? {
                        return Ok(false);
                    }
                    pair = pair
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    checkpoint = next_checkpoint;
                }
                if !matches!(
                    descriptor.store.representation_snapshot_borrowed_entry(
                        checkpoint,
                        PersistentMapSnapshotDirection::Forward,
                    )?,
                    PersistentMapSnapshotBorrowedSelection::End { .. }
                ) {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                for entry in descriptor.origins.entries() {
                    if !visit(
                        pair,
                        self.origin_value(descriptor, *entry.key(), ResidentMapOriginRole::Key)?,
                        self.origin_value(
                            descriptor,
                            *entry.value(),
                            ResidentMapOriginRole::Value,
                        )?,
                    )? {
                        return Ok(false);
                    }
                    pair = pair
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                }
                if pair != pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(true)
            }
            SocketMessageObject::Live(object) => {
                self.live
                    .visit_map_pairs(object, pair_count, &mut |pair, key, value| {
                        let wrap = |value| match value {
                            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                            SemanticValue::Object(object) => {
                                SemanticValue::Object(SocketMessageObject::Live(object))
                            }
                        };
                        visit(pair, wrap(key), wrap(value))
                    })
            }
            SocketMessageObject::Persistent(SocketPersistentObject::Map(store)) => {
                if store.len() != pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let mut checkpoint = PersistentMapSnapshotCheckpoint::Initial;
                for pair in 0..pair_count {
                    let PersistentMapSnapshotBorrowedSelection::Selected {
                        key,
                        value,
                        next_checkpoint,
                        ..
                    } = store.representation_snapshot_borrowed_entry(
                        checkpoint,
                        PersistentMapSnapshotDirection::Forward,
                    )?
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    if !visit(
                        pair,
                        self.persistent_value(key)?,
                        self.persistent_value(value)?,
                    )? {
                        return Ok(false);
                    }
                    checkpoint = next_checkpoint;
                }
                if !matches!(
                    store.representation_snapshot_borrowed_entry(
                        checkpoint,
                        PersistentMapSnapshotDirection::Forward,
                    )?,
                    PersistentMapSnapshotBorrowedSelection::End { .. }
                ) {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(true)
            }
            SocketMessageObject::Persistent(object) => {
                for pair in 0..pair_count {
                    let value_index = pair
                        .checked_add(pair_count)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    let wrap = |value| match value {
                        SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                        SemanticValue::Object(object) => {
                            SemanticValue::Object(SocketMessageObject::Persistent(object))
                        }
                    };
                    if !visit(
                        pair,
                        wrap(socket_persistent_field(object, pair)?),
                        wrap(socket_persistent_field(object, value_index)?),
                    )? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    fn object_field_magic_resource(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        match object {
            SocketMessageObject::Live(object) => {
                self.live.object_field_magic_resource(object, index)
            }
            SocketMessageObject::Persistent(_) => Ok(None),
        }
    }
}

impl<'source> RootedLiveRegionSemanticSource<'source> {
    pub(super) fn new(
        owner: &'source RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'source>,
        root_role: usize,
        identities: &'source HashMap<LiveSemanticObject, usize>,
        map_schedules: &'source [PreparedMapUpdateResidentMapSchedule],
        map_schedule_indices: &'source HashMap<usize, usize>,
    ) -> Result<Self, PersistentMapRejection> {
        let word = roots
            .word(root_role)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(Self {
            source: LiveRegionSemanticSource::new(owner, word)?,
            roots,
            root_role,
            identities,
            map_schedules,
            map_schedule_indices,
        })
    }

    pub(super) fn from_open_source(
        owner: &'source RegionSetOwner,
        opened: (&'source LiveB5Source<'source>, &(erly_symbols::Atom, u32)),
        roots: PreparedMapUpdateResidentRootSet<'source>,
        root_role: usize,
        identities: &'source HashMap<LiveSemanticObject, usize>,
        map_schedules: &'source [PreparedMapUpdateResidentMapSchedule],
        map_schedule_indices: &'source HashMap<usize, usize>,
    ) -> Result<Self, PersistentMapRejection> {
        let (source, wire_identity) = opened;
        let word = roots
            .word(root_role)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(Self {
            source: LiveRegionSemanticSource {
                owner,
                source: LiveRegionSemanticStorage::Borrowed(source),
                root: word,

                wire_identity: std::cell::OnceCell::from(Ok(wire_identity.clone())),
            },
            roots,
            root_role,
            identities,
            map_schedules,
            map_schedule_indices,
        })
    }

    fn live_root_value(
        &self,
        role: usize,
    ) -> Result<SemanticValue<'_, LiveSemanticObject>, PersistentMapRejection> {
        self.source.word_value(
            self.roots
                .word(role)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
        )
    }

    fn live_root_object(&self, role: usize) -> Result<LiveSemanticObject, PersistentMapRejection> {
        let SemanticValue::Object(object) = self.live_root_value(role)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        Ok(object)
    }

    fn canonical_role(&self, object: LiveSemanticObject) -> Result<usize, PersistentMapRejection> {
        self.identities
            .get(&object)
            .copied()
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "resident semantic object lacks a canonical rooted role",
            })
    }

    fn wrap_root_value(
        &self,
        role: usize,
    ) -> Result<SemanticValue<'_, PreparedLexicalSemanticObjectLocus>, PersistentMapRejection> {
        match self.live_root_value(role)? {
            SemanticValue::Scalar(scalar) => Ok(SemanticValue::Scalar(scalar)),
            SemanticValue::Object(object) => Ok(SemanticValue::Object(
                PreparedLexicalSemanticObjectLocus::RootedResident(self.canonical_role(object)?),
            )),
        }
    }

    fn live_store_object(
        &self,
        role: usize,
        object: PreparedSemanticObject,
    ) -> Result<LiveSemanticObject, PersistentMapRejection> {
        let LiveSemanticObject::Store { descriptor, .. } = self.live_root_object(role)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        Ok(LiveSemanticObject::Store { descriptor, object })
    }

    fn hybrid_base_source(
        &self,
        role: usize,
        pair: usize,
        side: PreparedMapUpdateHybridEntrySide,
    ) -> Result<
        crate::execution_word::persistent_map_store::PreparedSemanticSource<'_>,
        PersistentMapRejection,
    > {
        let word = self
            .roots
            .word(role)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let descriptor = self
            .source
            .owner
            .map_update_hamt_descriptor(word)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let schedule = self
            .map_schedule_indices
            .get(&role)
            .and_then(|index| self.map_schedules.get(*index))
            .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .filter(|schedule| {
                schedule.parent_role == role
                    && schedule.version.matches(descriptor)
                    && schedule.state.entries_are_projectable()
            })
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let PreparedMapUpdateHybridEntryCheckpoint::Base(checkpoint) = schedule
            .entries
            .get(pair)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .checkpoint
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let selection = descriptor.store.representation_snapshot_borrowed_entry(
            checkpoint,
            PersistentMapSnapshotDirection::Forward,
        )?;
        let PersistentMapSnapshotBorrowedSelection::Selected {
            key,
            value,
            checkpoint: observed,
            ..
        } = selection
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        if observed != checkpoint {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let root = match side {
            PreparedMapUpdateHybridEntrySide::Key => key,
            PreparedMapUpdateHybridEntrySide::Value => value,
        };
        schedule
            .bindings
            .prepared_source(descriptor.semantic_plan(), root)
    }

    fn wrap_hybrid_base_value<'value>(
        role: usize,
        pair: usize,
        side: PreparedMapUpdateHybridEntrySide,
        value: SemanticValue<'value, PreparedSemanticObject>,
    ) -> SemanticValue<'value, PreparedLexicalSemanticObjectLocus> {
        match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::HybridBase {
                    role,
                    pair,
                    side,
                    object,
                })
            }
        }
    }

    fn wrap_rooted_store_value<'value>(
        role: usize,
        value: SemanticValue<'value, PreparedSemanticObject>,
    ) -> SemanticValue<'value, PreparedLexicalSemanticObjectLocus> {
        match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::RootedStore {
                    role,
                    object,
                })
            }
        }
    }

    fn wrap_child_value<'value>(
        &'value self,
        parent_role: usize,
        value: SemanticValue<'value, LiveSemanticObject>,
    ) -> Result<SemanticValue<'value, PreparedLexicalSemanticObjectLocus>, PersistentMapRejection>
    {
        match value {
            SemanticValue::Scalar(scalar) => Ok(SemanticValue::Scalar(scalar)),
            SemanticValue::Object(object @ LiveSemanticObject::Resident(_)) => Ok(
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::RootedResident(
                    self.canonical_role(object)?,
                )),
            ),
            SemanticValue::Object(LiveSemanticObject::Store { object, .. }) => Ok(
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::RootedStore {
                    role: parent_role,
                    object,
                }),
            ),
        }
    }

    pub(super) fn resident_map_hash_node(
        &self,
        object: PreparedLexicalSemanticObjectLocus,
    ) -> Result<
        Option<ResidentMapHashNode<PreparedLexicalSemanticObjectLocus>>,
        PersistentMapRejection,
    > {
        let PreparedLexicalSemanticObjectLocus::RootedResident(role) = object else {
            return Ok(None);
        };
        let live = self.live_root_object(role)?;
        Ok(self
            .source
            .resident_map_hash_node(live)?
            .map(|node| node.map_object(|_| object)))
    }

    pub(super) fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<PreparedLexicalSemanticObjectLocus>,
        index: usize,
    ) -> Result<
        ResidentMapHashChild<'borrow, PreparedLexicalSemanticObjectLocus>,
        PersistentMapRejection,
    > {
        let PreparedLexicalSemanticObjectLocus::RootedResident(role) = node.object() else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let live = self.live_root_object(role)?;
        match self
            .source
            .resident_map_hash_child(node.map_object(|_| live), index)?
        {
            ResidentMapHashChild::Node(child) => {
                Ok(ResidentMapHashChild::Node(child.map_object(|_| {
                    PreparedLexicalSemanticObjectLocus::RootedResident(role)
                })))
            }
            ResidentMapHashChild::Entry { key, value } => Ok(ResidentMapHashChild::Entry {
                key: self.wrap_child_value(role, key)?,
                value: self.wrap_child_value(role, value)?,
            }),
        }
    }

    pub(super) fn resident_map_hash_child_kind(
        &self,
        node: ResidentMapHashNode<PreparedLexicalSemanticObjectLocus>,
        index: usize,
    ) -> Result<ResidentMapHashChildKind<PreparedLexicalSemanticObjectLocus>, PersistentMapRejection>
    {
        let PreparedLexicalSemanticObjectLocus::RootedResident(role) = node.object() else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let live = self.live_root_object(role)?;
        Ok(
            match self
                .source
                .resident_map_hash_child(node.map_object(|_| live), index)?
            {
                ResidentMapHashChild::Node(child) => ResidentMapHashChildKind::Node(
                    child.map_object(|_| PreparedLexicalSemanticObjectLocus::RootedResident(role)),
                ),
                ResidentMapHashChild::Entry { .. } => ResidentMapHashChildKind::Entry,
            },
        )
    }

    pub(super) fn value(
        &self,
        locus: PreparedLexicalSemanticValueLocus,
    ) -> Result<SemanticValue<'_, PreparedLexicalSemanticObjectLocus>, PersistentMapRejection> {
        match locus {
            PreparedLexicalSemanticValueLocus::DirectHamtScalar {
                parent_role,
                pair_count,
                checkpoint,
                side,
            } => {
                let object = self.live_root_object(parent_role)?;
                let (root, count) = self
                    .source
                    .direct_hamt_root(object)?
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if count != pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let pair = checkpoint
                    .pair(&self.source.source, root, count)
                    .map_err(map_direct_hamt_semantic_rejection)?;
                let word = pair[match side {
                    PreparedMapUpdateHybridEntrySide::Key => 0,
                    PreparedMapUpdateHybridEntrySide::Value => 1,
                }];
                match self.source.word_value(word)? {
                    SemanticValue::Scalar(scalar) => Ok(SemanticValue::Scalar(scalar)),
                    SemanticValue::Object(_) => {
                        Err(PersistentMapRejection::InvalidFragmentProjection)
                    }
                }
            }
            PreparedLexicalSemanticValueLocus::Root => self.wrap_root_value(self.root_role),
            PreparedLexicalSemanticValueLocus::RootedRole(role) => self.wrap_root_value(role),
            PreparedLexicalSemanticValueLocus::HybridBaseRoot {
                parent_role,
                pair,
                side,
            } => self
                .hybrid_base_source(parent_role, pair, side)?
                .root_value_borrowed()
                .map(|value| Self::wrap_hybrid_base_value(parent_role, pair, side, value)),
            PreparedLexicalSemanticValueLocus::Child {
                object: PreparedLexicalSemanticObjectLocus::RootedResident(role),
                index,
            } => {
                let word = self
                    .roots
                    .word(role)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.wrap_child_value(role, self.source.rooted_object_field_value(word, index)?)
            }
            PreparedLexicalSemanticValueLocus::Child {
                object: PreparedLexicalSemanticObjectLocus::RootedStore { role, object },
                index,
            } => self.wrap_child_value(
                role,
                self.source
                    .object_field_value(self.live_store_object(role, object)?, index)?,
            ),
            PreparedLexicalSemanticValueLocus::Child {
                object:
                    PreparedLexicalSemanticObjectLocus::HybridBase {
                        role,
                        pair,
                        side,
                        object,
                    },
                index,
            } => self
                .hybrid_base_source(role, pair, side)?
                .object_field_value_borrowed(object, index)
                .map(|value| Self::wrap_hybrid_base_value(role, pair, side, value)),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    pub(super) fn rooted_object_field_small_byte(
        &self,
        role: usize,
        index: usize,
    ) -> Result<Option<u8>, PersistentMapRejection> {
        let word = self
            .roots
            .word(role)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(match self.source.rooted_object_field_value(word, index)? {
            SemanticValue::Scalar(SemanticScalar::Small(small))
                if (0..=255).contains(&small.value()) =>
            {
                Some(small.value() as u8)
            }
            _ => None,
        })
    }

    pub(super) fn loader_value(
        &self,
        locus: PreparedLexicalSemanticValueLocus,
    ) -> Result<SemanticValue<'_, PreparedLexicalSemanticObjectLocus>, PersistentMapRejection> {
        match locus {
            PreparedLexicalSemanticValueLocus::Child {
                object: PreparedLexicalSemanticObjectLocus::RootedResident(role),
                index,
            } => {
                let word = self
                    .roots
                    .word(role)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.wrap_child_value(
                    role,
                    self.source.rooted_object_loader_field_value(word, index)?,
                )
            }
            PreparedLexicalSemanticValueLocus::Child {
                object: PreparedLexicalSemanticObjectLocus::RootedStore { role, object },
                index,
            } => {
                let LiveSemanticObject::Store { descriptor, .. } = self.live_root_object(role)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                let descriptor = self
                    .source
                    .owner
                    .project_hamt_descriptor(descriptor)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                semantic
                    .object_loader_field_value_at(semantic_root, object, index)
                    .map(|value| Self::wrap_rooted_store_value(role, value))
            }
            PreparedLexicalSemanticValueLocus::Child {
                object:
                    PreparedLexicalSemanticObjectLocus::HybridBase {
                        role,
                        pair,
                        side,
                        object,
                    },
                index,
            } => self
                .hybrid_base_source(role, pair, side)?
                .object_loader_field_value_borrowed(object, index)
                .map(|value| Self::wrap_hybrid_base_value(role, pair, side, value)),
            _ => self.value(locus),
        }
    }

    pub(super) fn object_header(
        &self,
        object: PreparedLexicalSemanticObjectLocus,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match object {
            PreparedLexicalSemanticObjectLocus::RootedResident(role) => {
                self.source.object_header(self.live_root_object(role)?)
            }
            PreparedLexicalSemanticObjectLocus::RootedStore { role, object } => self
                .source
                .object_header(self.live_store_object(role, object)?),
            PreparedLexicalSemanticObjectLocus::HybridBase {
                role,
                pair,
                side,
                object,
            } => self
                .hybrid_base_source(role, pair, side)?
                .object_header_borrowed(object),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    pub(super) fn native_record_field_name(
        &self,
        object: PreparedLexicalSemanticObjectLocus,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        match object {
            PreparedLexicalSemanticObjectLocus::RootedResident(role) => self
                .source
                .native_record_field_name(self.live_root_object(role)?, index),
            PreparedLexicalSemanticObjectLocus::RootedStore { role, object } => self
                .source
                .native_record_field_name(self.live_store_object(role, object)?, index),
            PreparedLexicalSemanticObjectLocus::HybridBase {
                role,
                pair,
                side,
                object,
            } => self
                .hybrid_base_source(role, pair, side)?
                .native_record_field_name_borrowed(object, index),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    pub(super) fn prepare_get_map_elements_value_selection(
        &self,
        map: PreparedLexicalSemanticObjectLocus,
        pair: usize,
        pair_count: usize,
    ) -> Result<PreparedGetMapElementsValueSelection, PersistentMapRejection> {
        let PreparedLexicalSemanticObjectLocus::RootedResident(role) = map else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        match self.live_root_object(role)? {
            LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(reference))
                if reference.kind == DescriptorRecordKind::ResidentFlatMap =>
            {
                let ResidentDescriptorView::FlatMap(flat) = self
                    .source
                    .owner
                    .project_descriptor_in_source(reference, Some(&self.source.source))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                if flat.pair_count != pair_count || pair >= pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let value_field = pair_count
                    .checked_add(pair)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let word = LiveRegionSemanticSource::flat_map_field_word(flat, value_field)?;
                let pin = self
                    .source
                    .owner
                    .with_owner_term_ref(word, |term| term.pin())
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(PreparedGetMapElementsValueSelection::Resident(pin))
            }
            LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(reference))
                if reference.kind == DescriptorRecordKind::HamtMap =>
            {
                let descriptor = self
                    .source
                    .owner
                    .project_hamt_descriptor(reference)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let schedule = self
                    .map_schedule_indices
                    .get(&role)
                    .and_then(|index| self.map_schedules.get(*index))
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                    .filter(|schedule| {
                        schedule.parent_role == role
                            && schedule.version.matches(descriptor)
                            && matches!(
                                schedule.state,
                                PreparedMapUpdateHybridScheduleState::ReadyOrdered
                                    | PreparedMapUpdateHybridScheduleState::ReadyUnordered
                            )
                            && schedule.entries.len() == pair_count
                    })
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let entry = schedule
                    .entries
                    .get(pair)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                match entry.checkpoint {
                    PreparedMapUpdateHybridEntryCheckpoint::Base(checkpoint) => {
                        let selected = descriptor.store.prepare_representation_snapshot_import(
                            checkpoint,
                            PersistentMapSnapshotDirection::Forward,
                            PersistentMapSnapshotRole::Value,
                        )?;
                        let PersistentMapSnapshotSelection::Selected {
                            import: PersistentMapSnapshotImport::Value(value),
                            ..
                        } = selected
                        else {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        };
                        Ok(PreparedGetMapElementsValueSelection::Imported(value))
                    }
                    PreparedMapUpdateHybridEntryCheckpoint::Overlay(checkpoint) => {
                        let entry = descriptor
                            .origins
                            .map
                            .entry_from_checkpoint(checkpoint)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        let live = LiveB5Source::open_region_set_detach(self.source.owner)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        let qualified = live
                            .qualify_resident_map_origin(
                                descriptor,
                                *entry.value(),
                                ResidentMapOriginRole::Value,
                                RelocationWordLocation::Root(0),
                            )
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        let word = qualified
                            .descriptor
                            .child(qualified.offset)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let pin = self
                            .source
                            .owner
                            .with_owner_term_ref(word, |term| term.pin())
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        Ok(PreparedGetMapElementsValueSelection::Resident(pin))
                    }
                }
            }
            LiveSemanticObject::Store { descriptor, object } => {
                let descriptor = self
                    .source
                    .owner
                    .project_hamt_descriptor(descriptor)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                let expected_fields = pair_count
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let header_matches = matches!(
                    semantic.object_header_at(semantic_root, object)?,
                    SemanticObjectHeader::Map {
                        pair_count: observed_pairs,
                        field_count,
                    } if observed_pairs == pair_count && field_count == expected_fields
                );
                if !header_matches || pair >= pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                semantic
                    .map_value_import_at(semantic_root, object, pair)
                    .map(PreparedGetMapElementsValueSelection::Imported)
            }
            LiveSemanticObject::Resident(object) => {
                let SemanticObjectHeader::Map {
                    pair_count: observed_pair_count,
                    ..
                } = self.source.resident_object_header(object)?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                if observed_pair_count != pair_count || pair >= pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                if let Some((root, observed)) = self
                    .source
                    .direct_hamt_root(LiveSemanticObject::Resident(object))?
                {
                    if observed != pair_count {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    let schedule = self
                        .map_schedule_indices
                        .get(&role)
                        .and_then(|index| self.map_schedules.get(*index))
                        .and_then(PreparedMapUpdateResidentMapScheduleIn::direct)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let entry = schedule
                        .physical
                        .as_ref()
                        .filter(|snapshot| snapshot.representation_position == Some(pair))
                        .and_then(|snapshot| snapshot.representation_entry)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let word = entry
                        .checkpoint
                        .pair(&self.source.source, root, pair_count)
                        .map_err(map_direct_hamt_semantic_rejection)?[1];
                    let pin = self
                        .source
                        .owner
                        .with_owner_term_ref(word, |term| term.pin())
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    return Ok(PreparedGetMapElementsValueSelection::Resident(pin));
                }
                let value_field = pair_count
                    .checked_add(pair)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let word = self.source.resident_field_word(object, value_field)?;
                let pin = self
                    .source
                    .owner
                    .with_owner_term_ref(word, |term| term.pin())
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(PreparedGetMapElementsValueSelection::Resident(pin))
            }
        }
    }
}
