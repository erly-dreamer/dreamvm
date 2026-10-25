//! Unique semantic word counting with literal exclusion under ADR 0049.

use std::collections::HashSet;
use std::num::NonZeroU32;

use super::*;
use crate::execution_word::UniqueFragmentIdentity;
use crate::execution_word::persistent_map::PersistentRootProjection;
use crate::execution_word::region_set::storage::collection::direct_live_len;
use crate::execution_word::structural_fragment::{
    FragmentBinaryProjection, FragmentNumericProjection,
};

#[derive(Clone, PartialEq, Eq, Hash)]
enum SharedSizeLocus {
    Direct { space: DirectSpace, index: usize },
    Descriptor(NonZeroU32),
    BinRef(usize),
    FlatMapKeys(Box<[u64]>),
    HamtNode(OtpHamtAllocationIdentity),
    PersistentFragment(UniqueFragmentIdentity, ResolvedFragmentRoot),
}

enum Work {
    Word(ExecutionWord),
    PersistentRoot(PersistentRoot),
    PersistentFragment(PersistentRoot, ResolvedFragmentRoot),
}

impl RegionSetTermRef<'_> {
    /// Count logical BEAM words used by this term, counting shared subterms
    /// once and excluding literals.
    ///
    /// # Errors
    /// Returns allocation refusal or malformed source storage.
    pub fn shared_copy_words(&self) -> Result<u64, RegionSetTermProjectionRejection> {
        let semantic_source = self
            .semantic_source()
            .map_err(term_ref::map_live_semantic_rejection)?;
        let source = &*semantic_source.source;

        let literal_coords = collect_literal_coords(source)?;
        let mut visited = HashSet::new();
        let mut total_words = 0_u64;
        let mut work_stack = vec![Work::Word(self.word)];

        traverse(
            source,
            &literal_coords,
            &mut visited,
            &mut work_stack,
            true,
            &mut total_words,
        )?;

        Ok(total_words)
    }
}

fn collect_literal_coords(
    source: &LiveB5Source<'_>,
) -> Result<HashSet<SharedSizeLocus>, RegionSetTermProjectionRejection> {
    let mut literal_coords = HashSet::new();

    for index in 0..source.descriptor.cold_len {
        let (_slot, plan, record) = source
            .record_pointer(index)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if plan.kind == DescriptorRecordKind::ResidentBinaryLease {
            let desc = record.binary_lease();
            if desc.borrowed_immutable {
                literal_coords.insert(SharedSizeLocus::BinRef(desc.owner.root_identity()));
            }
        } else if plan.kind == DescriptorRecordKind::ResidentFun {
            let desc = record.fun();
            if desc.carrier == FunCarrier::GlobalExport {
                let slot_num = NonZeroU32::new(
                    u32::try_from(index + 1)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?,
                )
                .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                literal_coords.insert(SharedSizeLocus::Descriptor(slot_num));
            }
        }
    }

    let mut work_stack = Vec::new();
    for entry in source.literal_origins {
        work_stack.push(Work::Word(entry.word));
    }

    let mut dummy_words = 0_u64;
    traverse(
        source,
        &HashSet::new(),
        &mut literal_coords,
        &mut work_stack,
        false,
        &mut dummy_words,
    )?;

    Ok(literal_coords)
}

fn traverse(
    source: &LiveB5Source<'_>,
    literal_coords: &HashSet<SharedSizeLocus>,
    visited: &mut HashSet<SharedSizeLocus>,
    work_stack: &mut Vec<Work>,
    count_words: bool,
    total_words: &mut u64,
) -> Result<(), RegionSetTermProjectionRejection> {
    while let Some(work) = work_stack.pop() {
        match work {
            Work::Word(word) => {
                match word
                    .decode()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                {
                    DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil
                    | DecodedExecutionWord::NonValue => continue,
                    DecodedExecutionWord::Direct(reference) => {
                        let (space, index, kind) = source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        let locus = SharedSizeLocus::Direct { space, index };
                        if literal_coords.contains(&locus) || !visited.insert(locus) {
                            continue;
                        }
                        match kind {
                            DirectKind::Cons => {
                                let end = index.checked_add(2).ok_or(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                )?;
                                if end > direct_live_len(source, space) {
                                    return Err(
                                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                    );
                                }
                                if count_words {
                                    *total_words = total_words
                                        .checked_add(2)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                                for field_index in (index..end).rev() {
                                    let child = source
                                        .word(space, field_index)
                                        .map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?
                                        .decode_execution()
                                        .map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?;
                                    work_stack.push(Work::Word(child));
                                }
                            }
                            DirectKind::Boxed => {
                                let stored = source.word(space, index).map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                                let header =
                                    match stored.decode_control() {
                                        Ok(ObjectStorageControl::Header(header)) => header,
                                        _ => return Err(
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                        ),
                                    };
                                let family = object_family(header.kind());
                                match b5_family_admission(family) {
                                    B5FamilyAdmission::DirectTuple => {
                                        let arity = header.payload_words();
                                        if arity == 0 {
                                            continue;
                                        }
                                        let end = usize::try_from(
                                            header
                                                .checked_end_word(
                                                    index as u64,
                                                    match space {
                                                        DirectSpace::Young => {
                                                            source.descriptor.young_len as u64
                                                        }
                                                        DirectSpace::Old => {
                                                            source.descriptor.old_len as u64
                                                        }
                                                    },
                                                )
                                                .map_err(|_| {
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                })?,
                                        )
                                        .map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?;
                                        if count_words {
                                            let tuple_words = arity.checked_add(1).ok_or(
                                                RegionSetTermProjectionRejection::Allocation,
                                            )?;
                                            *total_words =
                                                total_words.checked_add(tuple_words).ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                        }
                                        for field_index in (index + 1..end).rev() {
                                            let child = source
                                                .word(space, field_index)
                                                .map_err(|_| {
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                })?
                                                .decode_execution()
                                                .map_err(|_| {
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                })?;
                                            work_stack.push(Work::Word(child));
                                        }
                                    }
                                    B5FamilyAdmission::DirectFlatMap => {
                                        let payload = usize::try_from(header.payload_words())
                                            .map_err(|_| {
                                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                                            })?;
                                        let pair_count = payload.checked_sub(2).ok_or(
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                        )?;
                                        if source
                                            .word(space, index + 1)
                                            .map_err(|_| {
                                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                                            })?
                                            .raw()
                                            != u64::try_from(pair_count).map_err(|_| {
                                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                                            })?
                                        {
                                            return Err(
                                                RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                            );
                                        }
                                        let end = usize::try_from(
                                            header
                                                .checked_end_word(
                                                    index as u64,
                                                    match space {
                                                        DirectSpace::Young => {
                                                            source.descriptor.young_len as u64
                                                        }
                                                        DirectSpace::Old => {
                                                            source.descriptor.old_len as u64
                                                        }
                                                    },
                                                )
                                                .map_err(|_| {
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                })?,
                                        )
                                        .map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?;
                                        if count_words {
                                            let map_words = 3_u64
                                                .checked_add(u64::try_from(pair_count).map_err(
                                                    |_| {
                                                        RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                    },
                                                )?)
                                                .ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                            *total_words =
                                                total_words.checked_add(map_words).ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                        }
                                        for field_index in (index + 2..end).rev() {
                                            if source.start(space, field_index).map_err(|_| {
                                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                                            })? != DirectStartShape::Interior
                                            {
                                                return Err(
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                                );
                                            }
                                            let child = source
                                                .word(space, field_index)
                                                .map_err(|_| {
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                })?
                                                .decode_execution()
                                                .map_err(|_| {
                                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                                })?;
                                            work_stack.push(Work::Word(child));
                                        }
                                    }
                                    B5FamilyAdmission::DirectBinaryWindow => {
                                        let window = source
                                            .validate_binary_window(space, index, header)
                                            .map_err(|_| {
                                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                                            })?;
                                        if let Some(lease) = window.lease {
                                            if count_words {
                                                *total_words = total_words.checked_add(5).ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                            }
                                            let bin_ref_locus =
                                                SharedSizeLocus::BinRef(lease.root_identity);
                                            if !lease.borrowed_immutable
                                                && !literal_coords.contains(&bin_ref_locus)
                                                && visited.insert(bin_ref_locus)
                                                && count_words
                                            {
                                                *total_words = total_words.checked_add(3).ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                            }
                                        } else {
                                            if count_words {
                                                let bin_words = 2_u64
                                                    .checked_add(window.bit_len.div_ceil(64))
                                                    .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                                *total_words = total_words
                                                    .checked_add(bin_words)
                                                    .ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                            }
                                        }
                                    }
                                    _ => {
                                        return Err(
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    DecodedExecutionWord::External(reference) => {
                        let slot_num = reference.owner_slot();
                        let one_based_slot = NonZeroU32::new(slot_num)
                            .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        let index = usize::try_from(slot_num - 1)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        if index >= source.descriptor.cold_len {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let (_slot, plan, record) = source
                            .record_pointer(index)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
                            source
                                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                                .map_err(|_| {
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed
                                })?;
                            continue;
                        }
                        if reference.kind() != ExternalKind::Boxed || reference.word_offset() != 0 {
                            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                        }
                        let locus = SharedSizeLocus::Descriptor(one_based_slot);
                        if literal_coords.contains(&locus) || !visited.insert(locus) {
                            continue;
                        }
                        match plan.kind {
                            DescriptorRecordKind::ResidentBigInt => {
                                if count_words {
                                    let integer = record.big_int();
                                    let bigint_words = u64::try_from(integer.limbs.len())
                                        .ok()
                                        .and_then(|w| w.checked_add(1))
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                    *total_words = total_words
                                        .checked_add(bigint_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            DescriptorRecordKind::ResidentFloat => {
                                if count_words {
                                    *total_words = total_words
                                        .checked_add(2)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            DescriptorRecordKind::ResidentRef => {
                                if count_words {
                                    let desc = record.reference();
                                    let ref_words = desc.identity.beam_heap_words();
                                    *total_words = total_words
                                        .checked_add(ref_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            DescriptorRecordKind::ResidentPort => {
                                if count_words {
                                    let desc = record.port();
                                    let port_words = desc.identity.beam_heap_words();
                                    *total_words = total_words
                                        .checked_add(port_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            DescriptorRecordKind::ResidentPid => {
                                if count_words {
                                    let desc = record.pid();
                                    let pid_words = desc.identity.beam_heap_words();
                                    *total_words = total_words
                                        .checked_add(pid_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            DescriptorRecordKind::ResidentMagicRef
                            | DescriptorRecordKind::ResidentResource => {
                                if count_words {
                                    *total_words = total_words
                                        .checked_add(3)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            DescriptorRecordKind::ResidentFun => {
                                let desc = record.fun();
                                if desc.carrier == FunCarrier::GlobalExport {
                                    continue;
                                }
                                if count_words {
                                    let fun_words = u64::try_from(desc.children.len())
                                        .ok()
                                        .and_then(|w| w.checked_add(2))
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                    *total_words = total_words
                                        .checked_add(fun_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                                for &child in desc.children.slots.iter().rev() {
                                    work_stack.push(Work::Word(child));
                                }
                            }
                            DescriptorRecordKind::ResidentNativeRecord => {
                                let desc = record.native_record();
                                if count_words {
                                    let rec_words = u64::try_from(desc.children.len())
                                        .ok()
                                        .and_then(|w| w.checked_add(1))
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                    *total_words = total_words
                                        .checked_add(rec_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                                for &child in desc.children.slots.iter().rev() {
                                    work_stack.push(Work::Word(child));
                                }
                            }
                            DescriptorRecordKind::ResidentMatchContext => {
                                let desc = record.match_context();
                                work_stack.push(Work::Word(desc.source));
                            }
                            DescriptorRecordKind::ResidentFlatMap => {
                                let desc = record.flat_map();
                                let pair_count = desc.pair_count;
                                if pair_count == 0 {
                                    if count_words {
                                        *total_words = total_words
                                            .checked_add(3)
                                            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                    }
                                } else {
                                    if count_words {
                                        let container_words = u64::try_from(pair_count)
                                            .ok()
                                            .and_then(|w| w.checked_add(3))
                                            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                        *total_words = total_words
                                            .checked_add(container_words)
                                            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                    }

                                    let mut keys = Vec::with_capacity(pair_count);
                                    for i in 0..pair_count {
                                        keys.push(desc.children.slots[2 * i].raw());
                                    }
                                    let key_tuple_locus =
                                        SharedSizeLocus::FlatMapKeys(keys.into_boxed_slice());
                                    if !literal_coords.contains(&key_tuple_locus)
                                        && visited.insert(key_tuple_locus)
                                    {
                                        if count_words {
                                            let key_words = u64::try_from(pair_count)
                                                .ok()
                                                .and_then(|w| w.checked_add(1))
                                                .ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                            *total_words =
                                                total_words.checked_add(key_words).ok_or(
                                                    RegionSetTermProjectionRejection::Allocation,
                                                )?;
                                        }
                                        for i in (0..pair_count).rev() {
                                            work_stack.push(Work::Word(desc.children.slots[2 * i]));
                                        }
                                    }

                                    for i in (0..pair_count).rev() {
                                        work_stack.push(Work::Word(desc.children.slots[2 * i + 1]));
                                    }
                                }
                            }
                            DescriptorRecordKind::HamtMap => {
                                let desc = record.hamt();
                                traverse_hamt_map(
                                    source,
                                    one_based_slot,
                                    desc,
                                    literal_coords,
                                    visited,
                                    work_stack,
                                    count_words,
                                    total_words,
                                )?;
                            }
                            _ => {
                                return Err(
                                    RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                );
                            }
                        }
                    }
                }
            }
            Work::PersistentRoot(root) => {
                match root
                    .project()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                {
                    PersistentRootProjection::Inline(_) => continue,
                    PersistentRootProjection::NestedMap => {
                        if let Some(edge) = root.nested_store_edge() {
                            traverse_hamt_store(
                                edge.store(),
                                literal_coords,
                                visited,
                                work_stack,
                                count_words,
                                total_words,
                            )?;
                        }
                    }
                    PersistentRootProjection::Fragment { resolved, .. } => {
                        work_stack.push(Work::PersistentFragment(root, resolved));
                    }
                }
            }
            Work::PersistentFragment(root, resolved) => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                let locus = SharedSizeLocus::PersistentFragment(identity, resolved);
                if literal_coords.contains(&locus) || !visited.insert(locus) {
                    continue;
                }
                let PersistentRootProjection::Fragment { backing, .. } = root
                    .project()
                    .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                else {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                };
                match resolved.shape() {
                    FragmentObjectShape::Tuple => {
                        let fields = backing
                            .object_fields(resolved)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        if fields.is_empty() {
                            continue;
                        }
                        if count_words {
                            let tuple_words = u64::try_from(fields.len())
                                .ok()
                                .and_then(|w| w.checked_add(1))
                                .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                            *total_words = total_words
                                .checked_add(tuple_words)
                                .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                        }
                        for &field in fields.iter().rev() {
                            match field.decode().map_err(|_| {
                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                            })? {
                                DecodedFragmentStorageWord::Local(reference) => {
                                    let child_resolved =
                                        backing.resolve_reference(reference).map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?;
                                    work_stack.push(Work::PersistentFragment(
                                        root.clone(),
                                        child_resolved,
                                    ));
                                }
                                DecodedFragmentStorageWord::Small(_)
                                | DecodedFragmentStorageWord::Atom(_)
                                | DecodedFragmentStorageWord::EmptyTuple
                                | DecodedFragmentStorageWord::Nil => {}
                                DecodedFragmentStorageWord::Header(_) => {
                                    return Err(
                                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                    );
                                }
                            }
                        }
                    }
                    FragmentObjectShape::Cons => {
                        let fields = backing
                            .object_fields(resolved)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        if count_words {
                            *total_words = total_words
                                .checked_add(2)
                                .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                        }
                        for &field in fields.iter().rev() {
                            match field.decode().map_err(|_| {
                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                            })? {
                                DecodedFragmentStorageWord::Local(reference) => {
                                    let child_resolved =
                                        backing.resolve_reference(reference).map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?;
                                    work_stack.push(Work::PersistentFragment(
                                        root.clone(),
                                        child_resolved,
                                    ));
                                }
                                DecodedFragmentStorageWord::Small(_)
                                | DecodedFragmentStorageWord::Atom(_)
                                | DecodedFragmentStorageWord::EmptyTuple
                                | DecodedFragmentStorageWord::Nil => {}
                                DecodedFragmentStorageWord::Header(_) => {
                                    return Err(
                                        RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                    );
                                }
                            }
                        }
                    }
                    FragmentObjectShape::BigInt if count_words => {
                        let bigint_words = match backing
                            .numeric_projection(resolved)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        {
                            FragmentNumericProjection::BigInt { limbs, .. } => {
                                u64::try_from(limbs.len())
                                    .ok()
                                    .and_then(|w| w.checked_add(1))
                                    .ok_or(RegionSetTermProjectionRejection::Allocation)?
                            }
                            FragmentNumericProjection::FloatBits(_) => 2,
                        };
                        *total_words = total_words
                            .checked_add(bigint_words)
                            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    }
                    FragmentObjectShape::Float if count_words => {
                        *total_words = total_words
                            .checked_add(2)
                            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    }
                    FragmentObjectShape::Ref
                    | FragmentObjectShape::Pid
                    | FragmentObjectShape::Port
                        if count_words =>
                    {
                        let id_words = if let Some(identity) = root
                            .joined_external_identity_semantic(resolved)
                            .transpose()
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                            .flatten()
                        {
                            identity.flat_copy_words()
                        } else {
                            let payload = backing.identity_projection(resolved).map_err(|_| {
                                RegionSetTermProjectionRejection::OwnerStorageMalformed
                            })?;
                            semantic_scalar_flat_copy_words(SemanticScalar::LocalIdentity(
                                SemanticLocalIdentity::from_validated(payload),
                            ))
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        };
                        *total_words = total_words
                            .checked_add(id_words)
                            .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    }
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                        match backing
                            .binary_projection(resolved)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        {
                            FragmentBinaryProjection::Inline { bit_len, .. } => {
                                if count_words {
                                    let bin_words = 2_u64
                                        .checked_add(bit_len.div_ceil(64))
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                    *total_words = total_words
                                        .checked_add(bin_words)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                            projection => {
                                let carrier = match projection {
                                    FragmentBinaryProjection::Leased { .. } => resolved,
                                    FragmentBinaryProjection::Alias { carrier, .. } => {
                                        backing.resolve_reference(carrier).map_err(|_| {
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed
                                        })?
                                    }
                                    FragmentBinaryProjection::Inline { .. } => unreachable!(),
                                };
                                if count_words {
                                    *total_words = total_words
                                        .checked_add(5)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                                let carrier_locus =
                                    SharedSizeLocus::PersistentFragment(identity, carrier);
                                if !literal_coords.contains(&carrier_locus)
                                    && visited.insert(carrier_locus)
                                    && count_words
                                {
                                    *total_words = total_words
                                        .checked_add(3)
                                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                                }
                            }
                        }
                    }
                    FragmentObjectShape::HamtMap => {
                        if let Some(store) = root
                            .borrow_joined_persistent_map_for_lexical(resolved)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                        {
                            traverse_hamt_store(
                                store,
                                literal_coords,
                                visited,
                                work_stack,
                                count_words,
                                total_words,
                            )?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn traverse_hamt_map(
    source: &LiveB5Source<'_>,
    one_based_slot: NonZeroU32,
    desc: &HamtDescriptor,
    literal_coords: &HashSet<SharedSizeLocus>,
    visited: &mut HashSet<SharedSizeLocus>,
    work_stack: &mut Vec<Work>,
    count_words: bool,
    total_words: &mut u64,
) -> Result<(), RegionSetTermProjectionRejection> {
    let mut origin_events = desc.origins.map.physical_events();
    while let Some(event) = origin_events.next() {
        let Some(node_id) = event.allocation_identity() else {
            continue;
        };
        let node_locus = SharedSizeLocus::HamtNode(node_id);
        if literal_coords.contains(&node_locus) || !visited.insert(node_locus) {
            if matches!(
                event,
                OtpHamtPhysicalEvent::HeadBitmapStart { .. }
                    | OtpHamtPhysicalEvent::HeadArray16Start { .. }
                    | OtpHamtPhysicalEvent::BitmapStart { .. }
                    | OtpHamtPhysicalEvent::CollisionStart { .. }
            ) {
                origin_events.skip_current_container();
            }
            continue;
        }
        if count_words {
            match event {
                OtpHamtPhysicalEvent::HeadBitmapStart { child_count, .. } => {
                    *total_words = total_words
                        .checked_add(2 + child_count as u64)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::HeadArray16Start { .. } => {
                    *total_words = total_words
                        .checked_add(18)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::BitmapStart { child_count, .. } => {
                    *total_words = total_words
                        .checked_add(1 + child_count as u64)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::CollisionStart { len, .. } => {
                    *total_words = total_words
                        .checked_add(1 + len as u64)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart { .. }
                | OtpHamtPhysicalEvent::CollisionSequenceBranchStart { .. } => {}
                OtpHamtPhysicalEvent::Entry(entry) => {
                    *total_words = total_words
                        .checked_add(2)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    for (role, token) in [entry.key(), entry.value()].into_iter().enumerate() {
                        let location = RelocationWordLocation::DescriptorChild {
                            one_based_slot,
                            index: role,
                        };
                        let qualified = source
                            .qualify_resident_map_origin(
                                desc,
                                *token,
                                if role == 0 {
                                    ResidentMapOriginRole::Key
                                } else {
                                    ResidentMapOriginRole::Value
                                },
                                location,
                            )
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        if let Some(child) = qualified.descriptor.child(qualified.offset) {
                            work_stack.push(Work::Word(child));
                        }
                    }
                }
                _ => {}
            }
        } else {
            if let OtpHamtPhysicalEvent::Entry(entry) = event {
                for (role, token) in [entry.key(), entry.value()].into_iter().enumerate() {
                    let location = RelocationWordLocation::DescriptorChild {
                        one_based_slot,
                        index: role,
                    };
                    let qualified = source
                        .qualify_resident_map_origin(
                            desc,
                            *token,
                            if role == 0 {
                                ResidentMapOriginRole::Key
                            } else {
                                ResidentMapOriginRole::Value
                            },
                            location,
                        )
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    if let Some(child) = qualified.descriptor.child(qualified.offset) {
                        work_stack.push(Work::Word(child));
                    }
                }
            }
        }
    }

    traverse_hamt_store(
        &desc.store,
        literal_coords,
        visited,
        work_stack,
        count_words,
        total_words,
    )?;

    Ok(())
}

fn traverse_hamt_store(
    store: &PersistentMapStore,
    literal_coords: &HashSet<SharedSizeLocus>,
    visited: &mut HashSet<SharedSizeLocus>,
    work_stack: &mut Vec<Work>,
    count_words: bool,
    total_words: &mut u64,
) -> Result<(), RegionSetTermProjectionRejection> {
    let mut store_events = store.physical_events();
    while let Some(event) = store_events.next() {
        let Some(node_id) = event.allocation_identity() else {
            continue;
        };
        let node_locus = SharedSizeLocus::HamtNode(node_id);
        if literal_coords.contains(&node_locus) || !visited.insert(node_locus) {
            if matches!(
                event,
                OtpHamtPhysicalEvent::HeadBitmapStart { .. }
                    | OtpHamtPhysicalEvent::HeadArray16Start { .. }
                    | OtpHamtPhysicalEvent::BitmapStart { .. }
                    | OtpHamtPhysicalEvent::CollisionStart { .. }
            ) {
                store_events.skip_current_container();
            }
            continue;
        }
        if count_words {
            match event {
                OtpHamtPhysicalEvent::HeadBitmapStart { child_count, .. } => {
                    *total_words = total_words
                        .checked_add(2 + child_count as u64)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::HeadArray16Start { .. } => {
                    *total_words = total_words
                        .checked_add(18)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::BitmapStart { child_count, .. } => {
                    *total_words = total_words
                        .checked_add(1 + child_count as u64)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::CollisionStart { len, .. } => {
                    *total_words = total_words
                        .checked_add(1 + len as u64)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart { .. }
                | OtpHamtPhysicalEvent::CollisionSequenceBranchStart { .. } => {}
                OtpHamtPhysicalEvent::Entry(entry) => {
                    *total_words = total_words
                        .checked_add(2)
                        .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                    work_stack.push(Work::PersistentRoot(entry.value().clone()));
                    work_stack.push(Work::PersistentRoot(entry.key().clone()));
                }
                _ => {}
            }
        } else {
            if let OtpHamtPhysicalEvent::Entry(entry) = event {
                work_stack.push(Work::PersistentRoot(entry.value().clone()));
                work_stack.push(Work::PersistentRoot(entry.key().clone()));
            }
        }
    }
    Ok(())
}
