//! Full-locus planning for the private Fragment-to-B5 copy transaction.

use std::collections::HashMap;

use super::*;
use crate::execution_word::fragment_lifecycle::{
    JoinedFragmentBinaryProjection, JoinedFragmentMagicProjection, JoinedFragmentResourceProjection,
};
use crate::execution_word::structural_fragment::{
    FragmentBigIntSign, FragmentNumericProjection, FragmentObjectShape,
    FragmentProjectionRejection, ResolvedFragmentRoot,
};
use crate::execution_word::{
    DecodedFragmentStorageWord, FragmentStorageWord, FragmentStorageWordError,
};
use crate::vm_identity::LocalIdentityMaterialization;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FragmentLocus {
    segment: u32,
    word_offset: u64,
}

impl From<ResolvedFragmentRoot> for FragmentLocus {
    fn from(root: ResolvedFragmentRoot) -> Self {
        Self {
            segment: root.segment(),
            word_offset: root.word_offset(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Complete,
}

#[derive(Clone, Copy)]
struct VisitFrame {
    root: ResolvedFragmentRoot,
    exit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentCopyPlacement {
    Direct { index: usize, kind: DirectKind },
    Cold { zero_based_slot: usize },
}

#[derive(Clone, Copy)]
pub(super) struct PlannedFragmentObject {
    pub(super) root: ResolvedFragmentRoot,
    pub(super) placement: FragmentCopyPlacement,
    pub(super) binary_lease_slot: Option<usize>,
}

pub(super) enum PreparedFragmentBinary {
    Inline {
        kind: ObjectKind,
        bit_len: u64,
        data: Box<[u64]>,
    },
    Leased {
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
    },
}

enum UnplacedFragmentBinary {
    Inline {
        kind: ObjectKind,
        bit_len: u64,
        data: Box<[u64]>,
    },
    Leased {
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
        descriptor: ResidentBinaryLeaseDescriptor,
    },
}

pub(super) struct PreparedFragmentNativeRecord {
    pub(super) module: AtomIndex,
    pub(super) name: AtomIndex,
    pub(super) is_exported: bool,
    pub(super) field_names: Box<[AtomIndex]>,
    pub(super) source_children: Box<[FragmentStorageWord]>,
    pub(super) destination_children: Vec<ExecutionWord>,
}

pub(super) enum PreparedFragmentDescriptor {
    Resident(ResidentDescriptorInput),
    NativeRecord(PreparedFragmentNativeRecord),
}

impl PreparedFragmentDescriptor {
    pub(super) const fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::Resident(input) => input.kind(),
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
        }
    }
}

pub(super) struct FragmentCopyPlan {
    objects: Box<[PlannedFragmentObject]>,
    by_locus: HashMap<FragmentLocus, usize>,
    exported: Box<[usize]>,
    pub(super) direct_words: usize,
    pub(super) direct_starts: Box<[DirectStartShape]>,
    pub(super) descriptor_inputs: Box<[Option<PreparedFragmentDescriptor>]>,
    pub(super) binary_inputs: Box<[Option<PreparedFragmentBinary>]>,
}

impl FragmentCopyPlan {
    pub(super) fn prepare(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<Self, FragmentHeapCopyRejection> {
        let root_count = source.root_count();
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for index in 0..root_count {
            roots.push(
                source
                    .resolve_root(index)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?,
            );
        }

        let mut states = HashMap::new();
        states
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut discovered = Vec::new();
        discovered
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut stack = Vec::new();
        stack
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for root in roots.iter().rev().copied() {
            stack.push(VisitFrame { root, exit: false });
        }
        let mut binary_by_locus = HashMap::new();
        binary_by_locus
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut resource_by_locus = HashMap::new();
        resource_by_locus
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut magic_by_locus = HashMap::new();
        magic_by_locus
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;

        while let Some(frame) = stack.pop() {
            let locus = FragmentLocus::from(frame.root);
            if frame.exit {
                states.insert(locus, VisitState::Complete);
                continue;
            }
            match states.get(&locus) {
                Some(VisitState::Visiting) => return Err(FragmentHeapCopyRejection::Cycle),
                Some(VisitState::Complete) => continue,
                None => {}
            }
            states
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            states.insert(locus, VisitState::Visiting);
            discovered
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            discovered.push(frame.root);
            stack
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            stack.push(VisitFrame {
                root: frame.root,
                exit: true,
            });
            if matches!(
                frame.root.shape(),
                FragmentObjectShape::Tuple | FragmentObjectShape::Cons
            ) {
                let fields = source
                    .storage()
                    .object_fields(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                stack
                    .try_reserve(fields.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for field in fields.iter().rev() {
                    match field.decode().map_err(FragmentHeapCopyRejection::Word)? {
                        DecodedFragmentStorageWord::Local(reference) => {
                            let child = source
                                .storage()
                                .resolve_reference(reference)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            stack.push(VisitFrame {
                                root: child,
                                exit: false,
                            });
                        }
                        DecodedFragmentStorageWord::Small(_)
                        | DecodedFragmentStorageWord::Atom(_)
                        | DecodedFragmentStorageWord::Nil => {}
                        DecodedFragmentStorageWord::Header(_) => {
                            return Err(FragmentHeapCopyRejection::NonTermField);
                        }
                    }
                }
            } else if matches!(
                frame.root.shape(),
                FragmentObjectShape::Float | FragmentObjectShape::BigInt
            ) {
                source
                    .storage()
                    .numeric_projection(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
            } else if frame.root.shape() == FragmentObjectShape::NativeRecord {
                let projection = source
                    .storage()
                    .native_record_projection(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                stack
                    .try_reserve(projection.values.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for field in projection.values.iter().rev() {
                    match field.decode().map_err(FragmentHeapCopyRejection::Word)? {
                        DecodedFragmentStorageWord::Local(reference) => {
                            let child = source
                                .storage()
                                .resolve_reference(reference)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            stack.push(VisitFrame {
                                root: child,
                                exit: false,
                            });
                        }
                        DecodedFragmentStorageWord::Small(_)
                        | DecodedFragmentStorageWord::Atom(_)
                        | DecodedFragmentStorageWord::Nil => {}
                        DecodedFragmentStorageWord::Header(_) => {
                            return Err(FragmentHeapCopyRejection::NonTermField);
                        }
                    }
                }
            } else if matches!(
                frame.root.shape(),
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                let prepared = match source
                    .joined_binary_projection(frame.root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidBinary)?
                {
                    JoinedFragmentBinaryProjection::Inline {
                        kind,
                        bit_len,
                        data,
                    } => {
                        let mut copied = Vec::new();
                        copied
                            .try_reserve_exact(data.len())
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        if !has_exact_capacity(&copied, data.len()) {
                            return Err(FragmentHeapCopyRejection::Allocation);
                        }
                        copied.extend(data.iter().map(|word| word.scalar_payload_bits()));
                        copy_faults.check_allocation(
                            FragmentHeapCopyFaultPoint::BeforeBinaryInlineDataBox,
                        )?;
                        UnplacedFragmentBinary::Inline {
                            kind,
                            bit_len,
                            data: finish_exact_box(copied, data.len())
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
                        }
                    }
                    JoinedFragmentBinaryProjection::Leased {
                        kind,
                        bit_len,
                        bit_start,
                        owner,
                    } => {
                        owner
                            .validate()
                            .map_err(|_| FragmentHeapCopyRejection::InvalidBinary)?;
                        let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            owner.clone_exact(),
                        );
                        UnplacedFragmentBinary::Leased {
                            kind,
                            bit_len,
                            bit_start,
                            descriptor,
                        }
                    }
                };
                binary_by_locus
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if binary_by_locus.insert(locus, prepared).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
            } else if frame.root.shape() == FragmentObjectShape::Resource {
                resource_by_locus
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let JoinedFragmentResourceProjection { owner } = source
                    .joined_resource_projection(frame.root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidResource)?;
                let prepared = ContainedResourceDescriptor::new(owner.clone());
                if resource_by_locus.insert(locus, prepared).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterResourcePrepared)?;
            } else if frame.root.shape() == FragmentObjectShape::MagicRef {
                magic_by_locus
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let JoinedFragmentMagicProjection { identity, payload } = source
                    .joined_magic_projection(frame.root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidMagicRef)?;
                let prepared = ContainedMagicRefDescriptor::new(identity.clone(), payload.clone());
                if magic_by_locus.insert(locus, prepared).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterMagicPrepared)?;
            } else {
                source
                    .storage()
                    .identity_projection(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
            }
        }

        let object_count = discovered.len();
        let mut by_locus = HashMap::new();
        by_locus
            .try_reserve(discovered.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut objects = Vec::new();
        objects
            .try_reserve_exact(discovered.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&objects, discovered.len()) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let descriptor_count = discovered
            .iter()
            .filter(|root| {
                matches!(
                    root.shape(),
                    FragmentObjectShape::Float
                        | FragmentObjectShape::BigInt
                        | FragmentObjectShape::Ref
                        | FragmentObjectShape::Port
                        | FragmentObjectShape::Pid
                        | FragmentObjectShape::NativeRecord
                        | FragmentObjectShape::Resource
                        | FragmentObjectShape::MagicRef
                )
            })
            .count()
            .checked_add(
                binary_by_locus
                    .values()
                    .filter(|binary| matches!(binary, UnplacedFragmentBinary::Leased { .. }))
                    .count(),
            )
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut descriptor_inputs = Vec::new();
        descriptor_inputs
            .try_reserve_exact(descriptor_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&descriptor_inputs, descriptor_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut direct_words = 0_usize;
        let mut binary_inputs = Vec::new();
        binary_inputs
            .try_reserve_exact(object_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&binary_inputs, object_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        for root in discovered {
            let mut binary_input = None;
            let mut binary_lease_slot = None;
            let placement = match root.shape() {
                FragmentObjectShape::Tuple | FragmentObjectShape::Cons => {
                    let fields = source
                        .storage()
                        .object_fields(root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let object_words = if root.shape() == FragmentObjectShape::Tuple {
                        fields
                            .len()
                            .checked_add(1)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?
                    } else {
                        2
                    };
                    let index = first_direct_index
                        .checked_add(direct_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    direct_words = direct_words
                        .checked_add(object_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    FragmentCopyPlacement::Direct {
                        index,
                        kind: if root.shape() == FragmentObjectShape::Cons {
                            DirectKind::Cons
                        } else {
                            DirectKind::Boxed
                        },
                    }
                }
                FragmentObjectShape::Float
                | FragmentObjectShape::BigInt
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Port
                | FragmentObjectShape::Pid
                | FragmentObjectShape::NativeRecord
                | FragmentObjectShape::Resource
                | FragmentObjectShape::MagicRef => {
                    let zero_based_slot = first_descriptor_slot
                        .checked_add(descriptor_inputs.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let input = match root.shape() {
                        FragmentObjectShape::Float | FragmentObjectShape::BigInt => match source
                            .storage()
                            .numeric_projection(root)
                            .map_err(FragmentHeapCopyRejection::Projection)?
                        {
                            FragmentNumericProjection::FloatBits(bits) => {
                                let value = f64::from_bits(bits);
                                PreparedFragmentDescriptor::Resident(
                                    ResidentDescriptorInput::Float(
                                        ResidentFloatDescriptor::new(value).map_err(|_| {
                                            FragmentHeapCopyRejection::InvalidNumeric
                                        })?,
                                    ),
                                )
                            }
                            FragmentNumericProjection::BigInt { sign, limbs } => {
                                let mut copied = Vec::new();
                                copied
                                    .try_reserve_exact(limbs.len())
                                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                                if !has_exact_capacity(&copied, limbs.len()) {
                                    return Err(FragmentHeapCopyRejection::Allocation);
                                }
                                copied.extend(limbs.iter());
                                let sign = match sign {
                                    FragmentBigIntSign::Positive => ResidentBigIntSign::Positive,
                                    FragmentBigIntSign::Negative => ResidentBigIntSign::Negative,
                                };
                                PreparedFragmentDescriptor::Resident(
                                    ResidentDescriptorInput::BigInt(
                                        ResidentBigIntDescriptor::new(
                                            sign,
                                            finish_exact_box(copied, limbs.len()).map_err(
                                                |_| FragmentHeapCopyRejection::Allocation,
                                            )?,
                                        )
                                        .map_err(|_| FragmentHeapCopyRejection::InvalidNumeric)?,
                                    ),
                                )
                            }
                        },
                        FragmentObjectShape::Ref
                        | FragmentObjectShape::Port
                        | FragmentObjectShape::Pid => {
                            match source
                                .storage()
                                .identity_projection(root)
                                .map_err(FragmentHeapCopyRejection::Projection)?
                                .materialize(source.vm())
                            {
                                LocalIdentityMaterialization::Ref(identity)
                                    if root.shape() == FragmentObjectShape::Ref =>
                                {
                                    PreparedFragmentDescriptor::Resident(
                                        ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                                            identity,
                                        }),
                                    )
                                }
                                LocalIdentityMaterialization::Port(identity)
                                    if root.shape() == FragmentObjectShape::Port =>
                                {
                                    PreparedFragmentDescriptor::Resident(
                                        ResidentDescriptorInput::Port(ResidentPortDescriptor {
                                            identity,
                                        }),
                                    )
                                }
                                LocalIdentityMaterialization::Pid(identity)
                                    if root.shape() == FragmentObjectShape::Pid =>
                                {
                                    PreparedFragmentDescriptor::Resident(
                                        ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                                            identity,
                                        }),
                                    )
                                }
                                LocalIdentityMaterialization::Ref(_)
                                | LocalIdentityMaterialization::Port(_)
                                | LocalIdentityMaterialization::Pid(_) => {
                                    return Err(FragmentHeapCopyRejection::Projection(
                                        FragmentProjectionRejection::MalformedObject,
                                    ));
                                }
                            }
                        }
                        FragmentObjectShape::NativeRecord => {
                            let projection = source
                                .storage()
                                .native_record_projection(root)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            let field_count = projection.field_count();
                            let mut field_names = Vec::new();
                            field_names
                                .try_reserve_exact(field_count)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            if !has_exact_capacity(&field_names, field_count) {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            for index in 0..field_count {
                                field_names.push(projection.field_name(index).ok_or(
                                    FragmentHeapCopyRejection::Projection(
                                        FragmentProjectionRejection::MalformedObject,
                                    ),
                                )?);
                            }
                            if field_names.len() != field_count
                                || field_names.capacity() != field_count
                            {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            let mut source_children = Vec::new();
                            source_children
                                .try_reserve_exact(field_count)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            if !has_exact_capacity(&source_children, field_count) {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            source_children.extend_from_slice(projection.values);
                            if source_children.len() != field_count
                                || source_children.capacity() != field_count
                            {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            let mut destination_children = Vec::new();
                            destination_children
                                .try_reserve_exact(field_count)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            if !has_exact_capacity(&destination_children, field_count) {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            PreparedFragmentDescriptor::NativeRecord(
                                PreparedFragmentNativeRecord {
                                    module: projection.module,
                                    name: projection.name,
                                    is_exported: projection.is_exported,
                                    field_names: {
                                        copy_faults.check_allocation(
                                            FragmentHeapCopyFaultPoint::BeforeNativeRecordFieldNamesBox,
                                        )?;
                                        finish_exact_box(field_names, field_count)
                                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?
                                    },
                                    source_children: finish_exact_box(
                                        {
                                            copy_faults.check_allocation(
                                                FragmentHeapCopyFaultPoint::BeforeNativeRecordSourceChildrenBox,
                                            )?;
                                            source_children
                                        },
                                        field_count,
                                    )
                                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
                                    destination_children,
                                },
                            )
                        }
                        FragmentObjectShape::Resource => {
                            PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::Resource(
                                resource_by_locus
                                    .remove(&FragmentLocus::from(root))
                                    .ok_or(FragmentHeapCopyRejection::InvalidResource)?,
                            ))
                        }
                        FragmentObjectShape::MagicRef => {
                            PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::MagicRef(
                                magic_by_locus
                                    .remove(&FragmentLocus::from(root))
                                    .ok_or(FragmentHeapCopyRejection::InvalidMagicRef)?,
                            ))
                        }
                        FragmentObjectShape::Tuple | FragmentObjectShape::Cons => {
                            unreachable!("term-bearing Fragment objects use direct placement")
                        }
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                            unreachable!("binary placement is handled separately")
                        }
                    };
                    descriptor_inputs.push(Some(input));
                    FragmentCopyPlacement::Cold { zero_based_slot }
                }
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                    let prepared = binary_by_locus
                        .remove(&FragmentLocus::from(root))
                        .ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
                    let index = first_direct_index
                        .checked_add(direct_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let prepared = match prepared {
                        UnplacedFragmentBinary::Inline {
                            kind,
                            bit_len,
                            data,
                        } => {
                            let word_count = 3_usize
                                .checked_add(data.len())
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            direct_words = direct_words
                                .checked_add(word_count)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            PreparedFragmentBinary::Inline {
                                kind,
                                bit_len,
                                data,
                            }
                        }
                        UnplacedFragmentBinary::Leased {
                            kind,
                            bit_len,
                            bit_start,
                            descriptor,
                        } => {
                            let zero_based_slot = first_descriptor_slot
                                .checked_add(descriptor_inputs.len())
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            descriptor_inputs.push(Some(PreparedFragmentDescriptor::Resident(
                                ResidentDescriptorInput::BinaryLease(descriptor),
                            )));
                            binary_lease_slot = Some(zero_based_slot);
                            direct_words = direct_words
                                .checked_add(6)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            PreparedFragmentBinary::Leased {
                                kind,
                                bit_len,
                                bit_start,
                            }
                        }
                    };
                    binary_input = Some(prepared);
                    FragmentCopyPlacement::Direct {
                        index,
                        kind: DirectKind::Boxed,
                    }
                }
            };
            let index = objects.len();
            if by_locus.insert(FragmentLocus::from(root), index).is_some() {
                return Err(FragmentHeapCopyRejection::DuplicateObject);
            }
            objects.push(PlannedFragmentObject {
                root,
                placement,
                binary_lease_slot,
            });
            binary_inputs.push(binary_input);
        }
        if !binary_by_locus.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidBinary);
        }
        if !resource_by_locus.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidResource);
        }
        if !magic_by_locus.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidMagicRef);
        }

        let mut direct_starts = Vec::new();
        direct_starts
            .try_reserve_exact(direct_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&direct_starts, direct_words) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        direct_starts.resize(direct_words, DirectStartShape::Interior);
        for object in &objects {
            if let FragmentCopyPlacement::Direct { index, kind } = object.placement {
                let local = index
                    .checked_sub(first_direct_index)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                *direct_starts
                    .get_mut(local)
                    .ok_or(FragmentHeapCopyRejection::Capacity)? = match kind {
                    DirectKind::Boxed => DirectStartShape::Boxed,
                    DirectKind::Cons => DirectStartShape::Cons,
                };
            }
        }

        let mut exported = Vec::new();
        exported
            .try_reserve_exact(roots.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&exported, roots.len()) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        for root in roots {
            exported.push(
                *by_locus
                    .get(&FragmentLocus::from(root))
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?,
            );
        }
        Ok(Self {
            objects: finish_exact_box(objects, object_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            by_locus,
            exported: finish_exact_box(exported, root_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            direct_words,
            direct_starts: finish_exact_box(direct_starts, direct_words)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            descriptor_inputs: finish_exact_box(descriptor_inputs, descriptor_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            binary_inputs: finish_exact_box(binary_inputs, object_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
        })
    }

    pub(super) fn objects(&self) -> &[PlannedFragmentObject] {
        &self.objects
    }

    pub(super) fn exported(&self) -> &[usize] {
        &self.exported
    }

    pub(super) fn placement(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<FragmentCopyPlacement, FragmentHeapCopyRejection> {
        self.by_locus
            .get(&FragmentLocus::from(root))
            .and_then(|index| self.objects.get(*index))
            .map(|object| object.placement)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    pub(super) fn take_descriptor_input(
        &mut self,
        zero_based_slot: usize,
        first_descriptor_slot: usize,
    ) -> Result<PreparedFragmentDescriptor, FragmentHeapCopyRejection> {
        let index = zero_based_slot
            .checked_sub(first_descriptor_slot)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        self.descriptor_inputs
            .get_mut(index)
            .and_then(Option::take)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    pub(super) fn take_binary_input(
        &mut self,
        object_index: usize,
    ) -> Result<Option<PreparedFragmentBinary>, FragmentHeapCopyRejection> {
        self.binary_inputs
            .get_mut(object_index)
            .map(Option::take)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    pub(super) fn take_binary_descriptor(
        &mut self,
        zero_based_slot: usize,
        first_descriptor_slot: usize,
    ) -> Result<ResidentDescriptorInput, FragmentHeapCopyRejection> {
        match self.take_descriptor_input(zero_based_slot, first_descriptor_slot)? {
            PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::BinaryLease(record)) => {
                Ok(ResidentDescriptorInput::BinaryLease(record))
            }
            other => {
                drop(other);
                Err(FragmentHeapCopyRejection::InvalidBinary)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentHeapCopyRejection {
    Admission(FragmentHeapCopyAdmissionRejection),
    Transfer(UniqueFragmentTransferRejection),
    TermDomain(TermDomainClockRejection),
    Destination,
    InvalidRoot,
    InvalidReference,
    InvalidNumeric,
    InvalidNativeRecord,
    InvalidBinary,
    InvalidResource,
    InvalidMagicRef,
    NonTermField,
    DuplicateObject,
    Cycle,
    Word(FragmentStorageWordError),
    Projection(FragmentProjectionRejection),
    Capacity,
    Allocation,
    PreparationPanicked,
    #[cfg(test)]
    Injected(FragmentHeapCopyFaultPoint),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentHeapCopyFaultPoint {
    Existing(RelocationFaultPoint),
    BeforePlanning,
    AfterPlanning,
    BeforeBinaryInlineDataBox,
    AfterResourcePrepared,
    AfterMagicPrepared,
    BeforeNativeRecordFieldNamesBox,
    BeforeNativeRecordSourceChildrenBox,
    BeforeNativeRecordDestinationChildrenBox,
    AfterImportedWord(usize),
    AfterImportedNativeRecordChild { record: usize, child: usize },
    AfterImportedRecord(usize),
    AfterImportedSlot(usize),
    AfterImportedStartByte(usize),
    AfterExportedRoot(usize),
    AfterCandidateValidation,
    BeforeFinalMatch,
    BeforeSwap,
    PanicAfterImportedRecord(usize),
    PanicOnSourceRetirement,
}

#[cfg(test)]
struct FragmentHeapCopyPanicPayload;

#[cfg(test)]
impl Drop for FragmentHeapCopyPanicPayload {
    fn drop(&mut self) {
        panic!("injected Fragment copy panic payload drop");
    }
}

#[derive(Default)]
pub(super) struct FragmentHeapCopyFaultSelector {
    #[cfg(test)]
    selected: Option<FragmentHeapCopyFaultPoint>,
}

impl FragmentHeapCopyFaultSelector {
    #[cfg(test)]
    pub(super) const fn selected(point: FragmentHeapCopyFaultPoint) -> Self {
        Self {
            selected: Some(point),
        }
    }

    pub(super) fn check(
        &self,
        #[cfg_attr(not(test), allow(unused_variables))] point: FragmentHeapCopyFaultPoint,
    ) -> Result<(), FragmentHeapCopyRejection> {
        #[cfg(test)]
        if self.selected == Some(point) {
            if matches!(point, FragmentHeapCopyFaultPoint::PanicOnSourceRetirement) {
                return Ok(());
            }
            if matches!(
                point,
                FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(_)
            ) {
                std::panic::panic_any(FragmentHeapCopyPanicPayload);
            }
            return Err(FragmentHeapCopyRejection::Injected(point));
        }
        Ok(())
    }

    pub(super) fn check_allocation(
        &self,
        #[cfg_attr(not(test), allow(unused_variables))] point: FragmentHeapCopyFaultPoint,
    ) -> Result<(), FragmentHeapCopyRejection> {
        #[cfg(test)]
        if self.selected == Some(point) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        Ok(())
    }

    pub(super) fn relocation(&self) -> RelocationFaultSelector {
        #[cfg(test)]
        if let Some(FragmentHeapCopyFaultPoint::Existing(point)) = self.selected {
            return RelocationFaultSelector::selected(point);
        }
        RelocationFaultSelector::default()
    }

    #[cfg(test)]
    pub(super) fn panics_on_source_retirement(&self) -> bool {
        self.selected == Some(FragmentHeapCopyFaultPoint::PanicOnSourceRetirement)
    }
}
