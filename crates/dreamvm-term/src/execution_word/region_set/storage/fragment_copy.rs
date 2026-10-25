//! Full-locus planning for the private Fragment-to-B5 copy transaction.
//!
//! Structurally sealed flat maps are validated through the shared iterative
//! semantic scheduler. Copy planning emits their keys and values in the
//! returned canonical order without retaining a Store, Fragment owner, or map
//! schedule in B5.

use std::{collections::HashMap, sync::Arc};

use allocator_api2::{boxed::Box as AllocBox, vec::Vec as AllocVec};
use dreamvm_alloc::{OriginAllocator, capture_allocator};
use std::hash::RandomState;

type PlanVec<T> = AllocVec<T, OriginAllocator>;
type PlanBox<T> = AllocBox<[T], OriginAllocator>;
type PlanMap<K, V> = hashbrown::HashMap<K, V, RandomState, OriginAllocator>;

fn plan_map<K, V>(allocator: &OriginAllocator) -> PlanMap<K, V> {
    hashbrown::HashMap::with_hasher_in(RandomState::new(), allocator.clone())
}

fn has_exact_plan_capacity<T>(values: &PlanVec<T>, expected: usize) -> bool {
    #[cfg(test)]
    if EXACT_BOX_OVERCAPACITY_FAULT.with(|armed| armed.replace(false)) {
        return false;
    }
    size_of::<T>() != 0 && values.len() <= expected && values.capacity() == expected
}

fn finish_exact_plan_box<T>(values: PlanVec<T>, expected: usize) -> Result<PlanBox<T>, PlanVec<T>> {
    if size_of::<T>() == 0 || values.len() != expected || values.capacity() != expected {
        return Err(values);
    }
    // Exact capacity makes this conversion allocation-free. The resulting
    // box retains the original allocator through every transfer and final drop.
    Ok(values.into_boxed_slice())
}

use super::*;
use crate::execution_word::fragment_lifecycle::{
    B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection, JoinedFragmentMagicProjection,
    JoinedFragmentResourceProjection, ModuleLiteralImportPreparationRejection,
    PreparedSharedModuleLiteralImport,
};
use crate::execution_word::persistent_map::{PersistentRoot, PortableImmediate};
use crate::execution_word::persistent_map_store::{
    CanonicalFragmentMapSchedule, ModuleLiteralMapLineage, ModuleLiteralMapRepresentation,
    PERSISTENT_FLAT_MAP_LIMIT, PersistentMapRejection, PersistentMapStore,
    PersistentNestedStoreIdentity, build_module_literal_hamt_store,
    module_literal_fragment_persistent_root, module_literal_nested_persistent_root,
    prepare_fragment_copy_map_schedule,
};
#[cfg(test)]
use crate::execution_word::persistent_map_store::{
    CanonicalFragmentMapScheduleReport, ModuleLiteralHamtStoreCensusReport,
    observe_module_literal_hamt_stores,
};
use crate::execution_word::structural_fragment::{
    FragmentBigIntSign, FragmentNumericProjection, FragmentObjectShape,
    FragmentProjectionRejection, ResolvedFragmentRoot,
};
use crate::execution_word::{
    DecodedFragmentStorageWord, FragmentStorageWord, FragmentStorageWordError,
    PreparedActivatedModuleLiteralHamtCohort,
};
use crate::vm_identity::{LocalIdentityMaterialization, ValidatedLocalIdentityPayload};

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
    EventVisiting,
    EventComplete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitMode {
    Copy,
    RefEvents,
}

#[derive(Clone, Copy)]
struct VisitFrame {
    source: usize,
    root: ResolvedFragmentRoot,
    exit: bool,
    mode: VisitMode,
}

impl VisitFrame {
    const fn copy(source: usize, root: ResolvedFragmentRoot, exit: bool) -> Self {
        Self {
            source,
            root,
            exit,
            mode: VisitMode::Copy,
        }
    }

    const fn ref_events(root: ResolvedFragmentRoot, exit: bool) -> Self {
        Self {
            source: 0,
            root,
            exit,
            mode: VisitMode::RefEvents,
        }
    }

    const fn with_exit(self, exit: bool) -> Self {
        Self { exit, ..self }
    }
}

#[derive(Clone, Copy)]
enum FragmentCopyMapMode {
    Canonical,
    ModuleLiteral,
    DirectOnly,
}

fn push_module_literal_local_children(
    source: &FragmentHeapCopySource,
    root: ResolvedFragmentRoot,
    stack: &mut Vec<ResolvedFragmentRoot>,
) -> Result<(), FragmentHeapCopyRejection> {
    let fields = if root.shape() == FragmentObjectShape::NativeRecord {
        source
            .storage()
            .native_record_projection(root)
            .map_err(FragmentHeapCopyRejection::Projection)?
            .physical_children
    } else if matches!(
        root.shape(),
        FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::Fun
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap
    ) {
        source
            .storage()
            .object_fields(root)
            .map_err(FragmentHeapCopyRejection::Projection)?
    } else {
        return Ok(());
    };
    stack
        .try_reserve(fields.len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
    for field in fields.iter().rev() {
        match field.decode().map_err(FragmentHeapCopyRejection::Word)? {
            DecodedFragmentStorageWord::Local(reference) => stack.push(
                source
                    .storage()
                    .resolve_reference(reference)
                    .map_err(FragmentHeapCopyRejection::Projection)?,
            ),
            DecodedFragmentStorageWord::Small(_)
            | DecodedFragmentStorageWord::Atom(_)
            | DecodedFragmentStorageWord::EmptyTuple
            | DecodedFragmentStorageWord::Nil => {}
            DecodedFragmentStorageWord::Header(_) => {
                return Err(FragmentHeapCopyRejection::NonTermField);
            }
        }
    }
    Ok(())
}

fn module_literal_persistent_root(
    source: &FragmentHeapCopySource,
    lineage: &ModuleLiteralMapLineage,
    stores: &HashMap<usize, Arc<PersistentMapStore>>,
    word: FragmentStorageWord,
    internal_root_clone_operations: &mut usize,
    nested_store_clone_operations: &mut usize,
) -> Result<PersistentRoot, FragmentHeapCopyRejection> {
    match word.decode().map_err(FragmentHeapCopyRejection::Word)? {
        DecodedFragmentStorageWord::Small(value) => Ok(PersistentRoot::inline(
            PortableImmediate::small(value)
                .map_err(|_| FragmentHeapCopyRejection::InvalidNumeric)?,
        )),
        DecodedFragmentStorageWord::Atom(index) => {
            let atom = crate::atom_registry::resolve(index).ok_or(
                FragmentHeapCopyRejection::MapSemantics(
                    PersistentMapRejection::InvalidFragmentProjection,
                ),
            )?;
            Ok(PersistentRoot::inline(PortableImmediate::atom(
                atom.atom_index().atom().clone(),
            )))
        }
        DecodedFragmentStorageWord::EmptyTuple => {
            Ok(PersistentRoot::inline(PortableImmediate::empty_tuple()))
        }
        DecodedFragmentStorageWord::Nil => Ok(PersistentRoot::inline(PortableImmediate::nil())),
        DecodedFragmentStorageWord::Local(reference) => {
            let child = source
                .storage()
                .resolve_reference(reference)
                .map_err(FragmentHeapCopyRejection::Projection)?;
            match lineage.representation(child) {
                Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }) => {
                    let store = stores.get(&state_index).cloned().ok_or(
                        FragmentHeapCopyRejection::MapSemantics(
                            PersistentMapRejection::InvalidFragmentProjection,
                        ),
                    )?;
                    *nested_store_clone_operations = nested_store_clone_operations
                        .checked_add(1)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    module_literal_nested_persistent_root(source, store)
                        .map_err(FragmentHeapCopyRejection::MapSemantics)
                }
                Some(ModuleLiteralMapRepresentation::Flat { .. }) | None => {
                    let root =
                        module_literal_fragment_persistent_root(source, child).map_err(|_| {
                            FragmentHeapCopyRejection::MapSemantics(
                                PersistentMapRejection::InvalidFragmentProjection,
                            )
                        })?;
                    *internal_root_clone_operations = internal_root_clone_operations
                        .checked_add(1)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    Ok(root)
                }
            }
        }
        DecodedFragmentStorageWord::Header(_) => Err(FragmentHeapCopyRejection::NonTermField),
    }
}

#[cfg_attr(test, expect(dead_code, reason = "used only by non-test builds"))]
struct PreparedModuleLiteralHamtStores {
    stores: HashMap<usize, Arc<PersistentMapStore>>,
    #[cfg(test)]
    report: ModuleLiteralHamtPlanningReport,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ModuleLiteralHamtPlanningReport {
    pub(super) reachable_capacity: usize,
    pub(super) reachable_hamt_capacity: usize,
    pub(super) traversal_stack_capacity: usize,
    pub(super) store_index_capacity: usize,
    pub(super) largest_pair_capacity: usize,
    pub(super) internal_root_clone_operations: usize,
    pub(super) peak_temporary_internal_root_clones: usize,
    pub(super) nested_store_clone_operations: usize,
    pub(super) scratch_known_payload_bytes: u64,
    pub(super) scratch_known_allocations: u64,
    pub(super) scratch_control_inline_bytes: usize,
    pub(super) store_census: ModuleLiteralHamtStoreCensusReport,
    pub(super) retained_known_payload_bytes: u64,
    pub(super) retained_known_allocations: u64,
    pub(super) simultaneous_known_payload_bytes: u64,
    pub(super) simultaneous_known_allocations: u64,
    pub(super) hash_table_bucket_bytes: Option<u64>,
    pub(super) allocator_header_bytes: Option<u64>,
    pub(super) rss_bytes: Option<u64>,
}

fn prepare_module_literal_hamt_stores(
    source: &FragmentHeapCopySource,
    roots: &[ResolvedFragmentRoot],
    lineage: &ModuleLiteralMapLineage,
) -> Result<PreparedModuleLiteralHamtStores, FragmentHeapCopyRejection> {
    let mut reachable = HashMap::<FragmentLocus, ()>::new();
    reachable
        .try_reserve(roots.len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
    let mut reachable_hamts = HashMap::<usize, ()>::new();
    reachable_hamts
        .try_reserve(roots.len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
    let mut stack = Vec::new();
    stack
        .try_reserve(roots.len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
    stack.extend(roots.iter().rev().copied());
    while let Some(root) = stack.pop() {
        let locus = FragmentLocus::from(root);
        if reachable.contains_key(&locus) {
            continue;
        }
        reachable
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        reachable.insert(locus, ());
        if let Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }) =
            lineage.representation(root)
        {
            reachable_hamts
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            reachable_hamts.insert(state_index, ());
        }
        push_module_literal_local_children(source, root, &mut stack)?;
    }

    let mut stores = HashMap::new();
    stores
        .try_reserve(reachable_hamts.len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
    let mut internal_root_clone_operations = 0_usize;
    let mut nested_store_clone_operations = 0_usize;
    let mut peak_temporary_internal_root_clones = 0_usize;
    let mut largest_pair_capacity = 0_usize;
    for state_index in lineage.large_postorder().iter().copied() {
        if !reachable_hamts.contains_key(&state_index) {
            continue;
        }
        let (root, pair_count) =
            lineage
                .large_map(state_index)
                .ok_or(FragmentHeapCopyRejection::MapSemantics(
                    PersistentMapRejection::InvalidFragmentProjection,
                ))?;
        let projection = source
            .storage()
            .structural_map_projection(root)
            .map_err(FragmentHeapCopyRejection::Projection)?;
        if projection.pair_count() != pair_count {
            return Err(FragmentHeapCopyRejection::MapSemantics(
                PersistentMapRejection::InvalidFragmentProjection,
            ));
        }
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(pair_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&pairs, pair_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        largest_pair_capacity = largest_pair_capacity.max(pairs.capacity());
        let internal_root_clones_before = internal_root_clone_operations;
        for pair in 0..pair_count {
            let (key, value) =
                projection
                    .pair(pair)
                    .ok_or(FragmentHeapCopyRejection::MapSemantics(
                        PersistentMapRejection::InvalidFragmentProjection,
                    ))?;
            pairs.push((
                module_literal_persistent_root(
                    source,
                    lineage,
                    &stores,
                    key,
                    &mut internal_root_clone_operations,
                    &mut nested_store_clone_operations,
                )?,
                module_literal_persistent_root(
                    source,
                    lineage,
                    &stores,
                    value,
                    &mut internal_root_clone_operations,
                    &mut nested_store_clone_operations,
                )?,
            ));
        }
        peak_temporary_internal_root_clones = peak_temporary_internal_root_clones.max(
            internal_root_clone_operations
                .checked_sub(internal_root_clones_before)
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
        );
        let store = build_module_literal_hamt_store(source, pairs)
            .map_err(FragmentHeapCopyRejection::MapSemantics)?;
        if stores.insert(state_index, store).is_some() {
            return Err(FragmentHeapCopyRejection::MapSemantics(
                PersistentMapRejection::InvalidFragmentProjection,
            ));
        }
    }
    if stores.len() != reachable_hamts.len() {
        return Err(FragmentHeapCopyRejection::MapSemantics(
            PersistentMapRejection::InvalidFragmentProjection,
        ));
    }
    #[cfg(test)]
    let report = {
        let store_census = observe_module_literal_hamt_stores(stores.values())
            .map_err(FragmentHeapCopyRejection::MapSemantics)?;
        let scratch_known_payload_bytes =
            planning_payload_bytes(reachable.capacity(), size_of::<(FragmentLocus, ())>())?
                .checked_add(planning_payload_bytes(
                    reachable_hamts.capacity(),
                    size_of::<(usize, ())>(),
                )?)
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(stack.capacity(), size_of::<ResolvedFragmentRoot>())
                            .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            stores.capacity(),
                            size_of::<(usize, Arc<PersistentMapStore>)>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            largest_pair_capacity,
                            size_of::<(PersistentRoot, PersistentRoot)>(),
                        )
                        .ok()?,
                    )
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let scratch_known_allocations = planning_allocation(reachable.capacity())
            .checked_add(planning_allocation(reachable_hamts.capacity()))
            .and_then(|count| count.checked_add(planning_allocation(stack.capacity())))
            .and_then(|count| count.checked_add(planning_allocation(stores.capacity())))
            .and_then(|count| count.checked_add(planning_allocation(largest_pair_capacity)))
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let retained_store_index_bytes = planning_payload_bytes(
            stores.capacity(),
            size_of::<(usize, Arc<PersistentMapStore>)>(),
        )?;
        let retained_known_payload_bytes = retained_store_index_bytes
            .checked_add(store_census.retained_requested_payload_bytes)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let retained_known_allocations = planning_allocation(stores.capacity())
            .checked_add(store_census.retained_requested_allocations)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        ModuleLiteralHamtPlanningReport {
            reachable_capacity: reachable.capacity(),
            reachable_hamt_capacity: reachable_hamts.capacity(),
            traversal_stack_capacity: stack.capacity(),
            store_index_capacity: stores.capacity(),
            largest_pair_capacity,
            internal_root_clone_operations,
            peak_temporary_internal_root_clones,
            nested_store_clone_operations,
            scratch_known_payload_bytes,
            scratch_known_allocations,
            scratch_control_inline_bytes: size_of::<HashMap<FragmentLocus, ()>>()
                + size_of::<HashMap<usize, ()>>()
                + size_of::<Vec<ResolvedFragmentRoot>>()
                + size_of::<HashMap<usize, Arc<PersistentMapStore>>>()
                + size_of::<Vec<(PersistentRoot, PersistentRoot)>>(),
            store_census,
            retained_known_payload_bytes,
            retained_known_allocations,
            simultaneous_known_payload_bytes: scratch_known_payload_bytes
                .checked_add(store_census.retained_requested_payload_bytes)
                .and_then(|bytes| {
                    bytes.checked_add(store_census.transient_census_known_payload_bytes)
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            simultaneous_known_allocations: scratch_known_allocations
                .checked_add(store_census.retained_requested_allocations)
                .and_then(|count| {
                    count.checked_add(store_census.transient_census_known_allocations)
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            hash_table_bucket_bytes: None,
            allocator_header_bytes: None,
            rss_bytes: None,
        }
    };
    Ok(PreparedModuleLiteralHamtStores {
        stores,
        #[cfg(test)]
        report,
    })
}

pub(in crate::execution_word) fn prepare_activated_module_literal_hamt_cohort(
    prepared: PreparedSharedModuleLiteralImport,
) -> Result<PreparedActivatedModuleLiteralHamtCohort, ModuleLiteralImportPreparationRejection> {
    fn map_rejection(
        rejection: FragmentHeapCopyRejection,
    ) -> ModuleLiteralImportPreparationRejection {
        match rejection {
            FragmentHeapCopyRejection::Allocation => {
                ModuleLiteralImportPreparationRejection::Storage
            }
            _ => ModuleLiteralImportPreparationRejection::InvalidLineage,
        }
    }

    let source = prepared.into_activation_heap_copy_source();
    let root_count = source.root_count();
    let mut roots = Vec::new();
    roots
        .try_reserve_exact(root_count)
        .map_err(|_| ModuleLiteralImportPreparationRejection::Storage)?;
    if !has_exact_capacity(&roots, root_count) {
        return Err(ModuleLiteralImportPreparationRejection::Storage);
    }
    for index in 0..root_count {
        roots.push(
            source
                .resolve_root(index)
                .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?,
        );
    }
    let lineage = source
        .module_literal_map_lineage()
        .ok_or(ModuleLiteralImportPreparationRejection::InvalidLineage)?;
    let state_count = lineage.large_postorder().len();
    if state_count == 0 {
        return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
    }
    let prepared =
        prepare_module_literal_hamt_stores(&source, &roots, lineage).map_err(map_rejection)?;
    let mut stores = prepared.stores;
    let mut dense = Vec::new();
    dense
        .try_reserve_exact(state_count)
        .map_err(|_| ModuleLiteralImportPreparationRejection::Storage)?;
    if !has_exact_capacity(&dense, state_count) {
        return Err(ModuleLiteralImportPreparationRejection::Storage);
    }
    for state_index in 0..state_count {
        dense.push(
            stores
                .remove(&state_index)
                .ok_or(ModuleLiteralImportPreparationRejection::InvalidLineage)?,
        );
    }
    if !stores.is_empty() {
        return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
    }
    Ok(PreparedActivatedModuleLiteralHamtCohort::new(
        source.fragment_identity(),
        lineage.declared_root_count(),
        dense.into_boxed_slice(),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentCopyPlacement {
    EmptyTuple,
    Direct { index: usize, kind: DirectKind },
    Cold { zero_based_slot: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiteralResidentCoordinate {
    EmptyTuple,
    Direct {
        space: DirectSpace,
        index: usize,
        kind: DirectKind,
    },
    Cold {
        kind: ExternalKind,
        slot: u32,
        offset: u64,
    },
}

#[derive(Clone, Copy)]
pub(super) struct PlannedFragmentObject {
    pub(super) root: ResolvedFragmentRoot,
    pub(super) placement: FragmentCopyPlacement,
    pub(super) reused: Option<LiteralResidentCoordinate>,
    pub(super) binary_lease_slot: Option<usize>,
    pub(super) initializes_binary_lease: bool,
    allocation_binary_carrier: Option<FragmentLocus>,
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

impl PreparedFragmentBinary {
    fn message_extent(&self) -> Result<FragmentMessageExtent, FragmentHeapCopyRejection> {
        let (words, copied_words, descriptors) = match self {
            Self::Inline { data, .. } => (
                data.len()
                    .checked_add(3)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                data.len()
                    .checked_add(2)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                0,
            ),
            Self::Leased { .. } => (6, 8, 1),
        };
        Ok(FragmentMessageExtent {
            objects: 1,
            words,
            copied_words,
            descriptors,
            fields: 0,
        })
    }

    fn duplicate_message_window(&self) -> Result<Self, FragmentHeapCopyRejection> {
        Ok(match self {
            Self::Inline {
                kind,
                bit_len,
                data,
            } => {
                let mut copied = Vec::new();
                copied
                    .try_reserve_exact(data.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                copied.extend_from_slice(data);
                Self::Inline {
                    kind: *kind,
                    bit_len: *bit_len,
                    data: finish_exact_box(copied, data.len())
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
                }
            }
            Self::Leased {
                kind,
                bit_len,
                bit_start,
            } => Self::Leased {
                kind: *kind,
                bit_len: *bit_len,
                bit_start: *bit_start,
            },
        })
    }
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
        carrier: FragmentLocus,
    },
}

pub(super) struct PreparedFragmentNativeRecord {
    pub(super) source_children: Box<[FragmentStorageWord]>,
    pub(super) destination_children: Vec<ExecutionWord>,
}

pub(super) struct PreparedFragmentFlatMap {
    pub(super) pair_count: usize,
    pub(super) source_children: Box<[FragmentStorageWord]>,
    pub(super) destination_children: Vec<ExecutionWord>,
}

/// A Store-backed map copied into the same canonical direct graph used by
/// ordinary Fragment maps. Fields retain source-qualified roots until the
/// cohort has placed every child.
pub(super) struct PreparedCopiedMapGraph {
    pub(super) base: usize,
    pub(super) root_index: usize,
    pub(super) physical_words: usize,
    pub(super) semantic_words: u64,
    pub(super) rows: PreparedCopiedMapRows,
    pub(super) route: Option<super::map_allocation::DirectHamtRouteLayout>,
}

impl PreparedCopiedMapGraph {
    fn prepare(
        base: usize,
        rows: PreparedCopiedMapRows,
    ) -> Result<Self, FragmentHeapCopyRejection> {
        let pair_count = rows.len();
        if pair_count > PERSISTENT_FLAT_MAP_LIMIT {
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(pair_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for (hash, _, _) in &rows {
                entries.push(DirectHamtBuildEntry {
                    hash: *hash,
                    key: ExecutionWord::nil(),
                    value: ExecutionWord::nil(),
                });
            }
            let route =
                prepare_direct_hamt_route(&entries).map_err(|rejection| match rejection {
                    B5RelocationRejection::TraversalAllocationFailure => {
                        FragmentHeapCopyRejection::Allocation
                    }
                    B5RelocationRejection::TraversalBoundExceeded => {
                        FragmentHeapCopyRejection::Capacity
                    }
                    _ => FragmentHeapCopyRejection::InvalidReference,
                })?;
            let physical_words = route.physical_words();
            let semantic_words = route.semantic_words();
            let root_index = base
                .checked_add(route.head_offset())
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            Ok(Self {
                base,
                root_index,
                physical_words,
                semantic_words,
                rows,
                route: Some(route),
            })
        } else if pair_count == 0 {
            Ok(Self {
                base,
                root_index: base,
                physical_words: 3,
                semantic_words: 3,
                rows,
                route: None,
            })
        } else {
            let tuple_words = pair_count
                .checked_add(1)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let physical_words = tuple_words
                .checked_add(3)
                .and_then(|words| words.checked_add(pair_count))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let semantic_words =
                u64::try_from(physical_words).map_err(|_| FragmentHeapCopyRejection::Capacity)?;
            Ok(Self {
                base,
                root_index: base
                    .checked_add(tuple_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                physical_words,
                semantic_words,
                rows,
                route: None,
            })
        }
    }
}

/// A child of an actual copied Store map in the same unpublished transaction.
/// Source ordinals refer only to that transaction's retained source vector.
#[derive(Clone, Copy)]
pub(super) enum PreparedCopiedMapField {
    Inline(ExecutionWord),
    Source {
        source: usize,
        root: ResolvedFragmentRoot,
    },
}

fn prepared_fragment_map_field(
    source: &FragmentHeapCopySource,
    source_index: usize,
    word: FragmentStorageWord,
) -> Result<PreparedCopiedMapField, FragmentHeapCopyRejection> {
    let inline =
        match word.decode().map_err(FragmentHeapCopyRejection::Word)? {
            DecodedFragmentStorageWord::Small(value) => ExecutionWord::small(value)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
            DecodedFragmentStorageWord::Atom(index) => ExecutionWord::atom(index)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
            DecodedFragmentStorageWord::EmptyTuple => ExecutionWord::empty_tuple(),
            DecodedFragmentStorageWord::Nil => ExecutionWord::nil(),
            DecodedFragmentStorageWord::Local(reference) => {
                return Ok(PreparedCopiedMapField::Source {
                    source: source_index,
                    root: source
                        .storage()
                        .resolve_reference(reference)
                        .map_err(FragmentHeapCopyRejection::Projection)?,
                });
            }
            DecodedFragmentStorageWord::Header(_) => {
                return Err(FragmentHeapCopyRejection::NonTermField);
            }
        };
    Ok(PreparedCopiedMapField::Inline(inline))
}

// The key is valid only while this preparation retains its source vector.
// Source fields point into that vector, whose entries retain binding Arcs.
// Each memo value owns its Store edge. Normalization only prunes discovery rows and never sources.
// The caller owns that vector beyond this memo's final lookup and drop, so
// neither address can be retired and reused during lookup.
#[derive(Clone, Copy)]
struct NestedMapCopyKey(PersistentNestedStoreIdentity, Option<usize>);

impl PartialEq for NestedMapCopyKey {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(all(test, feature = "test-observability"))]
        update_test_lifecycle(|snapshot| snapshot.fragment_nested_memo_comparisons += 1);
        self.0 == other.0 && self.1 == other.1
    }
}

impl Eq for NestedMapCopyKey {}

impl std::hash::Hash for NestedMapCopyKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.0, state);
        std::hash::Hash::hash(&self.1, state);
    }
}

impl NestedMapCopyKey {
    fn new(
        edge: &PersistentNestedStoreEdge,
        binding: Option<&Arc<PersistentTermValueSource>>,
    ) -> Self {
        Self(
            edge.identity(),
            binding.map(|binding| Arc::as_ptr(binding).addr()),
        )
    }
}

// Bound the linear prefix before promoting to one allocator-accounted index.
type NestedMapCopyEntry = (
    NestedMapCopyKey,
    (PersistentNestedStoreEdge, PreparedCopiedMapField),
);

const NESTED_MAP_COPY_LINEAR_CAP: usize = 64;

#[cfg(test)]
thread_local! {
    static MEMO_PROMOTION_CAPACITY_FAULT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

enum NestedMapCopyEntries {
    Linear(PlanVec<NestedMapCopyEntry>),
    Indexed(PlanMap<NestedMapCopyKey, (PersistentNestedStoreEdge, PreparedCopiedMapField)>),
}

struct NestedMapCopyMemo {
    entries: NestedMapCopyEntries,
}

impl NestedMapCopyMemo {
    fn new(allocator: &OriginAllocator) -> Self {
        Self {
            entries: NestedMapCopyEntries::Linear(PlanVec::new_in(allocator.clone())),
        }
    }

    fn get(&self, key: NestedMapCopyKey) -> Option<PreparedCopiedMapField> {
        match &self.entries {
            NestedMapCopyEntries::Linear(entries) => entries
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, (_, field))| *field),
            NestedMapCopyEntries::Indexed(entries) => entries.get(&key).map(|(_, field)| *field),
        }
    }

    // Callers insert only after a miss, preserving the first representative.
    fn insert(
        &mut self,
        key: NestedMapCopyKey,
        edge: PersistentNestedStoreEdge,
        field: PreparedCopiedMapField,
    ) -> Result<(), FragmentHeapCopyRejection> {
        if let NestedMapCopyEntries::Linear(entries) = &mut self.entries
            && entries.len() == NESTED_MAP_COPY_LINEAR_CAP
        {
            let mut indexed = plan_map(entries.allocator());
            // Reserve the complete destination before moving any owner.
            let reserve = entries.len() + 1;
            #[cfg(test)]
            let reserve = if MEMO_PROMOTION_CAPACITY_FAULT.with(|armed| armed.replace(false)) {
                usize::MAX
            } else {
                reserve
            };
            indexed
                .try_reserve(reserve)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for (key, value) in entries.drain(..) {
                indexed.insert(key, value);
            }
            self.entries = NestedMapCopyEntries::Indexed(indexed);
        }
        match &mut self.entries {
            NestedMapCopyEntries::Linear(entries) => {
                entries
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                entries.push((key, (edge, field)));
            }
            NestedMapCopyEntries::Indexed(entries) => {
                entries
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                entries.insert(key, (edge, field));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod memo_promotion_tests {
    use super::*;

    #[test]
    fn memo_promotion_refusal_preserves_original_edges_and_retries() {
        let vm = VmIdentityDomain::new();
        let stores = (0..65)
            .map(|_| Arc::new(PersistentMapStore::new_hamt_dynamic(vm.clone())))
            .collect::<Vec<_>>();
        let probes = stores.iter().map(Arc::downgrade).collect::<Vec<_>>();
        let edges = stores
            .iter()
            .map(|store| PersistentNestedStoreEdge::from_shared(store.clone()))
            .collect::<Vec<_>>();
        let keys = edges
            .iter()
            .map(|edge| NestedMapCopyKey::new(edge, None))
            .collect::<Vec<_>>();
        let mut memo = NestedMapCopyMemo::new(&capture_allocator());
        for (index, edge) in edges.into_iter().enumerate().take(64) {
            memo.insert(
                keys[index],
                edge,
                PreparedCopiedMapField::Inline(ExecutionWord::small(index as i64).unwrap()),
            )
            .unwrap();
        }
        MEMO_PROMOTION_CAPACITY_FAULT.with(|armed| armed.set(true));
        assert!(matches!(
            memo.insert(
                keys[64],
                PersistentNestedStoreEdge::from_shared(stores[64].clone()),
                PreparedCopiedMapField::Inline(ExecutionWord::small(64).unwrap()),
            ),
            Err(FragmentHeapCopyRejection::Allocation)
        ));
        assert!(memo.get(keys[64]).is_none());
        let incoming = stores[64].clone();
        drop(stores);
        for (index, key) in keys[..64].iter().enumerate() {
            let Some(PreparedCopiedMapField::Inline(value)) = memo.get(*key) else {
                panic!("promotion refusal retains each original representative");
            };
            assert_eq!(value, ExecutionWord::small(index as i64).unwrap());
            assert!(probes[index].upgrade().is_some());
        }
        memo.insert(
            keys[64],
            PersistentNestedStoreEdge::from_shared(incoming),
            PreparedCopiedMapField::Inline(ExecutionWord::small(64).unwrap()),
        )
        .unwrap();
        for (index, key) in keys.iter().enumerate() {
            assert!(probes[index].upgrade().is_some());
            let Some(PreparedCopiedMapField::Inline(value)) = memo.get(*key) else {
                panic!("promotion preserves the qualified original Store identity");
            };
            assert_eq!(value, ExecutionWord::small(index as i64).unwrap());
        }
        drop(memo);
        assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
    }
}

pub(super) type PreparedCopiedMapRows =
    Vec<(MapKeyHash64, PreparedCopiedMapField, PreparedCopiedMapField)>;

pub(super) struct PreparedFragmentFun {
    pub(super) module: AtomIndex,
    pub(super) function: AtomIndex,
    pub(super) creator: Option<Pid>,
    pub(super) new_uniq: Option<[u8; 16]>,
    pub(super) arity: u32,
    pub(super) fun_label: u32,
    pub(super) index: u32,
    pub(super) old_index: i32,
    pub(super) old_uniq: u32,
    pub(super) carrier: FunCarrier,
    pub(super) source_children: Box<[FragmentStorageWord]>,
    pub(super) destination_children: Vec<ExecutionWord>,
}

pub(super) enum PreparedFragmentDescriptor {
    Resident(ResidentDescriptorInput),
    Hamt(HamtDescriptor),
    NativeRecord(PreparedFragmentNativeRecord),
    FlatMap(PreparedFragmentFlatMap),
    Fun(PreparedFragmentFun),
}

impl PreparedFragmentDescriptor {
    pub(super) const fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::Resident(input) => input.kind(),
            Self::Hamt(_) => DescriptorRecordKind::HamtMap,
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
            Self::FlatMap(_) => DescriptorRecordKind::ResidentFlatMap,
            Self::Fun(_) => DescriptorRecordKind::ResidentFun,
        }
    }

    fn identity_copy_words(&self) -> Option<usize> {
        let words = match self {
            Self::Resident(ResidentDescriptorInput::Ref(value)) => value.identity.beam_heap_words(),
            Self::Resident(ResidentDescriptorInput::Port(value)) => {
                value.identity.beam_heap_words()
            }
            Self::Resident(ResidentDescriptorInput::Pid(value)) => value.identity.beam_heap_words(),
            _ => return None,
        };
        usize::try_from(words).ok()
    }

    fn duplicate_identity(&self) -> Option<Self> {
        Some(Self::Resident(match self {
            Self::Resident(ResidentDescriptorInput::Ref(value)) => {
                ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                    identity: value.identity.clone(),
                })
            }
            Self::Resident(ResidentDescriptorInput::Port(value)) => {
                ResidentDescriptorInput::Port(ResidentPortDescriptor {
                    identity: value.identity.clone(),
                })
            }
            Self::Resident(ResidentDescriptorInput::Pid(value)) => {
                ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                    identity: value.identity.clone(),
                })
            }
            _ => return None,
        }))
    }
}

fn prepare_fragment_numeric_descriptor(
    source: &FragmentHeapCopySource,
    root: ResolvedFragmentRoot,
) -> Result<PreparedFragmentDescriptor, FragmentHeapCopyRejection> {
    Ok(
        match source
            .storage()
            .numeric_projection(root)
            .map_err(FragmentHeapCopyRejection::Projection)?
        {
            FragmentNumericProjection::FloatBits(bits) => {
                let value = f64::from_bits(bits);
                PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::Float(
                    ResidentFloatDescriptor::new(value)
                        .map_err(|_| FragmentHeapCopyRejection::InvalidNumeric)?,
                ))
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
                PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::BigInt(
                    ResidentBigIntDescriptor::new(
                        sign,
                        finish_exact_box(copied, limbs.len())
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
                    )
                    .map_err(|_| FragmentHeapCopyRejection::InvalidNumeric)?,
                ))
            }
        },
    )
}

struct FragmentMessageOccurrences {
    first_fields: PlanBox<usize>,
    children: PlanBox<Option<usize>>,
}

#[derive(Clone, Copy, Default)]
struct FragmentMessageExtent {
    objects: usize,
    fields: usize,
    words: usize,
    copied_words: usize,
    descriptors: usize,
}

impl FragmentMessageExtent {
    fn checked_add(self, other: Self) -> Result<Self, FragmentHeapCopyRejection> {
        Ok(Self {
            objects: self
                .objects
                .checked_add(other.objects)
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            fields: self
                .fields
                .checked_add(other.fields)
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            words: self
                .words
                .checked_add(other.words)
                .filter(|words| {
                    u64::try_from(*words).is_ok_and(|words| words <= MAX_PROCESS_HEAP_WORDS)
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            copied_words: self
                .copied_words
                .checked_add(other.copied_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            descriptors: self
                .descriptors
                .checked_add(other.descriptors)
                .filter(|count| *count <= MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize)
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
        })
    }
}

#[derive(Clone, Copy)]
struct PlannedFragmentOrigin {
    source: usize,
    root: ResolvedFragmentRoot,
}

#[derive(Clone, Copy)]
enum DiscoveredFragmentOrigin {
    Resident(LiteralResidentCoordinate),
    Planned(PlannedFragmentOrigin),
}

/// Layout owns only unpublished planning metadata. Pending immutable-origin
/// links receive no fabricated destination coordinate and allocate no object.
struct UnsealedFragmentCopyLayout {
    objects: PlanVec<PlannedFragmentObject>,
    by_locus: PlanMap<FragmentLocus, usize>,
    roots: PlanVec<ResolvedFragmentRoot>,
    exported: PlanVec<usize>,
    pending_origins: PlanVec<(ResolvedFragmentRoot, PlannedFragmentOrigin)>,
    copied_map_graphs: PlanMap<FragmentLocus, PreparedCopiedMapGraph>,
    ref_event_store_maps: PlanMap<FragmentLocus, ()>,
    flat_key_orders: PlanMap<FragmentLocus, Box<[usize]>>,
    direct_words: usize,
    imported_allocation_words: usize,
    direct_starts: PlanBox<DirectStartShape>,
    private_map_starts: PlanVec<usize>,
    descriptor_inputs: PlanBox<Option<PreparedFragmentDescriptor>>,
    binary_inputs: PlanVec<Option<PreparedFragmentBinary>>,
    #[cfg(test)]
    planning_report: FragmentCopyPlanningReport,
}

impl UnsealedFragmentCopyLayout {
    fn seal_forest(layouts: Vec<Self>) -> Result<Vec<FragmentCopyPlan>, FragmentHeapCopyRejection> {
        let pending_count = layouts
            .iter()
            .try_fold(0_usize, |count, layout| {
                count.checked_add(layout.pending_origins.len())
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut resolved = Vec::new();
        resolved
            .try_reserve_exact(pending_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for layout in &layouts {
            for (_, origin) in &layout.pending_origins {
                let source = layouts
                    .get(origin.source)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                // Discovery canonicalizes each link to a nonalias representative.
                // An unresolved or cyclic target never receives a destination word.
                let object = source
                    .by_locus
                    .get(&FragmentLocus::from(origin.root))
                    .and_then(|index| source.objects.get(*index))
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                resolved.push(
                    object.reused.unwrap_or(match object.placement {
                        FragmentCopyPlacement::EmptyTuple => LiteralResidentCoordinate::EmptyTuple,
                        FragmentCopyPlacement::Direct { index, kind } => {
                            LiteralResidentCoordinate::Direct {
                                space: DirectSpace::Young,
                                index,
                                kind,
                            }
                        }
                        FragmentCopyPlacement::Cold { zero_based_slot } => {
                            LiteralResidentCoordinate::Cold {
                                kind: ExternalKind::Boxed,
                                slot: u32::try_from(
                                    zero_based_slot
                                        .checked_add(1)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                )
                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                                offset: 0,
                            }
                        }
                    }),
                );
            }
        }
        let mut plans = Vec::new();
        plans
            .try_reserve_exact(layouts.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut cursor = 0;
        for layout in layouts {
            let end = cursor + layout.pending_origins.len();
            plans.push(layout.seal(&resolved[cursor..end])?);
            cursor = end;
        }
        Ok(plans)
    }

    fn seal(
        mut self,
        resolved: &[LiteralResidentCoordinate],
    ) -> Result<FragmentCopyPlan, FragmentHeapCopyRejection> {
        if resolved.len() != self.pending_origins.len() {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        for ((root, _), coordinate) in self
            .pending_origins
            .into_iter()
            .zip(resolved.iter().copied())
        {
            let placement = match coordinate {
                LiteralResidentCoordinate::EmptyTuple => FragmentCopyPlacement::EmptyTuple,
                LiteralResidentCoordinate::Direct { index, kind, .. } => {
                    FragmentCopyPlacement::Direct { index, kind }
                }
                LiteralResidentCoordinate::Cold { slot, .. } => FragmentCopyPlacement::Cold {
                    zero_based_slot: (slot - 1) as usize,
                },
            };
            let index = self.objects.len();
            if self
                .by_locus
                .insert(FragmentLocus::from(root), index)
                .is_some()
            {
                return Err(FragmentHeapCopyRejection::DuplicateObject);
            }
            self.objects.push(PlannedFragmentObject {
                root,
                placement,
                reused: Some(coordinate),
                binary_lease_slot: None,
                initializes_binary_lease: false,
                allocation_binary_carrier: None,
            });
            self.binary_inputs.push(None);
        }
        let root_count = self.roots.len();
        for root in self.roots {
            self.exported.push(
                *self
                    .by_locus
                    .get(&FragmentLocus::from(root))
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?,
            );
        }
        let object_count = self.objects.len();
        Ok(FragmentCopyPlan {
            objects: finish_exact_plan_box(self.objects, object_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            by_locus: self.by_locus,
            exported: finish_exact_plan_box(self.exported, root_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            copied_map_graphs: self.copied_map_graphs,
            ref_event_store_maps: self.ref_event_store_maps,
            flat_key_orders: self.flat_key_orders,
            message_copied_map_graphs: plan_map(AllocBox::allocator(&self.direct_starts)),
            message_occurrences: None,
            direct_words: self.direct_words,
            imported_allocation_words: self.imported_allocation_words,
            direct_starts: self.direct_starts,
            private_map_starts: self.private_map_starts,
            descriptor_inputs: self.descriptor_inputs,
            binary_inputs: finish_exact_plan_box(self.binary_inputs, object_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            #[cfg(test)]
            planning_report: self.planning_report,
        })
    }
}

struct CapturedFragmentMap {
    root: ResolvedFragmentRoot,
    rows: Vec<(MapKeyHash64, PersistentMapPairRoot, PersistentMapPairRoot)>,
}

/// Unpublished graph discovery retained until one destination layout is sealed.
/// Original export roots remain separate from graph work and visited loci.
struct FragmentCopyDiscovery {
    allocator: OriginAllocator,
    roots: PlanVec<ResolvedFragmentRoot>,
    discovered: PlanVec<ResolvedFragmentRoot>,
    states: PlanMap<FragmentLocus, VisitState>,
    stack: PlanVec<VisitFrame>,
    origin_results: PlanMap<FragmentLocus, Option<DiscoveredFragmentOrigin>>,
    reused_by_locus: PlanMap<FragmentLocus, DiscoveredFragmentOrigin>,
    binary_by_locus: PlanMap<FragmentLocus, UnplacedFragmentBinary>,
    binary_lease_by_carrier: PlanMap<FragmentLocus, ResidentBinaryLeaseDescriptor>,
    resource_by_locus: PlanMap<FragmentLocus, ContainedResourceDescriptor>,
    magic_by_locus: PlanMap<FragmentLocus, ContainedMagicRefDescriptor>,
    copied_maps: PlanMap<FragmentLocus, PreparedCopiedMapRows>,
    ref_event_store_maps: PlanMap<FragmentLocus, ()>,
    map_schedule: Option<CanonicalFragmentMapSchedule>,
    #[cfg(test)]
    map_schedule_report: CanonicalFragmentMapScheduleReport,
    #[cfg(test)]
    module_literal_hamt_report: ModuleLiteralHamtPlanningReport,
}

pub(super) struct FragmentCopyPlan {
    objects: PlanBox<PlannedFragmentObject>,
    by_locus: PlanMap<FragmentLocus, usize>,
    exported: PlanBox<usize>,
    copied_map_graphs: PlanMap<FragmentLocus, PreparedCopiedMapGraph>,
    ref_event_store_maps: PlanMap<FragmentLocus, ()>,
    flat_key_orders: PlanMap<FragmentLocus, Box<[usize]>>,
    message_copied_map_graphs: PlanMap<usize, PreparedCopiedMapGraph>,
    message_occurrences: Option<FragmentMessageOccurrences>,
    pub(super) direct_words: usize,
    pub(super) imported_allocation_words: usize,
    pub(super) direct_starts: PlanBox<DirectStartShape>,
    pub(super) private_map_starts: PlanVec<usize>,
    pub(super) descriptor_inputs: PlanBox<Option<PreparedFragmentDescriptor>>,
    pub(super) binary_inputs: PlanBox<Option<PreparedFragmentBinary>>,
    #[cfg(test)]
    pub(super) planning_report: FragmentCopyPlanningReport,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FragmentCopyPlanningReport {
    pub(super) map_schedule: CanonicalFragmentMapScheduleReport,
    pub(super) module_literal_hamt: ModuleLiteralHamtPlanningReport,
    pub(super) root_capacity: usize,
    pub(super) discovered_capacity: usize,
    pub(super) flat_map_source_child_capacity: usize,
    pub(super) flat_map_destination_child_capacity: usize,
    pub(super) root_payload_bytes: u64,
    pub(super) flat_map_source_child_payload_bytes: u64,
    pub(super) flat_map_destination_child_payload_bytes: u64,
    pub(super) flat_map_child_allocations: u64,
    pub(super) schedule_build_phase_known_payload_bytes: u64,
    pub(super) post_schedule_generic_peak_known_payload_bytes: u64,
    pub(super) post_schedule_peak_known_payload_bytes: u64,
    pub(super) simultaneous_peak_known_payload_bytes: u64,
    pub(super) post_schedule_generic_allocation_peak: u64,
    pub(super) post_schedule_known_allocation_peak: u64,
    pub(super) schedule_build_control_inline_bytes: usize,
    pub(super) post_schedule_control_inline_bytes: usize,
    pub(super) hash_table_bucket_bytes: Option<u64>,
    pub(super) allocator_header_bytes: Option<u64>,
    pub(super) rss_bytes: Option<u64>,
}

#[cfg(test)]
fn planning_payload_bytes(count: usize, element: usize) -> Result<u64, FragmentHeapCopyRejection> {
    u64::try_from(count)
        .ok()
        .and_then(|count| count.checked_mul(u64::try_from(element).ok()?))
        .ok_or(FragmentHeapCopyRejection::Capacity)
}

#[cfg(test)]
fn planning_allocation(capacity: usize) -> u64 {
    u64::from(capacity != 0)
}

type FragmentCopyReuse<'a, 'source> = (
    &'a LiveB5Source<'source>,
    &'a crate::vm_identity::VmIdentityDomain,
    Option<(&'a [FragmentHeapCopySource], &'a [FragmentCopyPlan])>,
    Option<crate::execution_word::UniqueFragmentIdentity>,
);

impl FragmentCopyPlan {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    pub(super) fn prepare(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<Self, FragmentHeapCopyRejection> {
        Self::prepare_with_map_mode(
            source,
            first_direct_index,
            first_descriptor_slot,
            copy_faults,
            FragmentCopyMapMode::Canonical,
            None,
            None,
            None,
            None,
            None,
        )?
        .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    pub(super) fn prepare_module_literal(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<Self, FragmentHeapCopyRejection> {
        Self::prepare_with_map_mode(
            source,
            first_direct_index,
            first_descriptor_slot,
            copy_faults,
            FragmentCopyMapMode::ModuleLiteral,
            None,
            None,
            None,
            None,
            None,
        )?
        .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one copy transaction retains exact mode, destination qualification, and earlier source plans"
    )]
    pub(super) fn prepare_qualified(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
        resident: &LiveB5Source<'_>,
        vm: &crate::vm_identity::VmIdentityDomain,
        module_literal: bool,
        previous: Option<(&[FragmentHeapCopySource], &[FragmentCopyPlan])>,
    ) -> Result<Self, FragmentHeapCopyRejection> {
        Self::prepare_qualified_with_ref_events(
            source,
            first_direct_index,
            first_descriptor_slot,
            copy_faults,
            resident,
            vm,
            module_literal,
            previous,
            None,
            None,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one copy transaction retains the source, resident qualification, cohort plans, and optional event consumer"
    )]
    pub(super) fn prepare_qualified_with_ref_events(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
        resident: &LiveB5Source<'_>,
        vm: &crate::vm_identity::VmIdentityDomain,
        module_literal: bool,
        previous: Option<(&[FragmentHeapCopySource], &[FragmentCopyPlan])>,
        ref_event_root: Option<ResolvedFragmentRoot>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        retiring_fragment: Option<crate::execution_word::UniqueFragmentIdentity>,
    ) -> Result<Self, FragmentHeapCopyRejection> {
        Self::prepare_with_map_mode(
            source,
            first_direct_index,
            first_descriptor_slot,
            copy_faults,
            if module_literal {
                FragmentCopyMapMode::ModuleLiteral
            } else {
                FragmentCopyMapMode::Canonical
            },
            Some((resident, vm, previous, retiring_fragment)),
            None,
            None,
            ref_event_root,
            ref_events,
        )?
        .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    /// Charge qualified reuse and selected discovery by their actual work.
    /// The immutable backing may contain unrelated module literals. Unsupported families
    /// retain the caller's original source for complete installation.
    #[allow(
        clippy::too_many_arguments,
        reason = "the direct attempt keeps the existing qualified copy inputs and borrowed charge"
    )]
    pub(super) fn prepare_qualified_direct_charging(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
        resident: &LiveB5Source<'_>,
        vm: &crate::vm_identity::VmIdentityDomain,
        previous: Option<(&[FragmentHeapCopySource], &[FragmentCopyPlan])>,
        resident_miss: Option<ResolvedFragmentRoot>,
        charge: &mut impl FnMut(usize),
    ) -> Result<Option<Self>, FragmentHeapCopyRejection> {
        if !source.vm().same_vm(vm) {
            return Err(FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
            ));
        }
        charge(source.root_count().saturating_mul(128));
        Self::prepare_with_map_mode(
            source,
            first_direct_index,
            first_descriptor_slot,
            copy_faults,
            FragmentCopyMapMode::DirectOnly,
            Some((resident, vm, previous, None)),
            Some(charge),
            resident_miss,
            None,
            None,
        )
    }

    #[allow(
        clippy::type_complexity,
        clippy::too_many_arguments,
        reason = "borrowed source, destination, earlier plans and work receipt remain invocation-local"
    )]
    fn prepare_with_map_mode(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
        map_mode: FragmentCopyMapMode,
        reuse: Option<FragmentCopyReuse<'_, '_>>,
        mut charge: Option<&mut dyn FnMut(usize)>,
        resident_miss: Option<ResolvedFragmentRoot>,
        ref_event_root: Option<ResolvedFragmentRoot>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<Option<Self>, FragmentHeapCopyRejection> {
        let Some(discovery) = Self::discover_with_map_mode(
            source,
            copy_faults,
            map_mode,
            reuse,
            &mut charge,
            resident_miss,
            ref_event_root,
            ref_events,
        )?
        else {
            return Ok(None);
        };
        let layout = Self::layout_discovery(
            source,
            first_direct_index,
            first_descriptor_slot,
            copy_faults,
            map_mode,
            reuse,
            None,
            charge,
            discovery,
        )?;
        Ok(Some(layout.seal(&[])?))
    }

    #[allow(
        clippy::type_complexity,
        clippy::too_many_arguments,
        reason = "layout consumes the existing discovery and original qualified source inputs"
    )]
    fn layout_discovery(
        source: &FragmentHeapCopySource,
        first_direct_index: usize,
        first_descriptor_slot: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
        map_mode: FragmentCopyMapMode,
        reuse: Option<FragmentCopyReuse<'_, '_>>,
        earlier_layouts: Option<(&[FragmentHeapCopySource], &[UnsealedFragmentCopyLayout])>,
        mut charge: Option<&mut dyn FnMut(usize)>,
        discovery: FragmentCopyDiscovery,
    ) -> Result<UnsealedFragmentCopyLayout, FragmentHeapCopyRejection> {
        let FragmentCopyDiscovery {
            allocator,
            mut roots,
            discovered,
            states: _states,
            stack: _stack,
            origin_results: _origin_results,
            reused_by_locus,
            mut binary_by_locus,
            mut binary_lease_by_carrier,
            mut resource_by_locus,
            mut magic_by_locus,
            mut copied_maps,
            ref_event_store_maps,
            map_schedule,
            #[cfg(test)]
            map_schedule_report,
            #[cfg(test)]
            module_literal_hamt_report,
        } = discovery;
        let module_literal_lineage = match map_mode {
            FragmentCopyMapMode::Canonical => None,
            FragmentCopyMapMode::ModuleLiteral | FragmentCopyMapMode::DirectOnly => {
                source.module_literal_map_lineage()
            }
        };
        if let Some(charge) = charge.as_mut() {
            charge(discovered.len().saturating_mul(128));
        }
        let object_count = discovered.len();
        #[cfg(test)]
        let discovered_capacity = discovered.capacity();
        let mut by_locus = plan_map(&allocator);
        by_locus
            .try_reserve(discovered.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut objects = PlanVec::new_in(allocator.clone());
        objects
            .try_reserve_exact(discovered.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_plan_capacity(&objects, discovered.len()) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut descriptor_count = binary_lease_by_carrier.len();
        for root in &discovered {
            if reused_by_locus.contains_key(&FragmentLocus::from(*root)) {
                continue;
            }
            let has_copied_map = copied_maps.contains_key(&FragmentLocus::from(*root));
            let hamt_as_descriptor = root.shape() == FragmentObjectShape::HamtMap
                && !has_copied_map
                && !matches!(
                    module_literal_lineage.and_then(|lineage| lineage.representation(*root)),
                    Some(ModuleLiteralMapRepresentation::Flat { .. })
                )
                && source
                    .has_joined_persistent_map(*root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
            let needs_descriptor = match root.shape() {
                FragmentObjectShape::Float
                | FragmentObjectShape::BigInt
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Port
                | FragmentObjectShape::Pid
                | FragmentObjectShape::Fun
                | FragmentObjectShape::NativeRecord
                | FragmentObjectShape::Resource
                | FragmentObjectShape::MagicRef => true,
                FragmentObjectShape::HamtMap => hamt_as_descriptor,
                _ => false,
            };
            descriptor_count = descriptor_count
                .checked_add(usize::from(needs_descriptor))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
        }
        let mut descriptor_inputs = PlanVec::new_in(allocator.clone());
        descriptor_inputs
            .try_reserve_exact(descriptor_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_plan_capacity(&descriptor_inputs, descriptor_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut direct_words = 0_usize;
        let mut imported_allocation_words = 0_usize;
        let mut copied_map_graphs = plan_map(&allocator);
        copied_map_graphs
            .try_reserve(copied_maps.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut binary_inputs = PlanVec::new_in(allocator.clone());
        binary_inputs
            .try_reserve_exact(object_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_plan_capacity(&binary_inputs, object_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut binary_slot_by_carrier = plan_map(&allocator);
        binary_slot_by_carrier
            .try_reserve(binary_lease_by_carrier.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut pending_origins = PlanVec::new_in(allocator.clone());
        for root in discovered {
            if root.shape() == FragmentObjectShape::Tuple
                && source
                    .storage()
                    .object_fields(root)
                    .map_err(FragmentHeapCopyRejection::Projection)?
                    .is_empty()
            {
                let index = objects.len();
                if by_locus.insert(FragmentLocus::from(root), index).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                objects.push(PlannedFragmentObject {
                    root,
                    placement: FragmentCopyPlacement::EmptyTuple,
                    reused: None,
                    binary_lease_slot: None,
                    initializes_binary_lease: false,
                    allocation_binary_carrier: None,
                });
                binary_inputs.push(None);
                continue;
            }

            let mut binary_input = None;
            let mut binary_lease_slot = None;
            let mut initializes_binary_lease = false;
            let mut allocation_binary_carrier = None;
            let reused = match reused_by_locus.get(&FragmentLocus::from(root)).copied() {
                Some(DiscoveredFragmentOrigin::Resident(coordinate)) => Some(coordinate),
                Some(DiscoveredFragmentOrigin::Planned(origin)) => {
                    pending_origins
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    pending_origins.push((root, origin));
                    continue;
                }
                None => None,
            };
            if let Some(coordinate) = reused {
                let placement = match coordinate {
                    LiteralResidentCoordinate::EmptyTuple => FragmentCopyPlacement::EmptyTuple,
                    LiteralResidentCoordinate::Direct { index, kind, .. } => {
                        FragmentCopyPlacement::Direct { index, kind }
                    }
                    LiteralResidentCoordinate::Cold { slot, .. } => FragmentCopyPlacement::Cold {
                        zero_based_slot: (slot - 1) as usize,
                    },
                };
                let index = objects.len();
                if by_locus.insert(FragmentLocus::from(root), index).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                objects.push(PlannedFragmentObject {
                    root,
                    placement,
                    reused,
                    binary_lease_slot: None,
                    initializes_binary_lease: false,
                    allocation_binary_carrier: None,
                });
                binary_inputs.push(None);
                continue;
            }
            if root.shape() == FragmentObjectShape::HamtMap
                && let Some(rows) = copied_maps.remove(&FragmentLocus::from(root))
            {
                let base = first_direct_index
                    .checked_add(direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let graph = PreparedCopiedMapGraph::prepare(base, rows)?;
                let placement = FragmentCopyPlacement::Direct {
                    index: graph.root_index,
                    kind: DirectKind::Boxed,
                };
                direct_words = direct_words
                    .checked_add(graph.physical_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                imported_allocation_words = imported_allocation_words
                    .checked_add(
                        usize::try_from(graph.semantic_words)
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                    )
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                copied_map_graphs
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if copied_map_graphs
                    .insert(FragmentLocus::from(root), graph)
                    .is_some()
                {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                let index = objects.len();
                if by_locus.insert(FragmentLocus::from(root), index).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                objects.push(PlannedFragmentObject {
                    root,
                    placement,
                    reused: None,
                    binary_lease_slot: None,
                    initializes_binary_lease: false,
                    allocation_binary_carrier: None,
                });
                binary_inputs.push(None);
                continue;
            }
            if root.shape() == FragmentObjectShape::HamtMap
                && let Some(lineage) = module_literal_lineage
                && let Some(ModuleLiteralMapRepresentation::Flat { pair_count, .. }) =
                    lineage.representation(root)
            {
                let projection = source
                    .storage()
                    .structural_map_projection(root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                let order =
                    lineage
                        .flat_order(root)
                        .ok_or(FragmentHeapCopyRejection::MapSemantics(
                            PersistentMapRejection::InvalidFragmentProjection,
                        ))?;
                if pair_count > PERSISTENT_FLAT_MAP_LIMIT
                    || projection.pair_count() != pair_count
                    || order.len() != pair_count
                {
                    return Err(FragmentHeapCopyRejection::MapSemantics(
                        PersistentMapRejection::InvalidFragmentProjection,
                    ));
                }
                let source_index = earlier_layouts.map_or(0, |(_, layouts)| layouts.len());
                let mut rows = Vec::new();
                rows.try_reserve_exact(pair_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_capacity(&rows, pair_count) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }
                for selected in order.iter().copied() {
                    let (key, value) = projection.pair(selected).ok_or(
                        FragmentHeapCopyRejection::MapSemantics(
                            PersistentMapRejection::InvalidFragmentProjection,
                        ),
                    )?;
                    // A frozen Flat map has no route. Its hash field is never
                    // read by the canonical direct Flat writer.
                    rows.push((
                        MapKeyHash64::from_raw(0),
                        prepared_fragment_map_field(source, source_index, key)?,
                        prepared_fragment_map_field(source, source_index, value)?,
                    ));
                }
                let base = first_direct_index
                    .checked_add(direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let graph = PreparedCopiedMapGraph::prepare(base, rows)?;
                let placement = FragmentCopyPlacement::Direct {
                    index: graph.root_index,
                    kind: DirectKind::Boxed,
                };
                direct_words = direct_words
                    .checked_add(graph.physical_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                    imported_allocation_words = imported_allocation_words
                        .checked_add(
                            usize::try_from(graph.semantic_words)
                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                        )
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                }
                copied_map_graphs
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if copied_map_graphs
                    .insert(FragmentLocus::from(root), graph)
                    .is_some()
                {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                let index = objects.len();
                if by_locus.insert(FragmentLocus::from(root), index).is_some() {
                    return Err(FragmentHeapCopyRejection::DuplicateObject);
                }
                objects.push(PlannedFragmentObject {
                    root,
                    placement,
                    reused: None,
                    binary_lease_slot: None,
                    initializes_binary_lease: false,
                    allocation_binary_carrier: None,
                });
                binary_inputs.push(None);
                continue;
            }
            let hamt_as_descriptor = root.shape() == FragmentObjectShape::HamtMap
                && (source
                    .has_joined_persistent_map(root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?);
            let placement = match root.shape() {
                FragmentObjectShape::HamtMap if !hamt_as_descriptor => {
                    let links = source
                        .storage()
                        .hamt_node_children(root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let private = source
                        .storage()
                        .is_private_map_allocation(root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let control_words = if private { 1 } else { 2 };
                    let object_words = links
                        .len()
                        .checked_add(control_words)
                        .and_then(|words| words.checked_add(1))
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    if source
                        .storage()
                        .detach_object_words(root)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                        .len()
                        != object_words
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let index = first_direct_index
                        .checked_add(direct_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    direct_words = direct_words
                        .checked_add(object_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                        let semantic_words = links
                            .len()
                            .checked_add(if private { 1 } else { 2 })
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        imported_allocation_words = imported_allocation_words
                            .checked_add(semantic_words)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    FragmentCopyPlacement::Direct {
                        index,
                        kind: DirectKind::Boxed,
                    }
                }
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
                    if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                        imported_allocation_words = imported_allocation_words
                            .checked_add(object_words)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    FragmentCopyPlacement::Direct {
                        index,
                        kind: if root.shape() == FragmentObjectShape::Cons {
                            DirectKind::Cons
                        } else {
                            DirectKind::Boxed
                        },
                    }
                }
                FragmentObjectShape::FlatMap => {
                    let fields = source
                        .storage()
                        .object_fields(root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let pair_count = source
                        .storage()
                        .structural_map_projection(root)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                        .pair_count();
                    if fields.len() != pair_count.saturating_add(1) {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let object_words = fields
                        .len()
                        .checked_add(2)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let index = first_direct_index
                        .checked_add(direct_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    direct_words = direct_words
                        .checked_add(object_words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                        imported_allocation_words = imported_allocation_words
                            .checked_add(
                                pair_count
                                    .checked_add(3)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            )
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    FragmentCopyPlacement::Direct {
                        index,
                        kind: DirectKind::Boxed,
                    }
                }
                FragmentObjectShape::Float
                | FragmentObjectShape::BigInt
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Port
                | FragmentObjectShape::Pid
                | FragmentObjectShape::Fun
                | FragmentObjectShape::NativeRecord
                | FragmentObjectShape::HamtMap
                | FragmentObjectShape::Resource
                | FragmentObjectShape::MagicRef => {
                    let zero_based_slot = first_descriptor_slot
                        .checked_add(descriptor_inputs.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let input = match root.shape() {
                        FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                            prepare_fragment_numeric_descriptor(source, root)?
                        }
                        FragmentObjectShape::Ref
                        | FragmentObjectShape::Port
                        | FragmentObjectShape::Pid => {
                            let materialized = match source
                                .clone_external_identity_for_b5(root)
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                            {
                                Some(B5ExternalIdentityHandoff::Ref(identity))
                                    if root.shape() == FragmentObjectShape::Ref =>
                                {
                                    LocalIdentityMaterialization::Ref(identity)
                                }
                                Some(B5ExternalIdentityHandoff::Port(identity))
                                    if root.shape() == FragmentObjectShape::Port =>
                                {
                                    LocalIdentityMaterialization::Port(identity)
                                }
                                Some(B5ExternalIdentityHandoff::Pid(identity))
                                    if root.shape() == FragmentObjectShape::Pid =>
                                {
                                    LocalIdentityMaterialization::Pid(identity)
                                }
                                Some(
                                    B5ExternalIdentityHandoff::Ref(_)
                                    | B5ExternalIdentityHandoff::Port(_)
                                    | B5ExternalIdentityHandoff::Pid(_),
                                ) => {
                                    return Err(FragmentHeapCopyRejection::Projection(
                                        FragmentProjectionRejection::MalformedObject,
                                    ));
                                }
                                None => source
                                    .storage()
                                    .identity_projection(root)
                                    .map_err(FragmentHeapCopyRejection::Projection)?
                                    .materialize(source.vm()),
                            };
                            if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                                let words = match &materialized {
                                    LocalIdentityMaterialization::Ref(identity) => {
                                        identity.beam_heap_words()
                                    }
                                    LocalIdentityMaterialization::Port(identity) => {
                                        identity.beam_heap_words()
                                    }
                                    LocalIdentityMaterialization::Pid(identity) => {
                                        identity.beam_heap_words()
                                    }
                                };
                                imported_allocation_words = imported_allocation_words
                                    .checked_add(
                                        usize::try_from(words)
                                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                                    )
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            }
                            match materialized {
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
                        FragmentObjectShape::Fun => {
                            let projection = source
                                .storage()
                                .fun_projection(root)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            let creator = match projection.creator {
                                Some(payload) => match payload.materialize(source.vm()) {
                                    LocalIdentityMaterialization::Pid(pid) => Some(pid),
                                    LocalIdentityMaterialization::Ref(_)
                                    | LocalIdentityMaterialization::Port(_) => {
                                        return Err(FragmentHeapCopyRejection::Projection(
                                            FragmentProjectionRejection::MalformedObject,
                                        ));
                                    }
                                },
                                None => None,
                            };
                            let child_count = projection.env.len();
                            if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                                imported_allocation_words = imported_allocation_words
                                    .checked_add(
                                        projection
                                            .carrier
                                            .heap_words(child_count)
                                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                    )
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            }
                            let mut source_children = Vec::new();
                            source_children
                                .try_reserve_exact(child_count)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            if !has_exact_capacity(&source_children, child_count) {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            source_children.extend_from_slice(projection.env);
                            let mut destination_children = Vec::new();
                            destination_children
                                .try_reserve_exact(child_count)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            if !has_exact_capacity(&destination_children, child_count) {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            PreparedFragmentDescriptor::Fun(PreparedFragmentFun {
                                module: projection.module,
                                function: projection.function,
                                creator,
                                new_uniq: projection.new_uniq,
                                arity: projection.arity,
                                fun_label: projection.fun_label,
                                index: projection.index,
                                old_index: projection.old_index,
                                old_uniq: projection.old_uniq,
                                carrier: projection.carrier,
                                source_children: {
                                    copy_faults.check_allocation(
                                        FragmentHeapCopyFaultPoint::BeforeFunSourceChildrenBox,
                                    )?;
                                    finish_exact_box(source_children, child_count)
                                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?
                                },
                                destination_children,
                            })
                        }
                        FragmentObjectShape::NativeRecord => {
                            let projection = source
                                .storage()
                                .native_record_projection(root)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            let field_count = projection.physical_children.len();
                            let mut source_children = Vec::new();
                            source_children
                                .try_reserve_exact(field_count)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            if !has_exact_capacity(&source_children, field_count) {
                                return Err(FragmentHeapCopyRejection::Allocation);
                            }
                            source_children.extend_from_slice(projection.physical_children);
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
                        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                            if let Some(store) =
                                if matches!(map_mode, FragmentCopyMapMode::DirectOnly) {
                                    None
                                } else {
                                    source.clone_persistent_map_for_b5(root).map_err(|_| {
                                        FragmentHeapCopyRejection::MapSemantics(
                                            PersistentMapRejection::InvalidFragmentProjection,
                                        )
                                    })?
                                }
                            {
                                PreparedFragmentDescriptor::Hamt(
                                    HamtDescriptor::fresh(store)
                                        .map_err(FragmentHeapCopyRejection::MapSemantics)?,
                                )
                            } else {
                                let projection = source
                                    .storage()
                                    .structural_map_projection(root)
                                    .map_err(FragmentHeapCopyRejection::Projection)?;
                                let pair_count = projection.pair_count();
                                if let Some(ModuleLiteralMapRepresentation::Hamt {
                                    state_index,
                                    pair_count: frozen_pair_count,
                                }) = module_literal_lineage
                                    .and_then(|lineage| lineage.representation(root))
                                {
                                    if pair_count != frozen_pair_count {
                                        return Err(FragmentHeapCopyRejection::MapSemantics(
                                            PersistentMapRejection::InvalidFragmentProjection,
                                        ));
                                    }
                                    let store = source
                                        .module_literal_hamt_cohort()
                                        .and_then(|cohort| cohort.store(state_index))
                                        .cloned()
                                        .ok_or(FragmentHeapCopyRejection::MapSemantics(
                                            PersistentMapRejection::InvalidFragmentProjection,
                                        ))?;
                                    let (semantic, semantic_root) = source
                                        .module_literal_hamt_cohort()
                                        .and_then(|cohort| cohort.semantic(state_index))
                                        .map(|(semantic, root)| (Arc::clone(semantic), root))
                                        .ok_or(FragmentHeapCopyRejection::MapSemantics(
                                            PersistentMapRejection::InvalidFragmentProjection,
                                        ))?;
                                    PreparedFragmentDescriptor::Hamt(
                                        HamtDescriptor::activated(store, semantic, semantic_root)
                                            .map_err(FragmentHeapCopyRejection::MapSemantics)?,
                                    )
                                } else {
                                    let field_count = pair_count
                                        .checked_mul(2)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                    let mut source_children = Vec::new();
                                    source_children
                                        .try_reserve_exact(field_count)
                                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                                    if !has_exact_capacity(&source_children, field_count) {
                                        return Err(FragmentHeapCopyRejection::Allocation);
                                    }
                                    for index in 0..pair_count {
                                        let (key, value) = match module_literal_lineage {
                                            Some(lineage) => {
                                                let selected = *lineage
                                                    .flat_order(root)
                                                    .and_then(|order| order.get(index))
                                                    .ok_or(FragmentHeapCopyRejection::MapSemantics(
                                                        PersistentMapRejection::InvalidFragmentProjection,
                                                    ))?;
                                                projection
                                                    .pair(selected)
                                                    .ok_or(FragmentHeapCopyRejection::MapSemantics(
                                                        PersistentMapRejection::InvalidFragmentProjection,
                                                    ))?
                                            }
                                            None => map_schedule
                                                .as_ref()
                                                .expect(
                                                    "generic Fragment copying retains one map schedule",
                                                )
                                                .ordered_copy_pair(source, root, index)
                                                .map_err(FragmentHeapCopyRejection::MapSemantics)?,
                                        };
                                        source_children.push(key);
                                        source_children.push(value);
                                    }
                                    let mut destination_children = Vec::new();
                                    destination_children
                                        .try_reserve_exact(field_count)
                                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                                    if !has_exact_capacity(&destination_children, field_count) {
                                        return Err(FragmentHeapCopyRejection::Allocation);
                                    }
                                    PreparedFragmentDescriptor::FlatMap(PreparedFragmentFlatMap {
                                        pair_count,
                                        source_children: {
                                            copy_faults.check_allocation(
                                                FragmentHeapCopyFaultPoint::BeforeFlatMapSourceChildrenBox,
                                            )?;
                                            finish_exact_box(source_children, field_count).map_err(
                                                |_| FragmentHeapCopyRejection::Allocation,
                                            )?
                                        },
                                        destination_children,
                                    })
                                }
                            }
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
                            // OTP erl_bits.h heap_bits_size: header, bit size and
                            // payload machine words. C1's window tag is physical.
                            if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                                let words = usize::try_from(bit_len.div_ceil(64))
                                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?
                                    .checked_add(2)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                imported_allocation_words = imported_allocation_words
                                    .checked_add(words)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            }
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
                            carrier,
                        } => {
                            let zero_based_slot = match binary_slot_by_carrier.get(&carrier) {
                                Some((slot, _)) => *slot,
                                None => {
                                    let zero_based_slot = first_descriptor_slot
                                        .checked_add(descriptor_inputs.len())
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                    let descriptor = binary_lease_by_carrier
                                        .remove(&carrier)
                                        .ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
                                    descriptor_inputs.push(Some(
                                        PreparedFragmentDescriptor::Resident(
                                            ResidentDescriptorInput::BinaryLease(descriptor),
                                        ),
                                    ));
                                    if binary_slot_by_carrier
                                        .insert(carrier, (zero_based_slot, false))
                                        .is_some()
                                    {
                                        return Err(FragmentHeapCopyRejection::InvalidBinary);
                                    }
                                    initializes_binary_lease = true;
                                    zero_based_slot
                                }
                            };
                            binary_lease_slot = Some(zero_based_slot);
                            direct_words = direct_words
                                .checked_add(6)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            // OTP allocates one five-word SubBits per window
                            // and one three-word BinRef per admitted carrier.
                            if LiveB5Source::literal_origin_for_fragment(source, root).is_none() {
                                // A literal window may have initialized the physical
                                // seat without admitting a semantic BinRef debit.
                                // Only charged carrier loci in the same immutable
                                // backing qualify a prior plan's debit.
                                let previous_debit = reuse
                                    .and_then(|(_, _, previous, _)| previous)
                                    .is_some_and(|(sources, plans)| {
                                        sources.iter().zip(plans).any(|(previous_source, plan)| {
                                            previous_source.fragment_identity()
                                                == source.fragment_identity()
                                                && plan.objects.iter().any(|object| {
                                                    object.allocation_binary_carrier
                                                        == Some(carrier)
                                                })
                                        })
                                    })
                                    || earlier_layouts.is_some_and(|(sources, layouts)| {
                                        sources.iter().zip(layouts).any(|(previous, layout)| {
                                            previous.fragment_identity()
                                                == source.fragment_identity()
                                                && layout.objects.iter().any(|object| {
                                                    object.allocation_binary_carrier
                                                        == Some(carrier)
                                                })
                                        })
                                    });
                                let (_, charged) = binary_slot_by_carrier
                                    .get_mut(&carrier)
                                    .expect("the admitted carrier retains its physical seat");
                                let first_debit = !*charged && !previous_debit;
                                *charged = true;
                                if first_debit {
                                    allocation_binary_carrier = Some(carrier);
                                }
                                let words = 5 + 3 * usize::from(first_debit);
                                imported_allocation_words = imported_allocation_words
                                    .checked_add(words)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            }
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
                reused,
                binary_lease_slot,
                initializes_binary_lease,
                allocation_binary_carrier,
            });
            binary_inputs.push(binary_input);
        }
        if !binary_by_locus.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidBinary);
        }
        if !binary_lease_by_carrier.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidBinary);
        }
        if !resource_by_locus.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidResource);
        }
        if !magic_by_locus.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidMagicRef);
        }
        if !copied_maps.is_empty() {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }

        let mut direct_starts = PlanVec::new_in(allocator.clone());
        direct_starts
            .try_reserve_exact(direct_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_plan_capacity(&direct_starts, direct_words) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        direct_starts.resize(direct_words, DirectStartShape::Interior);
        let mut private_map_starts = PlanVec::new_in(allocator.clone());
        for object in &objects {
            if object.reused.is_some() {
                continue;
            }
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
                if !copied_map_graphs.contains_key(&FragmentLocus::from(object.root))
                    && source
                        .storage()
                        .is_private_map_allocation(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                {
                    private_map_starts
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    private_map_starts.push(local);
                }
            }
        }
        for graph in copied_map_graphs.values() {
            if let Some(route) = graph.route.as_ref() {
                for start in route.starts() {
                    let local = graph
                        .base
                        .checked_add(start.offset)
                        .and_then(|index| index.checked_sub(first_direct_index))
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let shape = match start.shape {
                        FragmentObjectShape::Cons => DirectStartShape::Cons,
                        FragmentObjectShape::Tuple | FragmentObjectShape::HamtMap => {
                            DirectStartShape::Boxed
                        }
                        _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                    };
                    let slot = direct_starts
                        .get_mut(local)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    if *slot != DirectStartShape::Interior && *slot != shape {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    *slot = shape;
                    if start.private {
                        private_map_starts
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        private_map_starts.push(local);
                    }
                }
            } else if !graph.rows.is_empty() {
                let local = graph
                    .base
                    .checked_sub(first_direct_index)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let slot = direct_starts
                    .get_mut(local)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if *slot != DirectStartShape::Interior {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                *slot = DirectStartShape::Boxed;
            }
        }
        private_map_starts.sort_unstable();
        if private_map_starts.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(FragmentHeapCopyRejection::DuplicateObject);
        }

        roots.truncate(source.root_count());
        let mut exported = PlanVec::new_in(allocator.clone());
        exported
            .try_reserve_exact(roots.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_plan_capacity(&exported, roots.len()) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        #[cfg(test)]
        let roots_capacity = roots.capacity();
        #[cfg(test)]
        let planning_report = {
            let mut owned_payload_bytes = 0_u64;
            let mut owned_allocations = 0_u64;
            let mut flat_map_source_child_capacity = 0_usize;
            let mut flat_map_destination_child_capacity = 0_usize;
            let mut flat_map_source_child_payload_bytes = 0_u64;
            let mut flat_map_destination_child_payload_bytes = 0_u64;
            let mut flat_map_child_allocations = 0_u64;
            for input in descriptor_inputs.iter().flatten() {
                match input {
                    PreparedFragmentDescriptor::FlatMap(map) => {
                        flat_map_source_child_capacity = flat_map_source_child_capacity
                            .checked_add(map.source_children.len())
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        flat_map_destination_child_capacity = flat_map_destination_child_capacity
                            .checked_add(map.destination_children.capacity())
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        let source_payload = planning_payload_bytes(
                            map.source_children.len(),
                            size_of::<FragmentStorageWord>(),
                        )?;
                        let destination_payload = planning_payload_bytes(
                            map.destination_children.capacity(),
                            size_of::<ExecutionWord>(),
                        )?;
                        flat_map_source_child_payload_bytes = flat_map_source_child_payload_bytes
                            .checked_add(source_payload)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        flat_map_destination_child_payload_bytes =
                            flat_map_destination_child_payload_bytes
                                .checked_add(destination_payload)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        let allocations = planning_allocation(map.source_children.len())
                            + planning_allocation(map.destination_children.capacity());
                        flat_map_child_allocations = flat_map_child_allocations
                            .checked_add(allocations)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        owned_payload_bytes = owned_payload_bytes
                            .checked_add(source_payload)
                            .and_then(|bytes| bytes.checked_add(destination_payload))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        owned_allocations = owned_allocations
                            .checked_add(allocations)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    PreparedFragmentDescriptor::Hamt(_) => {}
                    PreparedFragmentDescriptor::NativeRecord(record) => {
                        for (count, element) in [
                            (
                                record.source_children.len(),
                                size_of::<FragmentStorageWord>(),
                            ),
                            (
                                record.destination_children.capacity(),
                                size_of::<ExecutionWord>(),
                            ),
                        ] {
                            owned_payload_bytes = owned_payload_bytes
                                .checked_add(planning_payload_bytes(count, element)?)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            owned_allocations = owned_allocations
                                .checked_add(planning_allocation(count))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        }
                    }
                    PreparedFragmentDescriptor::Fun(fun) => {
                        for (count, element) in [
                            (fun.source_children.len(), size_of::<FragmentStorageWord>()),
                            (
                                fun.destination_children.capacity(),
                                size_of::<ExecutionWord>(),
                            ),
                        ] {
                            owned_payload_bytes = owned_payload_bytes
                                .checked_add(planning_payload_bytes(count, element)?)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            owned_allocations = owned_allocations
                                .checked_add(planning_allocation(count))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        }
                    }
                    PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::BigInt(
                        bigint,
                    )) => {
                        owned_payload_bytes = owned_payload_bytes
                            .checked_add(planning_payload_bytes(
                                bigint.limbs.len(),
                                size_of::<u64>(),
                            )?)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        owned_allocations = owned_allocations
                            .checked_add(planning_allocation(bigint.limbs.len()))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::FlatMap(map)) => {
                        owned_payload_bytes = owned_payload_bytes
                            .checked_add(planning_payload_bytes(
                                map.children.slots.len(),
                                size_of::<ExecutionWord>(),
                            )?)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        owned_allocations = owned_allocations
                            .checked_add(planning_allocation(map.children.slots.len()))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::MapOrigin(_)) => {
                        unreachable!("private resident map origins never enter fragment copying")
                    }
                    PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::NativeRecord(record),
                    ) => {
                        let count = record.children.slots.len();
                        owned_payload_bytes = owned_payload_bytes
                            .checked_add(planning_payload_bytes(count, size_of::<ExecutionWord>())?)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        owned_allocations = owned_allocations
                            .checked_add(planning_allocation(count))
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    }
                    PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::Float(_)
                        | ResidentDescriptorInput::Ref(_)
                        | ResidentDescriptorInput::MagicRef(_)
                        | ResidentDescriptorInput::Port(_)
                        | ResidentDescriptorInput::Resource(_)
                        | ResidentDescriptorInput::Pid(_)
                        | ResidentDescriptorInput::Fun(_)
                        | ResidentDescriptorInput::BinaryLease(_)
                        | ResidentDescriptorInput::MatchContext(_),
                    ) => {}
                }
            }
            for binary in binary_inputs.iter().flatten() {
                if let PreparedFragmentBinary::Inline { data, .. } = binary {
                    owned_payload_bytes = owned_payload_bytes
                        .checked_add(planning_payload_bytes(data.len(), size_of::<u64>())?)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    owned_allocations = owned_allocations
                        .checked_add(planning_allocation(data.len()))
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                }
            }

            let roots_bytes =
                planning_payload_bytes(roots_capacity, size_of::<ResolvedFragmentRoot>())?;
            let common_bytes = roots_bytes
                .checked_add(planning_payload_bytes(
                    _states.capacity(),
                    size_of::<(FragmentLocus, VisitState)>(),
                )?)
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(_stack.capacity(), size_of::<VisitFrame>()).ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            binary_by_locus.capacity(),
                            size_of::<(FragmentLocus, UnplacedFragmentBinary)>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            binary_lease_by_carrier.capacity(),
                            size_of::<(FragmentLocus, ResidentBinaryLeaseDescriptor)>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            binary_slot_by_carrier.capacity(),
                            size_of::<(FragmentLocus, (usize, bool))>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            resource_by_locus.capacity(),
                            size_of::<(FragmentLocus, ContainedResourceDescriptor)>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            magic_by_locus.capacity(),
                            size_of::<(FragmentLocus, ContainedMagicRefDescriptor)>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            by_locus.capacity(),
                            size_of::<(FragmentLocus, usize)>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            objects.capacity(),
                            size_of::<PlannedFragmentObject>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            descriptor_inputs.capacity(),
                            size_of::<Option<PreparedFragmentDescriptor>>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(
                            binary_inputs.capacity(),
                            size_of::<Option<PreparedFragmentBinary>>(),
                        )
                        .ok()?,
                    )
                })
                .and_then(|bytes| bytes.checked_add(owned_payload_bytes))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let object_phase_bytes = common_bytes
                .checked_add(planning_payload_bytes(
                    discovered_capacity,
                    size_of::<ResolvedFragmentRoot>(),
                )?)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let final_phase_bytes = common_bytes
                .checked_add(planning_payload_bytes(
                    direct_starts.capacity(),
                    size_of::<DirectStartShape>(),
                )?)
                .and_then(|bytes| {
                    bytes.checked_add(
                        planning_payload_bytes(exported.capacity(), size_of::<usize>()).ok()?,
                    )
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let post_schedule_generic_peak = object_phase_bytes.max(final_phase_bytes);
            let schedule_build_phase_known_payload_bytes = roots_bytes
                .checked_add(
                    map_schedule_report
                        .simultaneous_peak_known_payload_bytes()
                        .max(module_literal_hamt_report.simultaneous_known_payload_bytes),
                )
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let post_schedule_peak_known_payload_bytes = map_schedule_report
                .retained_known_payload_bytes()
                .checked_add(module_literal_hamt_report.retained_known_payload_bytes)
                .and_then(|bytes| bytes.checked_add(post_schedule_generic_peak))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;

            let common_allocations = planning_allocation(roots_capacity)
                + planning_allocation(_states.capacity())
                + planning_allocation(_stack.capacity())
                + planning_allocation(binary_by_locus.capacity())
                + planning_allocation(binary_lease_by_carrier.capacity())
                + planning_allocation(binary_slot_by_carrier.capacity())
                + planning_allocation(resource_by_locus.capacity())
                + planning_allocation(magic_by_locus.capacity())
                + planning_allocation(by_locus.capacity())
                + planning_allocation(objects.capacity())
                + planning_allocation(descriptor_inputs.capacity())
                + planning_allocation(binary_inputs.capacity())
                + owned_allocations;
            let object_phase_allocations =
                common_allocations + planning_allocation(discovered_capacity);
            let final_phase_allocations = common_allocations
                + planning_allocation(direct_starts.capacity())
                + planning_allocation(exported.capacity());
            let post_schedule_known_allocation_peak = map_schedule_report
                .retained_known_allocations()
                .checked_add(module_literal_hamt_report.retained_known_allocations)
                .and_then(|count| {
                    count.checked_add(object_phase_allocations.max(final_phase_allocations))
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?;

            let common_control_inline_bytes = size_of::<PlanVec<ResolvedFragmentRoot>>()
                + map_schedule_report.schedule_inline_bytes()
                + size_of::<PlanMap<FragmentLocus, VisitState>>()
                + size_of::<PlanVec<VisitFrame>>()
                + size_of::<PlanMap<FragmentLocus, UnplacedFragmentBinary>>()
                + size_of::<PlanMap<FragmentLocus, ResidentBinaryLeaseDescriptor>>()
                + size_of::<PlanMap<FragmentLocus, (usize, bool)>>()
                + size_of::<PlanMap<FragmentLocus, ContainedResourceDescriptor>>()
                + size_of::<PlanMap<FragmentLocus, ContainedMagicRefDescriptor>>()
                + size_of::<PlanMap<FragmentLocus, usize>>()
                + size_of::<PlanVec<PlannedFragmentObject>>()
                + size_of::<PlanVec<Option<PreparedFragmentDescriptor>>>()
                + size_of::<PlanVec<Option<PreparedFragmentBinary>>>();
            let object_control_inline_bytes = common_control_inline_bytes
                + size_of::<allocator_api2::vec::IntoIter<ResolvedFragmentRoot, OriginAllocator>>();
            let final_control_inline_bytes = common_control_inline_bytes
                + size_of::<PlanVec<DirectStartShape>>()
                + size_of::<PlanVec<usize>>();
            let schedule_build_control_inline_bytes = size_of::<PlanVec<ResolvedFragmentRoot>>()
                + map_schedule_report.builder_control_inline_bytes().max(
                    module_literal_hamt_report
                        .scratch_control_inline_bytes
                        .checked_add(
                            module_literal_hamt_report
                                .store_census
                                .physical_event_walker_inline_bytes,
                        )
                        .and_then(|bytes| {
                            bytes.checked_add(
                                module_literal_hamt_report
                                    .store_census
                                    .census_control_inline_bytes,
                            )
                        })
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                );
            let post_schedule_control_inline_bytes = object_control_inline_bytes
                .max(final_control_inline_bytes)
                .checked_add(if module_literal_hamt_report.store_index_capacity != 0 {
                    size_of::<HashMap<usize, Arc<PersistentMapStore>>>()
                } else {
                    0
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?;

            FragmentCopyPlanningReport {
                map_schedule: map_schedule_report,
                module_literal_hamt: module_literal_hamt_report,
                root_capacity: roots_capacity,
                discovered_capacity,
                flat_map_source_child_capacity,
                flat_map_destination_child_capacity,
                root_payload_bytes: roots_bytes,
                flat_map_source_child_payload_bytes,
                flat_map_destination_child_payload_bytes,
                flat_map_child_allocations,
                schedule_build_phase_known_payload_bytes,
                post_schedule_generic_peak_known_payload_bytes: post_schedule_generic_peak,
                post_schedule_peak_known_payload_bytes,
                simultaneous_peak_known_payload_bytes: schedule_build_phase_known_payload_bytes
                    .max(post_schedule_peak_known_payload_bytes),
                post_schedule_generic_allocation_peak: object_phase_allocations
                    .max(final_phase_allocations),
                post_schedule_known_allocation_peak,
                schedule_build_control_inline_bytes,
                post_schedule_control_inline_bytes,
                hash_table_bucket_bytes: None,
                allocator_header_bytes: None,
                rss_bytes: None,
            }
        };
        let mut flat_key_orders: PlanMap<FragmentLocus, Box<[usize]>> = plan_map(&allocator);
        if let Some(lineage) = module_literal_lineage {
            for object in &objects {
                if object.root.shape() != FragmentObjectShape::FlatMap || object.reused.is_some() {
                    continue;
                }
                let Some(order) = lineage.flat_order(object.root) else {
                    continue;
                };
                let fields = source
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                let Some(DecodedFragmentStorageWord::Local(reference)) =
                    fields.first().and_then(|field| field.decode().ok())
                else {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                };
                let keys = source
                    .storage()
                    .resolve_reference(reference)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                if keys.shape() != FragmentObjectShape::Tuple
                    || source
                        .storage()
                        .object_fields(keys)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                        .len()
                        != order.len()
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                let mut selected = Vec::new();
                selected
                    .try_reserve_exact(order.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                selected.extend_from_slice(order);
                let selected = finish_exact_box(selected, order.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let locus = FragmentLocus::from(keys);
                if let Some(previous) = flat_key_orders.get(&locus) {
                    if previous.as_ref() != selected.as_ref() {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                } else {
                    flat_key_orders
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    flat_key_orders.insert(locus, selected);
                }
            }
        }
        Ok(UnsealedFragmentCopyLayout {
            objects,
            by_locus,
            roots,
            exported,
            pending_origins,
            copied_map_graphs,
            ref_event_store_maps,
            flat_key_orders,
            direct_words,
            imported_allocation_words,
            direct_starts: finish_exact_plan_box(direct_starts, direct_words)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            private_map_starts,
            descriptor_inputs: finish_exact_plan_box(descriptor_inputs, descriptor_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
            binary_inputs,
            #[cfg(test)]
            planning_report,
        })
    }

    #[allow(
        clippy::type_complexity,
        clippy::too_many_arguments,
        reason = "discovery retains the original source qualification and work receipt"
    )]
    fn discover_with_map_mode(
        source: &FragmentHeapCopySource,
        copy_faults: &FragmentHeapCopyFaultSelector,
        map_mode: FragmentCopyMapMode,
        reuse: Option<FragmentCopyReuse<'_, '_>>,
        charge: &mut Option<&mut dyn FnMut(usize)>,
        resident_miss: Option<ResolvedFragmentRoot>,
        ref_event_root: Option<ResolvedFragmentRoot>,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<Option<FragmentCopyDiscovery>, FragmentHeapCopyRejection> {
        let mut discovery = Self::open_discovery(source, map_mode, reuse)?;
        Self::prepare_discovery_schedule(source, map_mode, &mut discovery)?;
        let allocator = discovery.allocator.clone();
        let mut stack = core::mem::replace(&mut discovery.stack, PlanVec::new_in(allocator));
        stack
            .try_reserve(discovery.roots.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for root in discovery.roots.iter().rev().copied() {
            stack.push(VisitFrame::copy(0, root, false));
        }
        if let Some(root) = ref_event_root
            && ref_events.is_some()
        {
            stack.push(VisitFrame::ref_events(root, false));
        }
        while let Some(frame) = stack.pop() {
            if !Self::discover_frame(
                &mut discovery,
                source,
                frame,
                &mut stack,
                copy_faults,
                map_mode,
                reuse,
                charge,
                resident_miss,
                None,
                None,
                &mut ref_events,
            )? {
                return Ok(None);
            }
        }
        discovery.stack = stack;
        Self::finish_discovery(source, reuse, charge, &mut discovery, resident_miss)?;
        Ok(Some(discovery))
    }

    fn prepare_discovery_schedule(
        source: &FragmentHeapCopySource,
        map_mode: FragmentCopyMapMode,
        discovery: &mut FragmentCopyDiscovery,
    ) -> Result<(), FragmentHeapCopyRejection> {
        discovery.map_schedule = match map_mode {
            FragmentCopyMapMode::DirectOnly => None,
            FragmentCopyMapMode::ModuleLiteral if source.module_literal_map_lineage().is_some() => {
                None
            }
            _ => Some(
                prepare_fragment_copy_map_schedule(source, &discovery.roots)
                    .map_err(FragmentHeapCopyRejection::MapSemantics)?,
            ),
        };
        #[cfg(test)]
        {
            discovery.map_schedule_report = discovery
                .map_schedule
                .as_ref()
                .map_or_else(CanonicalFragmentMapScheduleReport::default, |schedule| {
                    schedule.report()
                });
        }
        Ok(())
    }

    fn open_discovery(
        source: &FragmentHeapCopySource,
        map_mode: FragmentCopyMapMode,
        reuse: Option<FragmentCopyReuse<'_, '_>>,
    ) -> Result<FragmentCopyDiscovery, FragmentHeapCopyRejection> {
        source
            .prepare_persistent_literal_borrowing(
                reuse.and_then(|(_, _, previous, _)| previous.map(|(sources, _)| sources)),
            )
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        // Capture once for all private graph-control owners. Nested payloads
        // and the canonical semantic map schedule keep their existing owners.
        let allocator = capture_allocator();
        let root_count = source.root_count();
        let mut roots = PlanVec::new_in(allocator.clone());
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
        let module_literal_lineage = match map_mode {
            FragmentCopyMapMode::Canonical => None,
            FragmentCopyMapMode::ModuleLiteral | FragmentCopyMapMode::DirectOnly => {
                let selected_hamt_states = source
                    .module_literal_hamt_states()
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                if selected_hamt_states.len() != root_count {
                    return Err(FragmentHeapCopyRejection::InvalidRoot);
                }
                match source.module_literal_map_lineage() {
                    Some(lineage) => {
                        for (selected, expected_hamt_state) in roots
                            .iter()
                            .copied()
                            .zip(selected_hamt_states.iter().copied())
                        {
                            match (expected_hamt_state, lineage.representation(selected)) {
                                (
                                    Some(expected),
                                    Some(ModuleLiteralMapRepresentation::Hamt {
                                        state_index, ..
                                    }),
                                ) if expected == state_index => {}
                                (
                                    None,
                                    Some(ModuleLiteralMapRepresentation::Flat { .. }) | None,
                                ) => {}
                                _ => return Err(FragmentHeapCopyRejection::InvalidRoot),
                            }
                        }
                        Some(lineage)
                    }
                    None if selected_hamt_states.iter().all(Option::is_none) => None,
                    None => return Err(FragmentHeapCopyRejection::InvalidRoot),
                }
            }
        };
        if let Some(lineage) = module_literal_lineage {
            let state_count = lineage.large_postorder().len();
            match (state_count, source.module_literal_hamt_cohort()) {
                (0, None) => {}
                (0, Some(_)) => return Err(FragmentHeapCopyRejection::InvalidRoot),
                (_, Some(cohort))
                    if cohort.matches_source(
                        source.fragment_identity(),
                        lineage.declared_root_count(),
                        state_count,
                    ) => {}
                (_, None | Some(_)) => return Err(FragmentHeapCopyRejection::InvalidRoot),
            }
        }
        #[cfg(test)]
        let module_literal_hamt_report = ModuleLiteralHamtPlanningReport::default();

        let mut origin_results = plan_map(&allocator);
        if reuse.is_some() && source.borrowed_literal_source_origin().is_some() {
            origin_results
                .try_reserve(root_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        }
        let mut states = plan_map(&allocator);
        states
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut discovered = PlanVec::new_in(allocator.clone());
        discovered
            .try_reserve(root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let stack = PlanVec::new_in(allocator.clone());
        // Each family reserves fallibly at its actual insertion. Tuple/cons
        // graphs need none of these descriptor tables.
        let binary_by_locus = plan_map(&allocator);
        let binary_lease_by_carrier = plan_map(&allocator);
        let resource_by_locus = plan_map(&allocator);
        let magic_by_locus = plan_map(&allocator);

        let copied_maps = plan_map(&allocator);
        let ref_event_store_maps = plan_map(&allocator);
        let reused_by_locus = plan_map(&allocator);
        Ok(FragmentCopyDiscovery {
            allocator,
            roots,
            discovered,
            states,
            stack,
            origin_results,
            reused_by_locus,
            binary_by_locus,
            binary_lease_by_carrier,
            resource_by_locus,
            magic_by_locus,
            copied_maps,
            ref_event_store_maps,
            map_schedule: None,
            #[cfg(test)]
            map_schedule_report: CanonicalFragmentMapScheduleReport::default(),
            #[cfg(test)]
            module_literal_hamt_report,
        })
    }

    #[allow(
        clippy::type_complexity,
        clippy::too_many_arguments,
        reason = "one graph step retains the original source and qualified reuse inputs"
    )]
    fn discover_frame(
        discovery: &mut FragmentCopyDiscovery,
        source: &FragmentHeapCopySource,
        frame: VisitFrame,
        stack: &mut PlanVec<VisitFrame>,
        copy_faults: &FragmentHeapCopyFaultSelector,
        map_mode: FragmentCopyMapMode,
        reuse: Option<FragmentCopyReuse<'_, '_>>,
        charge: &mut Option<&mut dyn FnMut(usize)>,
        resident_miss: Option<ResolvedFragmentRoot>,
        prior_origin: Option<DiscoveredFragmentOrigin>,
        mut capture_map: Option<&mut Option<CapturedFragmentMap>>,
        ref_events: &mut Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<bool, FragmentHeapCopyRejection> {
        let module_literal_lineage = match map_mode {
            FragmentCopyMapMode::Canonical => None,
            FragmentCopyMapMode::ModuleLiteral | FragmentCopyMapMode::DirectOnly => {
                source.module_literal_map_lineage()
            }
        };
        let FragmentCopyDiscovery {
            origin_results,
            states,
            discovered,
            binary_by_locus,
            binary_lease_by_carrier,
            resource_by_locus,
            magic_by_locus,
            ref_event_store_maps,
            ..
        } = discovery;

        if let Some(charge) = charge.as_mut() {
            // Includes repeated edges, cycle checks, and refusing frames.
            charge(128);
        }
        if frame.mode == VisitMode::RefEvents {
            return Self::visit_ref_event_frame(
                source,
                frame,
                states,
                ref_event_store_maps,
                stack,
                ref_events,
            );
        }
        if matches!(map_mode, FragmentCopyMapMode::DirectOnly)
            && !matches!(
                frame.root.shape(),
                FragmentObjectShape::Tuple | FragmentObjectShape::Cons
            )
        {
            if matches!(
                frame.root.shape(),
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                // Inline payloads need only direct words. Carrier-backed
                // windows retain the ordinary moving import boundary.
                if !matches!(
                    source
                        .joined_binary_projection(frame.root)
                        .map_err(|_| FragmentHeapCopyRejection::InvalidBinary)?,
                    JoinedFragmentBinaryProjection::Inline { .. }
                ) {
                    return Ok(false);
                }
            } else if frame.root.shape() == FragmentObjectShape::Fun {
                let projection = source
                    .storage()
                    .fun_projection(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                if projection.carrier != FunCarrier::GlobalExport {
                    return Ok(false);
                }
            } else {
                let frozen_pair_count = match module_literal_lineage
                    .and_then(|lineage| lineage.representation(frame.root))
                {
                    Some(ModuleLiteralMapRepresentation::Flat { pair_count, .. })
                        if matches!(
                            frame.root.shape(),
                            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
                        ) =>
                    {
                        pair_count
                    }
                    _ => return Ok(false),
                };
                if source
                    .has_joined_persistent_map(frame.root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                {
                    return Ok(false);
                }
                let projection = source
                    .storage()
                    .structural_map_projection(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                if projection.pair_count() != frozen_pair_count {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        let locus = FragmentLocus::from(frame.root);
        if frame.exit {
            states.insert(locus, VisitState::Complete);
            return Ok(true);
        }
        match states.get(&locus) {
            Some(VisitState::Visiting) => return Err(FragmentHeapCopyRejection::Cycle),
            Some(VisitState::EventVisiting) => return Err(FragmentHeapCopyRejection::Cycle),
            Some(VisitState::Complete) => return Ok(true),
            Some(VisitState::EventComplete) | None => {}
        }
        states
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        states.insert(locus, VisitState::Visiting);
        discovered
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        discovered.push(frame.root);
        // An original activated literal is immutable. Its exact qualified
        // surviving coordinate already owns the admitted complete graph;
        // collection rewrites or removes that origin with the object.
        // Detached sources still take the complete discovery path below.
        if (source.borrowed_literal_source_origin().is_some() || capture_map.is_some())
            && let Some((resident, vm, previous, retiring_fragment)) = reuse
        {
            let force_copy =
                retiring_fragment.is_some_and(|selected| source.fragment_identity() == selected);
            let resident_coordinate = if resident_miss == Some(frame.root) || force_copy {
                None
            } else {
                resident.lookup_literal_origin_charging(vm, source, frame.root, |work| {
                    if let Some(charge) = charge.as_mut() {
                        charge(work);
                    }
                })?
            };
            let coordinate = match resident_coordinate {
                Some(coordinate) => Some(coordinate),
                None => match previous {
                    Some(previous) => {
                        if let Some(charge) = charge.as_mut() {
                            let (sources, plans) = previous;
                            let work =
                                sources
                                    .iter()
                                    .zip(plans)
                                    .fold(0_usize, |work, (source, plan)| {
                                        work.saturating_add(1).saturating_add(
                                            plan.objects().len().saturating_mul(
                                                source
                                                    .detached_module_literal_origins()
                                                    .len()
                                                    .saturating_add(1),
                                            ),
                                        )
                                    });
                            charge(
                                work.saturating_add(source.detached_module_literal_origins().len())
                                    .saturating_add(1)
                                    .saturating_mul(128),
                            );
                        }
                        LiveB5Source::lookup_planned_literal_origin(
                            vm, source, frame.root, previous,
                        )?
                    }
                    None => None,
                },
            };
            origin_results
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let coordinate = coordinate
                .map(DiscoveredFragmentOrigin::Resident)
                .or(prior_origin);
            origin_results.insert(locus, coordinate);
            if coordinate.is_some() {
                states.insert(locus, VisitState::Complete);
                return Ok(true);
            }
        }
        stack
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        stack.push(frame.with_exit(true));
        let manifest_hamt = frame.root.shape() == FragmentObjectShape::HamtMap
            && source.has_joined_persistent_map(frame.root).map_err(|_| {
                FragmentHeapCopyRejection::MapSemantics(
                    PersistentMapRejection::InvalidFragmentProjection,
                )
            })?;
        let copied_store = if capture_map.is_some() && manifest_hamt {
            source
                .clone_persistent_map_for_b5(frame.root)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        } else if capture_map.is_some() && frame.root.shape() == FragmentObjectShape::HamtMap {
            match module_literal_lineage.and_then(|lineage| lineage.representation(frame.root)) {
                Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }) => source
                    .module_literal_hamt_cohort()
                    .and_then(|cohort| cohort.store(state_index))
                    .cloned(),
                _ => None,
            }
        } else {
            None
        };
        if let Some(capture) = capture_map.as_mut()
            && let Some(store) = copied_store
        {
            **capture = Some(CapturedFragmentMap {
                root: frame.root,
                rows: store
                    .materialize_resident_copy_rows()
                    .map_err(FragmentHeapCopyRejection::MapSemantics)?,
            });
            return Ok(true);
        }
        if matches!(
            frame.root.shape(),
            FragmentObjectShape::Tuple
                | FragmentObjectShape::Cons
                | FragmentObjectShape::Fun
                | FragmentObjectShape::FlatMap
                | FragmentObjectShape::HamtMap
        ) && !manifest_hamt
        {
            let fields = source
                .storage()
                .object_fields(frame.root)
                .map_err(FragmentHeapCopyRejection::Projection)?;
            if let Some(charge) = charge.as_mut() {
                charge(fields.len().saturating_mul(128));
            }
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
                            source: frame.source,
                            root: child,
                            exit: false,
                            mode: VisitMode::Copy,
                        });
                    }
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
                    | DecodedFragmentStorageWord::Nil => {}
                    DecodedFragmentStorageWord::Header(_) => {
                        return Err(FragmentHeapCopyRejection::NonTermField);
                    }
                }
            }
        } else if manifest_hamt {
            // The descriptor owns a process-local Store built from the
            // frozen lineage. Its fields remain reachable through that
            // Store and must not also become ordinary B5 children.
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
            if let Some(charge) = charge.as_mut() {
                charge(projection.physical_children.len().saturating_mul(128));
            }
            stack
                .try_reserve(projection.physical_children.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for field in projection.physical_children.iter().rev() {
                match field.decode().map_err(FragmentHeapCopyRejection::Word)? {
                    DecodedFragmentStorageWord::Local(reference) => {
                        let child = source
                            .storage()
                            .resolve_reference(reference)
                            .map_err(FragmentHeapCopyRejection::Projection)?;
                        stack.push(VisitFrame {
                            source: frame.source,
                            root: child,
                            exit: false,
                            mode: VisitMode::Copy,
                        });
                    }
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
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
                    if let Some(charge) = charge.as_mut() {
                        charge(data.len().saturating_mul(8).saturating_add(
                            data.len().saturating_mul(size_of::<FragmentStorageWord>()),
                        ));
                    }
                    let mut copied = Vec::new();
                    copied
                        .try_reserve_exact(data.len())
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    if !has_exact_capacity(&copied, data.len()) {
                        return Err(FragmentHeapCopyRejection::Allocation);
                    }
                    copied.extend(data.iter().map(|word| word.scalar_payload_bits()));
                    copy_faults
                        .check_allocation(FragmentHeapCopyFaultPoint::BeforeBinaryInlineDataBox)?;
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
                    carrier,
                    owner,
                } => {
                    let carrier = FragmentLocus::from(carrier);
                    if !binary_lease_by_carrier.contains_key(&carrier) {
                        owner
                            .validate()
                            .map_err(|_| FragmentHeapCopyRejection::InvalidBinary)?;
                        binary_lease_by_carrier
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            owner.clone_exact(),
                        );
                        if binary_lease_by_carrier
                            .insert(carrier, descriptor)
                            .is_some()
                        {
                            return Err(FragmentHeapCopyRejection::InvalidBinary);
                        }
                    }
                    // Nested literal windows use the same captured decision
                    // as their origin metadata. Windows of one original
                    // carrier share its role within this source plan.
                    let borrowed =
                        LiveB5Source::literal_origin_for_fragment(source, frame.root).is_some();
                    binary_lease_by_carrier
                        .get_mut(&carrier)
                        .ok_or(FragmentHeapCopyRejection::InvalidBinary)?
                        .borrowed_immutable |= borrowed;
                    UnplacedFragmentBinary::Leased {
                        kind,
                        bit_len,
                        bit_start,
                        carrier,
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
            if !matches!(
                frame.root.shape(),
                FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid
            ) || !source
                .has_joined_external_identity(frame.root)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
            {
                source
                    .storage()
                    .identity_projection(frame.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
            }
        }
        Ok(true)
    }

    fn emit_ref_event(
        source: &FragmentHeapCopySource,
        root: ResolvedFragmentRoot,
        ref_events: &mut Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let Some(ref_events) = ref_events.as_deref_mut() else {
            return Ok(());
        };
        if root.shape() != FragmentObjectShape::Ref
            || source
                .has_joined_external_identity(root)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
            || source
                .storage()
                .external_identity_projection(root)
                .map_err(FragmentHeapCopyRejection::Projection)?
                .is_some()
        {
            return Ok(());
        }
        match source
            .storage()
            .identity_projection(root)
            .map_err(FragmentHeapCopyRejection::Projection)?
        {
            ValidatedLocalIdentityPayload::Reference { words, len }
                if len == 3 && words[1] & ((1 << 16) | (1 << 17)) == 0 =>
            {
                ref_events([words[0], words[1], words[2]]);
            }
            ValidatedLocalIdentityPayload::Reference { .. }
            | ValidatedLocalIdentityPayload::Port { .. }
            | ValidatedLocalIdentityPayload::Pid { .. } => {}
        }
        Ok(())
    }

    fn visit_ref_event_frame(
        source: &FragmentHeapCopySource,
        frame: VisitFrame,
        states: &mut PlanMap<FragmentLocus, VisitState>,
        ref_event_store_maps: &mut PlanMap<FragmentLocus, ()>,
        stack: &mut PlanVec<VisitFrame>,
        ref_events: &mut Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<bool, FragmentHeapCopyRejection> {
        let locus = FragmentLocus::from(frame.root);
        if frame.exit {
            if states.get(&locus) != Some(&VisitState::EventVisiting) {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            states.insert(locus, VisitState::EventComplete);
            return Ok(true);
        }
        match states.get(&locus) {
            Some(VisitState::Visiting | VisitState::EventVisiting) => {
                return Err(FragmentHeapCopyRejection::Cycle);
            }
            Some(VisitState::Complete | VisitState::EventComplete) => return Ok(true),
            None => {}
        }
        states
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        states.insert(locus, VisitState::EventVisiting);
        if frame.root.shape() == FragmentObjectShape::HamtMap
            && source.has_joined_persistent_map(frame.root).map_err(|_| {
                FragmentHeapCopyRejection::MapSemantics(
                    PersistentMapRejection::InvalidFragmentProjection,
                )
            })?
        {
            ref_event_store_maps
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            ref_event_store_maps.insert(locus, ());
        }
        Self::emit_ref_event(source, frame.root, ref_events)?;
        stack
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        stack.push(frame.with_exit(true));
        Self::push_ref_event_children(source, frame.root, stack)?;
        Ok(true)
    }

    fn push_ref_event_children(
        source: &FragmentHeapCopySource,
        root: ResolvedFragmentRoot,
        stack: &mut PlanVec<VisitFrame>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        fn push_word(
            source: &FragmentHeapCopySource,
            word: FragmentStorageWord,
            stack: &mut PlanVec<VisitFrame>,
        ) -> Result<(), FragmentHeapCopyRejection> {
            match word.decode().map_err(FragmentHeapCopyRejection::Word)? {
                DecodedFragmentStorageWord::Local(reference) => {
                    let child = source
                        .storage()
                        .resolve_reference(reference)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    stack
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    stack.push(VisitFrame::ref_events(child, false));
                }
                DecodedFragmentStorageWord::Small(_)
                | DecodedFragmentStorageWord::Atom(_)
                | DecodedFragmentStorageWord::EmptyTuple
                | DecodedFragmentStorageWord::Nil => {}
                DecodedFragmentStorageWord::Header(_) => {
                    return Err(FragmentHeapCopyRejection::NonTermField);
                }
            }
            Ok(())
        }

        match root.shape() {
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                if root.shape() == FragmentObjectShape::HamtMap
                    && source.has_joined_persistent_map(root).map_err(|_| {
                        FragmentHeapCopyRejection::MapSemantics(
                            PersistentMapRejection::InvalidFragmentProjection,
                        )
                    })?
                {
                    // The selected Store rows enter the same message plan as
                    // source-qualified children. Their ref events are visited
                    // when those children are prepared, under the payload role.
                    return Ok(());
                }
                let mut cursor = source
                    .storage()
                    .structural_map_projection(root)
                    .and_then(|projection| projection.cursor())
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                while let Some((key, value)) = cursor
                    .next_pair(source.storage())
                    .map_err(FragmentHeapCopyRejection::Projection)?
                {
                    // The callback accumulates a set of candidate identities,
                    // so pair callback order does not affect its result.
                    push_word(source, value, stack)?;
                    push_word(source, key, stack)?;
                }
            }
            FragmentObjectShape::Tuple | FragmentObjectShape::Cons => {
                let fields = source
                    .storage()
                    .object_fields(root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                stack
                    .try_reserve(fields.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for field in fields.iter().rev().copied() {
                    push_word(source, field, stack)?;
                }
            }
            FragmentObjectShape::Fun => {
                let projection = source
                    .storage()
                    .fun_projection(root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                stack
                    .try_reserve(projection.env.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for field in projection.env.iter().rev().copied() {
                    push_word(source, field, stack)?;
                }
            }
            FragmentObjectShape::NativeRecord => {
                let projection = source
                    .storage()
                    .native_record_projection(root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                stack
                    .try_reserve(projection.physical_children.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for field in projection.physical_children.iter().rev().copied() {
                    push_word(source, field, stack)?;
                }
            }
            FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => {}
        }
        Ok(())
    }

    fn finish_discovery(
        source: &FragmentHeapCopySource,
        reuse: Option<FragmentCopyReuse<'_, '_>>,
        charge: &mut Option<&mut dyn FnMut(usize)>,
        discovery: &mut FragmentCopyDiscovery,
        resident_miss: Option<ResolvedFragmentRoot>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let FragmentCopyDiscovery {
            allocator,
            roots,
            discovered,
            origin_results,
            reused_by_locus,
            binary_by_locus,
            binary_lease_by_carrier,
            resource_by_locus,
            magic_by_locus,
            ..
        } = discovery;
        if let Some((resident, vm, previous, retiring_fragment)) = reuse {
            for root in discovered.iter() {
                if let Some(coordinate) = origin_results.get(&FragmentLocus::from(*root)) {
                    if let Some(coordinate) = coordinate {
                        reused_by_locus
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        reused_by_locus.insert(FragmentLocus::from(*root), *coordinate);
                    }
                    continue;
                }
                let force_copy = retiring_fragment
                    .is_some_and(|selected| source.fragment_identity() == selected);
                let resident_coordinate = if resident_miss == Some(*root) || force_copy {
                    None
                } else {
                    resident.lookup_literal_origin_charging(vm, source, *root, |work| {
                        if let Some(charge) = charge.as_mut() {
                            charge(work);
                        }
                    })?
                };
                let coordinate = match resident_coordinate {
                    Some(coordinate) => Some(coordinate),
                    None => match previous {
                        Some(previous) => {
                            if let Some(charge) = charge.as_mut() {
                                let (sources, plans) = previous;
                                let work = sources.iter().zip(plans).fold(
                                    0_usize,
                                    |work, (source, plan)| {
                                        work.saturating_add(1).saturating_add(
                                            plan.objects().len().saturating_mul(
                                                source
                                                    .detached_module_literal_origins()
                                                    .len()
                                                    .saturating_add(1),
                                            ),
                                        )
                                    },
                                );
                                charge(
                                    work.saturating_add(
                                        source.detached_module_literal_origins().len(),
                                    )
                                    .saturating_add(1)
                                    .saturating_mul(128),
                                );
                            }
                            LiveB5Source::lookup_planned_literal_origin(
                                vm, source, *root, previous,
                            )?
                        }
                        None => None,
                    },
                };
                if let Some(coordinate) = coordinate {
                    reused_by_locus
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    reused_by_locus.insert(
                        FragmentLocus::from(*root),
                        DiscoveredFragmentOrigin::Resident(coordinate),
                    );
                }
            }
        }
        // A local Pid or Port never has a literal origin, so discovery plans it
        // even when every parent that holds it is a reused resident object whose
        // own field already names the resident identity. Planning it anyway
        // allocates a descriptor nothing references. Drop such a child. Parents
        // we cannot enumerate field by field keep every identity planned.
        if !reused_by_locus.is_empty()
            && discovered.iter().any(|root| {
                matches!(
                    root.shape(),
                    FragmentObjectShape::Pid | FragmentObjectShape::Port
                )
            })
        {
            let mut held = plan_map(allocator);
            let mut opaque = false;
            for root in roots.iter().copied() {
                held.try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                held.insert(FragmentLocus::from(root), ());
            }
            for root in discovered.iter().copied() {
                if reused_by_locus.contains_key(&FragmentLocus::from(root)) {
                    continue;
                }
                match root.shape() {
                    FragmentObjectShape::Tuple
                    | FragmentObjectShape::Cons
                    | FragmentObjectShape::Fun
                    | FragmentObjectShape::FlatMap
                    | FragmentObjectShape::HamtMap => {
                        // Joined legacy HAMT stores keep their entries outside
                        // the source Fragment. Canonical module-literal HAMTs
                        // are ordinary typed nodes and their children belong
                        // to this source graph.
                        let manifest_hamt = root.shape() == FragmentObjectShape::HamtMap
                            && source.has_joined_persistent_map(root).map_err(|_| {
                                FragmentHeapCopyRejection::MapSemantics(
                                    PersistentMapRejection::InvalidFragmentProjection,
                                )
                            })?;
                        if manifest_hamt {
                            continue;
                        }
                        let fields = source
                            .storage()
                            .object_fields(root)
                            .map_err(FragmentHeapCopyRejection::Projection)?;
                        for field in fields.iter() {
                            if let DecodedFragmentStorageWord::Local(reference) =
                                field.decode().map_err(FragmentHeapCopyRejection::Word)?
                            {
                                let child = source
                                    .storage()
                                    .resolve_reference(reference)
                                    .map_err(FragmentHeapCopyRejection::Projection)?;
                                held.try_reserve(1)
                                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                                held.insert(FragmentLocus::from(child), ());
                            }
                        }
                    }
                    FragmentObjectShape::Pid
                    | FragmentObjectShape::Port
                    | FragmentObjectShape::Ref
                    | FragmentObjectShape::BigInt
                    | FragmentObjectShape::Float
                    | FragmentObjectShape::Binary
                    | FragmentObjectShape::BitBinary
                    | FragmentObjectShape::Resource
                    | FragmentObjectShape::MagicRef => {}
                    // A native record's children are enumerated by its own planner.
                    FragmentObjectShape::NativeRecord => opaque = true,
                }
            }
            if !opaque {
                discovered.retain(|root| {
                    !matches!(
                        root.shape(),
                        FragmentObjectShape::Pid | FragmentObjectShape::Port
                    ) || held.contains_key(&FragmentLocus::from(*root))
                });
            }
        }
        // Discovery above validates complete source ownership. Prepared owners
        // for reused objects are not transferred into a duplicate descriptor.
        if !reused_by_locus.is_empty() {
            resource_by_locus.retain(|locus, _| !reused_by_locus.contains_key(locus));
            magic_by_locus.retain(|locus, _| !reused_by_locus.contains_key(locus));
            binary_by_locus.retain(|locus, _| !reused_by_locus.contains_key(locus));
            binary_lease_by_carrier.retain(|carrier, _| binary_by_locus.values().any(|binary|
                matches!(binary, UnplacedFragmentBinary::Leased { carrier: used, .. } if used == carrier)));
        }

        Ok(())
    }

    fn lookup_discovered_literal_origin(
        vm: &crate::vm_identity::VmIdentityDomain,
        source: &FragmentHeapCopySource,
        root: ResolvedFragmentRoot,
        sources: &[FragmentHeapCopySource],
        discoveries: &[FragmentCopyDiscovery],
    ) -> Result<Option<DiscoveredFragmentOrigin>, FragmentHeapCopyRejection> {
        let Some((origin, original_root)) = LiveB5Source::literal_origin_for_fragment(source, root)
        else {
            return Ok(None);
        };
        if !origin.belongs_to_vm(vm) {
            return Err(FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
            ));
        }
        for (index, (previous, discovery)) in sources.iter().zip(discoveries).enumerate() {
            for candidate in &discovery.discovered {
                let Some((previous_origin, previous_root)) =
                    LiveB5Source::literal_origin_for_fragment(previous, *candidate)
                else {
                    continue;
                };
                if previous_root != original_root || !origin.same_source(previous_origin) {
                    continue;
                }
                return Ok(Some(
                    match discovery
                        .origin_results
                        .get(&FragmentLocus::from(*candidate))
                    {
                        Some(Some(origin)) => *origin,
                        _ => DiscoveredFragmentOrigin::Planned(PlannedFragmentOrigin {
                            source: index,
                            root: *candidate,
                        }),
                    },
                ));
            }
        }
        Ok(None)
    }

    /// Whether `index` hangs only below an already resident (reused) object.
    ///
    /// Discovery plans every object it visits, but a reused root already holds
    /// its whole body, so an identity record found beneath it is never
    /// referenced by the copy. Containers other than tuples and cons cells are
    /// not walked: a plan holding one keeps every planned object required.
    pub(super) fn is_pruned_by_reuse(
        &self,
        source: &FragmentHeapCopySource,
        index: usize,
    ) -> Result<bool, FragmentHeapCopyRejection> {
        if self.objects.iter().all(|object| object.reused.is_none()) {
            return Ok(false);
        }
        let mut visited = vec![false; self.objects.len()];
        let mut work: Vec<usize> = self.exported.iter().copied().collect();
        while let Some(current) = work.pop() {
            if core::mem::replace(&mut visited[current], true) {
                continue;
            }
            let object = &self.objects[current];
            if object.reused.is_some() {
                continue;
            }
            match object.root.shape() {
                FragmentObjectShape::Tuple | FragmentObjectShape::Cons => {
                    let fields = source
                        .storage()
                        .object_fields(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    for field in fields.iter().copied() {
                        if let Some(child) = self.source_child_index(source, field)? {
                            work.push(child);
                        }
                    }
                }
                FragmentObjectShape::BigInt
                | FragmentObjectShape::Float
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Port
                | FragmentObjectShape::Pid
                | FragmentObjectShape::Binary
                | FragmentObjectShape::BitBinary => {}
                _ => return Ok(false),
            }
        }
        Ok(!visited[index])
    }

    fn source_child_index(
        &self,
        source: &FragmentHeapCopySource,
        field: FragmentStorageWord,
    ) -> Result<Option<usize>, FragmentHeapCopyRejection> {
        match field
            .decode()
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        {
            DecodedFragmentStorageWord::Local(reference) => {
                let root = source
                    .storage()
                    .resolve_reference(reference)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                self.by_locus
                    .get(&FragmentLocus::from(root))
                    .copied()
                    .map(Some)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)
            }
            DecodedFragmentStorageWord::Header(_) => Err(FragmentHeapCopyRejection::NonTermField),
            DecodedFragmentStorageWord::Small(_)
            | DecodedFragmentStorageWord::Atom(_)
            | DecodedFragmentStorageWord::EmptyTuple
            | DecodedFragmentStorageWord::Nil => Ok(None),
        }
    }

    /// Bind every actual incoming edge in this original unpublished plan.
    /// Generic imports retain their locus-based aliasing. The initial message
    /// join covers nonempty tuples, cons cells and ordinary map templates.
    /// Map fields join the same transaction's original retained source vector.
    pub(super) fn expand_direct_message_occurrences(
        &mut self,
        source: &FragmentHeapCopySource,
        first_direct: usize,
        first_descriptor: usize,
        payload_root: Option<usize>,
    ) -> Result<bool, FragmentHeapCopyRejection> {
        #[derive(Clone, Copy)]
        enum LiteralBinding {
            Unvisited,
            Ordinary,
            Pending,
            Bound(usize),
        }
        let copied_map = |object: &PlannedFragmentObject| {
            if source.module_literal_hamt_states().is_some()
                || source.borrowed_literal_source_origin().is_some()
                || LiveB5Source::literal_origin_for_fragment(source, object.root).is_some()
                || !matches!(
                    object.root.shape(),
                    FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
                )
            {
                return false;
            }
            let FragmentCopyPlacement::Cold { zero_based_slot } = object.placement else {
                return false;
            };
            zero_based_slot
                .checked_sub(first_descriptor)
                .and_then(|index| self.descriptor_inputs.get(index))
                .is_some_and(|input| matches!(input, Some(PreparedFragmentDescriptor::Hamt(_))))
        };
        let identity_template = |object: &PlannedFragmentObject| {
            let FragmentCopyPlacement::Cold { zero_based_slot } = object.placement else {
                return None;
            };
            zero_based_slot
                .checked_sub(first_descriptor)
                .and_then(|index| self.descriptor_inputs.get(index))
                .and_then(Option::as_ref)
                .filter(|input| input.identity_copy_words().is_some())
        };
        // A flat map is a container whose keys and values are
        // ordinary occurrences, joined to this transaction like tuple fields.
        let flat_map = |object: &PlannedFragmentObject| -> Option<&PreparedFragmentFlatMap> {
            if source.module_literal_hamt_states().is_some()
                || object.root.shape() != FragmentObjectShape::FlatMap
            {
                return None;
            }
            let FragmentCopyPlacement::Cold { zero_based_slot } = object.placement else {
                return None;
            };
            match zero_based_slot
                .checked_sub(first_descriptor)
                .and_then(|index| self.descriptor_inputs.get(index))
            {
                Some(Some(PreparedFragmentDescriptor::FlatMap(map))) => Some(map),
                _ => None,
            }
        };
        let hamt_shell_words = |object: &PlannedFragmentObject| {
            let FragmentCopyPlacement::Cold { zero_based_slot } = object.placement else {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            };
            let Some(Some(PreparedFragmentDescriptor::Hamt(descriptor))) = zero_based_slot
                .checked_sub(first_descriptor)
                .and_then(|index| self.descriptor_inputs.get(index))
            else {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            };
            descriptor
                .store
                .flat_copy_hamt_words(descriptor.origins.entries().map(OtpHamtEntry::hash))
                .map_err(FragmentHeapCopyRejection::MapSemantics)
                .and_then(|words| {
                    usize::try_from(words).map_err(|_| FragmentHeapCopyRejection::Capacity)
                })
        };
        for object in self.objects.iter().filter(|object| object.reused.is_none()) {
            if !matches!(
                object.root.shape(),
                FragmentObjectShape::Tuple
                    | FragmentObjectShape::FlatMap
                    | FragmentObjectShape::Cons
                    | FragmentObjectShape::BigInt
                    | FragmentObjectShape::Float
                    | FragmentObjectShape::Ref
                    | FragmentObjectShape::Port
                    | FragmentObjectShape::Pid
                    | FragmentObjectShape::Binary
                    | FragmentObjectShape::BitBinary
                    | FragmentObjectShape::HamtMap
            ) && !copied_map(object)
                && flat_map(object).is_none()
            {
                return Ok(false);
            }
            if object.root.shape() == FragmentObjectShape::Tuple
                && source
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?
                    .is_empty()
            {
                return Ok(false);
            }
        }
        let allocator = AllocBox::allocator(&self.objects).clone();
        let mut literal_bindings = PlanVec::new_in(allocator.clone());
        let mut literal_work = PlanVec::new_in(allocator.clone());
        if source.borrowed_literal_source_origin().is_some()
            || !source.detached_module_literal_origins().is_empty()
        {
            literal_bindings
                .try_reserve_exact(self.objects.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            literal_bindings.resize(self.objects.len(), LiteralBinding::Unvisited);
            literal_work
                .try_reserve_exact(self.exported.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            literal_work.extend(self.exported.iter().copied().map(|root| (root, false)));
        }
        // Discovery can retain descendants of a subsequently reused literal.
        // Only the original selected-root walk decides which bindings need
        // physical backing. An already resident root prunes its entire body.
        while let Some((index, inherited)) = literal_work.pop() {
            if matches!(literal_bindings[index], LiteralBinding::Pending)
                || (matches!(literal_bindings[index], LiteralBinding::Ordinary) && !inherited)
            {
                continue;
            }
            let object = &self.objects[index];
            let literal = inherited
                || LiveB5Source::literal_origin_for_fragment(source, object.root).is_some();
            literal_bindings[index] = if literal {
                LiteralBinding::Pending
            } else {
                LiteralBinding::Ordinary
            };
            if object.reused.is_some() {
                continue;
            }
            if let Some(map) = flat_map(object) {
                literal_work
                    .try_reserve(map.source_children.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for field in map.source_children.iter().copied() {
                    if let Some(child) = self.source_child_index(source, field)? {
                        literal_work.push((child, literal));
                    }
                }
                continue;
            }
            if !matches!(
                object.root.shape(),
                FragmentObjectShape::Tuple
                    | FragmentObjectShape::FlatMap
                    | FragmentObjectShape::Cons
                    | FragmentObjectShape::HamtMap
            ) {
                continue;
            }
            let fields = source
                .storage()
                .object_fields(object.root)
                .map_err(FragmentHeapCopyRejection::Projection)?;
            literal_work
                .try_reserve(fields.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for field in fields.iter().copied() {
                if let Some(child) = self.source_child_index(source, field)? {
                    literal_work.push((child, literal));
                }
            }
        }
        let has_literal_bindings = literal_bindings
            .iter()
            .any(|binding| matches!(binding, LiteralBinding::Pending));
        // A trace label uses ordinary copy_struct rather than the payload's
        // literal-skipping purpose. A pruned literal plan cannot establish
        // that copy yet, so preserve the original source policy here.
        if (has_literal_bindings || self.objects.iter().any(|object| object.reused.is_some()))
            && self
                .exported
                .iter()
                .enumerate()
                .any(|(index, _)| Some(index) != payload_root)
        {
            return Ok(false);
        }
        let mut shared_descriptor_bindings = PlanVec::new_in(allocator.clone());
        if has_literal_bindings {
            shared_descriptor_bindings
                .try_reserve_exact(self.descriptor_inputs.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            shared_descriptor_bindings.resize(self.descriptor_inputs.len(), None::<usize>);
        }
        let mut total = FragmentMessageExtent::default();
        for (index, object) in self.objects.iter().enumerate() {
            if !matches!(literal_bindings.get(index), Some(LiteralBinding::Pending)) {
                continue;
            }
            let mut extent = if object.reused.is_some()
                || object.placement == FragmentCopyPlacement::EmptyTuple
            {
                FragmentMessageExtent {
                    objects: 1,
                    ..Default::default()
                }
            } else if let Some(binary) = self.binary_inputs.get(index).and_then(Option::as_ref) {
                binary.message_extent()?
            } else if let Some(map) = flat_map(object) {
                FragmentMessageExtent {
                    objects: 1,
                    fields: map.source_children.len(),
                    descriptors: 1,
                    ..Default::default()
                }
            } else if matches!(object.placement, FragmentCopyPlacement::Cold { .. }) {
                FragmentMessageExtent {
                    objects: 1,
                    descriptors: 1,
                    ..Default::default()
                }
            } else {
                let fields = source
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                FragmentMessageExtent {
                    objects: 1,
                    fields: fields.len(),
                    words: fields
                        .len()
                        .checked_add(match object.root.shape() {
                            FragmentObjectShape::Tuple | FragmentObjectShape::HamtMap => 1,
                            FragmentObjectShape::FlatMap => 2,
                            _ => 0,
                        })
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    ..Default::default()
                }
            };
            extent.copied_words = 0;
            if extent.descriptors != 0 {
                let slot = object
                    .binary_lease_slot
                    .or(match object.placement {
                        FragmentCopyPlacement::Cold { zero_based_slot } => Some(zero_based_slot),
                        _ => None,
                    })
                    .and_then(|slot| slot.checked_sub(first_descriptor))
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                let binding = shared_descriptor_bindings
                    .get_mut(slot)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                if binding.replace(usize::MAX).is_some() {
                    extent.descriptors = 0;
                }
            }
            total = total.checked_add(extent)?;
        }
        shared_descriptor_bindings.fill(None);
        let mut extents = PlanVec::new_in(allocator.clone());
        extents
            .try_reserve_exact(self.objects.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        extents.resize(self.objects.len(), None::<FragmentMessageExtent>);
        let mut traversal = PlanVec::new_in(allocator.clone());
        traversal
            .try_reserve(self.objects.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for selected in self.exported.iter().copied() {
            traversal
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            traversal.push((selected, false));
            while let Some((index, exit)) = traversal.pop() {
                if extents.get(index).is_some_and(Option::is_some) {
                    continue;
                }
                let object = self
                    .objects
                    .get(index)
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                if matches!(literal_bindings.get(index), Some(LiteralBinding::Pending)) {
                    // Its exact physical extent is included once above, and
                    // literal reuse contributes no semantic message fit words.
                    extents[index] = Some(FragmentMessageExtent::default());
                    continue;
                }
                if object.reused.is_some() {
                    extents[index] = Some(FragmentMessageExtent {
                        objects: 1,
                        ..Default::default()
                    });
                    continue;
                }
                if let Some(binary) = self.binary_inputs.get(index).and_then(Option::as_ref) {
                    extents[index] = Some(binary.message_extent()?);
                    continue;
                }
                if copied_map(object) {
                    extents[index] = Some(FragmentMessageExtent {
                        objects: 1,
                        descriptors: 1,
                        copied_words: hamt_shell_words(object)?,
                        ..Default::default()
                    });
                    continue;
                }
                if let Some(map) = flat_map(object) {
                    let fields = &map.source_children;
                    if !exit {
                        traversal
                            .try_reserve(
                                fields
                                    .len()
                                    .checked_add(1)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        traversal.push((index, true));
                        for field in fields.iter().rev().copied() {
                            if let Some(child) = self.source_child_index(source, field)? {
                                traversal.push((child, false));
                            }
                        }
                        continue;
                    }
                    let mut extent = FragmentMessageExtent {
                        objects: 1,
                        fields: fields.len(),
                        // OTP shares its global empty map instead of copying it.
                        copied_words: if map.pair_count == 0 {
                            0
                        } else {
                            map.pair_count
                                .checked_mul(2)
                                .and_then(|words| words.checked_add(4))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?
                        },
                        descriptors: 1,
                        ..Default::default()
                    };
                    for field in fields.iter().copied() {
                        if let Some(child) = self.source_child_index(source, field)? {
                            extent = extent.checked_add(
                                extents
                                    .get(child)
                                    .copied()
                                    .flatten()
                                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?,
                            )?;
                        }
                    }
                    extents[index] = Some(extent);
                    continue;
                }
                if let Some(identity) = identity_template(object) {
                    extents[index] = Some(FragmentMessageExtent {
                        objects: 1,
                        descriptors: 1,
                        copied_words: identity
                            .identity_copy_words()
                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ..Default::default()
                    });
                    continue;
                }
                if matches!(
                    object.root.shape(),
                    FragmentObjectShape::BigInt | FragmentObjectShape::Float
                ) {
                    let copied_words = match source
                        .storage()
                        .numeric_projection(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                    {
                        FragmentNumericProjection::BigInt { limbs, .. } => {
                            normalized_bigint_heap_words(limbs.len())
                                .ok_or(FragmentHeapCopyRejection::Capacity)?
                        }
                        FragmentNumericProjection::FloatBits(_) => FLOAT_HEAP_WORDS,
                    };
                    extents[index] = Some(FragmentMessageExtent {
                        objects: 1,
                        descriptors: 1,
                        copied_words,
                        ..Default::default()
                    });
                    continue;
                }
                let fields = source
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                if !exit {
                    traversal
                        .try_reserve(
                            fields
                                .len()
                                .checked_add(1)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        )
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    traversal.push((index, true));
                    for field in fields.iter().rev().copied() {
                        if let Some(child) = self.source_child_index(source, field)? {
                            traversal.push((child, false));
                        }
                    }
                    continue;
                }
                let mut extent = FragmentMessageExtent {
                    objects: 1,
                    fields: fields.len(),
                    words: fields
                        .len()
                        .checked_add(match object.root.shape() {
                            FragmentObjectShape::Tuple | FragmentObjectShape::HamtMap => 1,
                            FragmentObjectShape::FlatMap => 2,
                            _ => 0,
                        })
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    copied_words: fields
                        .len()
                        .checked_add(match object.root.shape() {
                            FragmentObjectShape::Tuple => 1,
                            FragmentObjectShape::FlatMap => 2,
                            _ => 0,
                        })
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    descriptors: 0,
                };
                for field in fields.iter().copied() {
                    if let Some(child) = self.source_child_index(source, field)? {
                        extent = extent.checked_add(
                            extents
                                .get(child)
                                .copied()
                                .flatten()
                                .ok_or(FragmentHeapCopyRejection::InvalidReference)?,
                        )?;
                    }
                }
                extents[index] = Some(extent);
            }
            total = total.checked_add(
                extents
                    .get(selected)
                    .copied()
                    .flatten()
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?,
            )?;
        }
        first_direct
            .checked_add(total.words)
            .filter(|words| {
                u64::try_from(*words).is_ok_and(|words| words <= MAX_PROCESS_HEAP_WORDS)
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        first_descriptor
            .checked_add(total.descriptors)
            .filter(|count| *count <= MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;

        // Exact expanded extents are admitted before any occurrence is staged.
        // A compact DAG can overflow without allocating its flattened graph.
        let mut objects = PlanVec::new_in(allocator.clone());
        objects
            .try_reserve_exact(total.objects)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut children = PlanVec::new_in(allocator.clone());
        children
            .try_reserve_exact(total.fields)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut first_fields = PlanVec::new_in(allocator.clone());
        let offsets_len = total
            .objects
            .checked_add(1)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        first_fields
            .try_reserve_exact(offsets_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut starts = PlanVec::new_in(allocator.clone());
        starts
            .try_reserve_exact(total.words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut private_map_starts = PlanVec::new_in(allocator.clone());
        private_map_starts
            .try_reserve_exact(total.objects)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_plan_capacity(&private_map_starts, total.objects) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut descriptors = PlanVec::new_in(allocator.clone());
        descriptors
            .try_reserve_exact(total.descriptors)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut exported = PlanVec::new_in(allocator.clone());
        exported
            .try_reserve_exact(self.exported.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        exported.resize(self.exported.len(), usize::MAX);
        let mut work = PlanVec::new_in(allocator.clone());
        let work_bound = if has_literal_bindings {
            total
                .fields
                .checked_add(self.exported.len())
                .ok_or(FragmentHeapCopyRejection::Capacity)?
        } else {
            total.objects
        };
        work.try_reserve_exact(work_bound)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        // The parent is an original selected-root position or one child field
        // of an actual occurrence. Neither denotes a second source graph.
        for (root, selected) in self.exported.iter().copied().enumerate().rev() {
            work.push((selected, true, root));
        }
        let mut binary_inputs = PlanVec::new_in(allocator.clone());
        binary_inputs
            .try_reserve_exact(total.objects)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut by_locus = plan_map(&allocator);
        by_locus
            .try_reserve(self.by_locus.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        while let Some((original, root_parent, parent)) = work.pop() {
            if let Some(LiteralBinding::Bound(index)) = literal_bindings.get(original).copied() {
                if root_parent {
                    exported[parent] = index;
                } else {
                    children[parent] = Some(index);
                }
                continue;
            }
            let literal = matches!(
                literal_bindings.get(original),
                Some(LiteralBinding::Pending)
            );
            let mut object = *self
                .objects
                .get(original)
                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
            let index = objects.len();
            if literal {
                literal_bindings[original] = LiteralBinding::Bound(index);
            }
            if root_parent {
                *exported
                    .get_mut(parent)
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)? = index;
            } else {
                *children
                    .get_mut(parent)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)? = Some(index);
            }
            first_fields.push(children.len());
            let mut binary_input = None;
            if object.reused.is_none()
                && self
                    .binary_inputs
                    .get(original)
                    .and_then(Option::as_ref)
                    .is_some()
            {
                let binary = self.binary_inputs[original]
                    .as_ref()
                    .ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
                let extent = binary.message_extent()?;
                let start = starts.len();
                object.placement = FragmentCopyPlacement::Direct {
                    index: first_direct
                        .checked_add(start)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    kind: DirectKind::Boxed,
                };
                starts.resize(
                    start
                        .checked_add(extent.words)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    DirectStartShape::Interior,
                );
                starts[start] = DirectStartShape::Boxed;
                if let Some(slot) = object.binary_lease_slot {
                    let Some(Some(PreparedFragmentDescriptor::Resident(
                        ResidentDescriptorInput::BinaryLease(lease),
                    ))) = slot
                        .checked_sub(first_descriptor)
                        .and_then(|slot| self.descriptor_inputs.get(slot))
                    else {
                        return Err(FragmentHeapCopyRejection::InvalidBinary);
                    };
                    let source_slot = slot
                        .checked_sub(first_descriptor)
                        .ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
                    if let Some(shared) = literal
                        .then(|| shared_descriptor_bindings[source_slot])
                        .flatten()
                    {
                        object.binary_lease_slot = Some(shared);
                        object.initializes_binary_lease = false;
                    } else {
                        let mut descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            lease.owner.clone_exact(),
                        );
                        descriptor.borrowed_immutable = literal && lease.borrowed_immutable;
                        let slot = first_descriptor
                            .checked_add(descriptors.len())
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        object.binary_lease_slot = Some(slot);
                        object.initializes_binary_lease = true;
                        if literal {
                            shared_descriptor_bindings[source_slot] = Some(slot);
                        }
                        descriptors.push(Some(PreparedFragmentDescriptor::Resident(
                            ResidentDescriptorInput::BinaryLease(descriptor),
                        )));
                    }
                }
                binary_input = Some(binary.duplicate_message_window()?);
            } else if object.reused.is_none() && copied_map(&object) {
                let FragmentCopyPlacement::Cold { zero_based_slot } = object.placement else {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                };
                let original_slot = zero_based_slot
                    .checked_sub(first_descriptor)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                let Some(Some(PreparedFragmentDescriptor::Hamt(descriptor))) =
                    self.descriptor_inputs.get(original_slot)
                else {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                };
                object.placement = FragmentCopyPlacement::Cold {
                    zero_based_slot: first_descriptor
                        .checked_add(descriptors.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                };
                descriptors.push(Some(PreparedFragmentDescriptor::Hamt(
                    HamtDescriptor::fresh(Arc::clone(&descriptor.store))
                        .map_err(FragmentHeapCopyRejection::MapSemantics)?,
                )));
            } else if let Some(map) = object.reused.is_none().then(|| flat_map(&object)).flatten() {
                let fields = &map.source_children;
                let mut destination_children = Vec::new();
                destination_children
                    .try_reserve_exact(fields.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_capacity(&destination_children, fields.len()) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }
                let copy = PreparedFragmentFlatMap {
                    pair_count: map.pair_count,
                    source_children: fields.clone(),
                    destination_children,
                };
                object.placement = FragmentCopyPlacement::Cold {
                    zero_based_slot: first_descriptor
                        .checked_add(descriptors.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                };
                descriptors.push(Some(PreparedFragmentDescriptor::FlatMap(copy)));
                let first = children.len();
                children.resize(
                    first
                        .checked_add(fields.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    None,
                );
                for (field, value) in fields.iter().copied().enumerate().rev() {
                    if let Some(child) = self.source_child_index(source, value)? {
                        work.push((
                            child,
                            false,
                            first
                                .checked_add(field)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ));
                    }
                }
            } else if object.reused.is_none() && identity_template(&object).is_some() {
                let descriptor = identity_template(&object)
                    .and_then(PreparedFragmentDescriptor::duplicate_identity)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                object.placement = FragmentCopyPlacement::Cold {
                    zero_based_slot: first_descriptor
                        .checked_add(descriptors.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                };
                descriptors.push(Some(descriptor));
            } else if object.reused.is_none()
                && matches!(
                    object.root.shape(),
                    FragmentObjectShape::BigInt | FragmentObjectShape::Float
                )
            {
                object.placement = FragmentCopyPlacement::Cold {
                    zero_based_slot: first_descriptor
                        .checked_add(descriptors.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                };
                descriptors.push(Some(prepare_fragment_numeric_descriptor(
                    source,
                    object.root,
                )?));
            } else if object.reused.is_none()
                && object.placement == FragmentCopyPlacement::EmptyTuple
            {
                // No destination shell or child occurrences.
            } else if object.reused.is_none() {
                let fields = source
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                let kind = if object.root.shape() == FragmentObjectShape::Cons {
                    DirectKind::Cons
                } else {
                    DirectKind::Boxed
                };
                object.placement = FragmentCopyPlacement::Direct {
                    index: first_direct
                        .checked_add(starts.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    kind,
                };
                let width = fields
                    .len()
                    .checked_add(match object.root.shape() {
                        FragmentObjectShape::Tuple | FragmentObjectShape::HamtMap => 1,
                        FragmentObjectShape::FlatMap => 2,
                        FragmentObjectShape::Cons => 0,
                        _ => usize::from(kind == DirectKind::Boxed),
                    })
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let start = starts.len();
                starts.resize(
                    start
                        .checked_add(width)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    DirectStartShape::Interior,
                );
                starts[start] = if kind == DirectKind::Cons {
                    DirectStartShape::Cons
                } else {
                    DirectStartShape::Boxed
                };
                if source
                    .storage()
                    .is_private_map_allocation(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?
                {
                    private_map_starts.push(start);
                }
                let first = children.len();
                children.resize(
                    first
                        .checked_add(fields.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    None,
                );
                for (field, value) in fields.iter().copied().enumerate().rev() {
                    if let Some(child) = self.source_child_index(source, value)? {
                        work.push((
                            child,
                            false,
                            first
                                .checked_add(field)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ));
                    }
                }
            }
            by_locus
                .entry(FragmentLocus::from(object.root))
                .or_insert(index);
            objects.push(object);
            binary_inputs.push(binary_input);
        }
        first_fields.push(children.len());
        if objects.len() != total.objects
            || children.len() != total.fields
            || starts.len() != total.words
            || descriptors.len() != total.descriptors
            || exported.contains(&usize::MAX)
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        let objects = finish_exact_plan_box(objects, total.objects)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let children = finish_exact_plan_box(children, total.fields)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let first_fields = finish_exact_plan_box(first_fields, offsets_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let starts = finish_exact_plan_box(starts, total.words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let exported_len = exported.len();
        let exported = finish_exact_plan_box(exported, exported_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let binary_inputs = finish_exact_plan_box(binary_inputs, total.objects)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let descriptors = finish_exact_plan_box(descriptors, total.descriptors)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        self.objects = objects;
        self.by_locus = by_locus;
        self.exported = exported;
        self.direct_starts = starts;
        self.private_map_starts = private_map_starts;
        self.binary_inputs = binary_inputs;
        self.descriptor_inputs = descriptors;
        self.direct_words = total.words;
        self.imported_allocation_words = total.copied_words;
        self.message_occurrences = Some(FragmentMessageOccurrences {
            first_fields,
            children,
        });
        Ok(true)
    }

    /// Replace each expanded Store-map occurrence with the canonical direct
    /// Flat or HAMT graph. Child sources are prepared separately for every
    /// occurrence before any destination owner is changed.
    pub(super) fn materialize_message_map_graphs(
        &mut self,
        first_direct: usize,
        first_descriptor: usize,
        mut prepare: impl FnMut(
            Arc<PersistentMapStore>,
            bool,
        ) -> Result<PreparedCopiedMapRows, FragmentHeapCopyRejection>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let allocator = AllocBox::allocator(&self.direct_starts).clone();
        let mut starts = PlanVec::new_in(allocator.clone());
        starts
            .try_reserve(self.direct_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut private_starts = PlanVec::new_in(allocator.clone());
        let mut graphs = plan_map(&allocator);
        let mut old_cursor = first_direct;
        let mut new_cursor = first_direct;
        let old_end = first_direct
            .checked_add(self.direct_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        for (ordinal, object) in self.objects.iter_mut().enumerate() {
            if object.reused.is_some() {
                continue;
            }
            if let FragmentCopyPlacement::Direct { index, kind } = object.placement {
                if index != old_cursor {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                let local = index
                    .checked_sub(first_direct)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                let width = self.direct_starts[local + 1..]
                    .iter()
                    .position(|start| *start != DirectStartShape::Interior)
                    .map_or(self.direct_starts.len() - local, |next| next + 1);
                starts
                    .try_reserve(width)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                starts.extend_from_slice(&self.direct_starts[local..local + width]);
                if self.private_map_starts.contains(&local) {
                    private_starts
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    private_starts.push(new_cursor - first_direct);
                }
                object.placement = FragmentCopyPlacement::Direct {
                    index: new_cursor,
                    kind,
                };
                old_cursor = old_cursor
                    .checked_add(width)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                new_cursor = new_cursor
                    .checked_add(width)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                continue;
            }
            let FragmentCopyPlacement::Cold { zero_based_slot } = object.placement else {
                continue;
            };
            let slot = zero_based_slot
                .checked_sub(first_descriptor)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            let Some(Some(PreparedFragmentDescriptor::Hamt(descriptor))) =
                self.descriptor_inputs.get(slot)
            else {
                continue;
            };
            let previous_words = descriptor
                .store
                .flat_copy_hamt_words(descriptor.origins.entries().map(OtpHamtEntry::hash))
                .map_err(FragmentHeapCopyRejection::MapSemantics)?;
            let graph = PreparedCopiedMapGraph::prepare(
                new_cursor,
                prepare(
                    Arc::clone(&descriptor.store),
                    self.ref_event_store_maps
                        .contains_key(&FragmentLocus::from(object.root)),
                )?,
            )?;
            self.imported_allocation_words = self
                .imported_allocation_words
                .checked_sub(if self.message_occurrences.is_some() {
                    usize::try_from(previous_words)
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?
                } else {
                    0
                })
                .and_then(|words| words.checked_add(usize::try_from(graph.semantic_words).ok()?))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            object.placement = FragmentCopyPlacement::Direct {
                index: graph.root_index,
                kind: DirectKind::Boxed,
            };
            starts
                .try_reserve(graph.physical_words)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let graph_start = starts.len();
            starts.resize(
                graph_start
                    .checked_add(graph.physical_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                DirectStartShape::Interior,
            );
            if let Some(route) = graph.route.as_ref() {
                for start in route.starts() {
                    starts[graph_start + start.offset] = match start.shape {
                        FragmentObjectShape::Cons => DirectStartShape::Cons,
                        FragmentObjectShape::Tuple | FragmentObjectShape::HamtMap => {
                            DirectStartShape::Boxed
                        }
                        _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                    };
                    if start.private {
                        private_starts
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        private_starts.push(graph_start + start.offset);
                    }
                }
            } else {
                starts[graph_start] = DirectStartShape::Boxed;
                if graph.root_index != graph.base {
                    starts[graph_start + graph.root_index - graph.base] = DirectStartShape::Boxed;
                }
            }
            new_cursor = new_cursor
                .checked_add(graph.physical_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            graphs
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            graphs.insert(ordinal, graph);
        }
        if old_cursor != old_end || starts.len() != new_cursor - first_direct {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        let original = self.take_descriptor_inputs();
        let mut remap = Vec::new();
        remap
            .try_reserve_exact(original.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut records = PlanVec::new_in(allocator.clone());
        records
            .try_reserve_exact(original.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for input in original {
            if matches!(&input, Some(PreparedFragmentDescriptor::Hamt(_))) {
                remap.push(None);
            } else {
                remap.push(Some(
                    first_descriptor
                        .checked_add(records.len())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                ));
                records.push(input);
            }
        }
        for object in self
            .objects
            .iter_mut()
            .filter(|object| object.reused.is_none())
        {
            if let FragmentCopyPlacement::Cold { zero_based_slot } = &mut object.placement {
                *zero_based_slot = remap
                    .get(*zero_based_slot - first_descriptor)
                    .copied()
                    .flatten()
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            }
            if let Some(slot) = &mut object.binary_lease_slot {
                *slot = remap
                    .get(*slot - first_descriptor)
                    .copied()
                    .flatten()
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            }
        }
        let mut exact_starts = PlanVec::new_in(allocator.clone());
        exact_starts
            .try_reserve_exact(starts.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        exact_starts.extend_from_slice(&starts);
        self.direct_words = exact_starts.len();
        self.direct_starts = finish_exact_plan_box(exact_starts, self.direct_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        self.private_map_starts = private_starts;
        let count = records.len();
        let mut exact_records = PlanVec::new_in(allocator);
        exact_records
            .try_reserve_exact(count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        exact_records.extend(records);
        self.descriptor_inputs = finish_exact_plan_box(exact_records, count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        self.message_copied_map_graphs = graphs;
        Ok(())
    }

    pub(super) fn retain_only_auxiliary_objects(&mut self) {
        self.exported =
            PlanVec::new_in(AllocBox::allocator(&self.exported).clone()).into_boxed_slice();
    }

    /// Index of the planned object whose cold record sits at this slot.
    pub(super) fn cold_object_index(&self, zero_based_slot: usize) -> Option<usize> {
        self.objects.iter().position(|object| {
            matches!(
                object.placement,
                FragmentCopyPlacement::Cold { zero_based_slot: slot } if slot == zero_based_slot
            )
        })
    }

    pub(super) fn assign_cold_slots(
        &mut self,
        first_descriptor_slot: usize,
        record_plans: &[DescriptorRecordPlan],
    ) -> Result<(), FragmentHeapCopyRejection> {
        let assign = |slot: usize| -> Result<usize, FragmentHeapCopyRejection> {
            let Some(ordinal) = slot.checked_sub(first_descriptor_slot) else {
                return Ok(slot);
            };
            let plan = record_plans
                .get(ordinal)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            Ok(plan.index)
        };
        for object in self.objects.iter_mut() {
            if let FragmentCopyPlacement::Cold { zero_based_slot } = &mut object.placement {
                *zero_based_slot = assign(*zero_based_slot)?;
            }
            if let Some(LiteralResidentCoordinate::Cold { slot, .. }) = &mut object.reused {
                let index =
                    usize::try_from(*slot - 1).map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                *slot = u32::try_from(
                    assign(index)?
                        .checked_add(1)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                )
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
            }
            if let Some(slot) = &mut object.binary_lease_slot {
                *slot = assign(*slot)?;
            }
        }
        Ok(())
    }

    pub(super) fn message_child(
        &self,
        object: usize,
        field: usize,
    ) -> Result<Option<usize>, FragmentHeapCopyRejection> {
        let Some(occurrences) = &self.message_occurrences else {
            return Ok(None);
        };
        let first = *occurrences
            .first_fields
            .get(object)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        let end = *occurrences
            .first_fields
            .get(
                object
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            )
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        let index = first
            .checked_add(field)
            .filter(|index| *index < end)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        occurrences
            .children
            .get(index)
            .copied()
            .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    pub(super) fn direct_message_copy_words(&self) -> Option<usize> {
        // The same expanded plan retains the copied quantity separately from
        // its physical direct extent. Boxed numbers occupy ordinary cold slots.
        self.objects
            .iter()
            .all(|object| {
                object.reused.is_some()
                    || matches!(
                        object.root.shape(),
                        FragmentObjectShape::Tuple
                            | FragmentObjectShape::Cons
                            | FragmentObjectShape::BigInt
                            | FragmentObjectShape::Float
                            | FragmentObjectShape::Ref
                            | FragmentObjectShape::Port
                            | FragmentObjectShape::Pid
                            | FragmentObjectShape::Binary
                            | FragmentObjectShape::BitBinary
                            | FragmentObjectShape::FlatMap
                            | FragmentObjectShape::HamtMap
                    )
            })
            .then_some(self.imported_allocation_words)
    }

    pub(super) fn objects(&self) -> &[PlannedFragmentObject] {
        &self.objects
    }

    pub(super) fn exported(&self) -> &[usize] {
        &self.exported
    }

    pub(super) fn reused_coordinate(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<LiteralResidentCoordinate>, FragmentHeapCopyRejection> {
        self.by_locus
            .get(&FragmentLocus::from(root))
            .and_then(|index| self.objects.get(*index))
            .map(|object| object.reused)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)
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

    pub(super) fn copied_map_graph(
        &self,
        object_ordinal: usize,
        root: ResolvedFragmentRoot,
    ) -> Option<&PreparedCopiedMapGraph> {
        self.message_copied_map_graphs
            .get(&object_ordinal)
            .or_else(|| self.copied_map_graphs.get(&FragmentLocus::from(root)))
    }

    pub(super) fn flat_key_order(&self, root: ResolvedFragmentRoot) -> Option<&[usize]> {
        self.flat_key_orders
            .get(&FragmentLocus::from(root))
            .map(Box::as_ref)
    }

    pub(super) fn execution_word_for_root(
        &self,
        root: ResolvedFragmentRoot,
        destination: &RegionSetCore,
    ) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
        let object = self
            .by_locus
            .get(&FragmentLocus::from(root))
            .and_then(|index| self.objects.get(*index))
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        super::fragment_object_word(object, destination)
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
    }

    pub(super) fn take_descriptor_inputs(&mut self) -> PlanVec<Option<PreparedFragmentDescriptor>> {
        let empty = PlanVec::new_in(AllocBox::allocator(&self.descriptor_inputs).clone())
            .into_boxed_slice();
        // Reclaim the box as a vector without copying or losing its allocator.
        core::mem::replace(&mut self.descriptor_inputs, empty).into_vec()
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
            PreparedFragmentDescriptor::Hamt(_)
            | PreparedFragmentDescriptor::NativeRecord(_)
            | PreparedFragmentDescriptor::FlatMap(_)
            | PreparedFragmentDescriptor::Fun(_)
            | PreparedFragmentDescriptor::Resident(_) => {
                Err(FragmentHeapCopyRejection::InvalidBinary)
            }
        }
    }

    pub(super) fn binary_descriptor_was_consumed(
        &self,
        zero_based_slot: usize,
        first_descriptor_slot: usize,
    ) -> bool {
        zero_based_slot
            .checked_sub(first_descriptor_slot)
            .and_then(|index| self.descriptor_inputs.get(index))
            .is_some_and(Option::is_none)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentHeapCopyRejection {
    Admission(FragmentHeapCopyAdmissionRejection),
    Transfer(UniqueFragmentTransferRejection),
    TermDomain(TermDomainClockRejection),
    Destination,
    InvalidRoot,
    ExportedRootCountMismatch {
        expected: usize,
        observed: usize,
    },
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
    MapSemantics(PersistentMapRejection),
    Capacity,
    YoungBinaryVHeapAccountingOverflow,
    Allocation,
    PreparationPanicked,
    #[cfg(test)]
    Injected(FragmentHeapCopyFaultPoint),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
pub(super) enum FragmentHeapCopyFaultPoint {
    Existing(RelocationFaultPoint),
    BeforePlanning,
    AfterPlanning,
    BeforeBinaryInlineDataBox,
    AfterResourcePrepared,
    AfterMagicPrepared,
    BeforeNativeRecordSourceChildrenBox,
    BeforeNativeRecordDestinationChildrenBox,
    BeforeFlatMapSourceChildrenBox,
    BeforeFlatMapDestinationChildrenBox,
    AfterImportedFlatMapChild { map: usize, child: usize },
    BeforeFunSourceChildrenBox,
    BeforeFunDestinationChildrenBox,
    AfterImportedFunChild { fun: usize, child: usize },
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

impl RegionSetOwner {
    #[allow(
        clippy::too_many_arguments,
        reason = "field admission reuses the original cohort and its persistent binding"
    )]
    fn admit_discovered_map_field(
        &self,
        lease: &SchedulerTermLease,
        destination: &FragmentHeapCopyDestination,
        field: PersistentMapPairRoot,
        origin_source: usize,
        sources: &mut Vec<FragmentHeapCopySource>,
        persistent: Option<&Arc<PersistentTermValueSource>>,
        nested: &mut NestedMapCopyMemo,
    ) -> Result<PreparedCopiedMapField, FragmentHeapCopyRejection> {
        match field {
            PersistentMapPairRoot::Fragment(root) => {
                if let Some(source) = sources
                    .iter()
                    .position(|source| source.matches_shared_import_source(&root, persistent))
                {
                    return Ok(PreparedCopiedMapField::Source {
                        source,
                        root: root
                            .resolve()
                            .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?,
                    });
                }
                self.prepare_copied_map_field(
                    lease,
                    destination,
                    PersistentMapPairRoot::Fragment(root),
                    sources,
                    persistent,
                )
            }
            PersistentMapPairRoot::NestedMap(edge) => {
                let key = NestedMapCopyKey::new(&edge, persistent);
                if let Some(field) = nested.get(key) {
                    return Ok(field);
                }
                // Activated nested Stores already name an exact original
                // map locus. Keep that qualification instead of registering a
                // temporary wrapper, which would erase the map's origin.
                let original = &sources[origin_source];
                let literal_root = match (
                    original.module_literal_map_lineage(),
                    original.module_literal_hamt_cohort(),
                ) {
                    (Some(lineage), Some(cohort)) => {
                        lineage.large_postorder().iter().find_map(|state| {
                            let store = cohort.store(*state)?;
                            if !core::ptr::eq(store.as_ref(), edge.store()) {
                                return None;
                            }
                            lineage.large_map(*state).map(|(root, _)| root)
                        })
                    }
                    _ => None,
                };
                let field = match literal_root {
                    Some(root) => PreparedCopiedMapField::Source {
                        source: origin_source,
                        root,
                    },
                    None => self.prepare_copied_map_field(
                        lease,
                        destination,
                        PersistentMapPairRoot::NestedMap(edge.clone_for_root()),
                        sources,
                        persistent,
                    )?,
                };
                nested.insert(key, edge, field)?;
                Ok(field)
            }
            field @ PersistentMapPairRoot::Inline(_) => {
                self.prepare_copied_map_field(lease, destination, field, sources, persistent)
            }
        }
    }

    fn normalize_copy_forest(
        discoveries: &mut [FragmentCopyDiscovery],
        sources: &[FragmentHeapCopySource],
        input_sources: usize,
        work: &mut PlanVec<VisitFrame>,
        prune_redirected_body: bool,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let bound = discoveries
            .iter()
            .try_fold(0usize, |count, discovery| {
                count.checked_add(discovery.discovered.len())
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        for source in 0..discoveries.len() {
            for index in 0..discoveries[source].discovered.len() {
                let root = discoveries[source].discovered[index];
                let locus = FragmentLocus::from(root);
                let Some(mut origin) = discoveries[source]
                    .origin_results
                    .get(&locus)
                    .copied()
                    .flatten()
                else {
                    continue;
                };
                let mut hops = 0usize;
                while let DiscoveredFragmentOrigin::Planned(target) = origin {
                    if hops == bound || (target.source == source && target.root == root) {
                        return Err(FragmentHeapCopyRejection::Cycle);
                    }
                    let target_discovery = discoveries
                        .get(target.source)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if !target_discovery
                        .states
                        .contains_key(&FragmentLocus::from(target.root))
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let next = target_discovery
                        .origin_results
                        .get(&FragmentLocus::from(target.root))
                        .copied()
                        .flatten();
                    let Some(next) = next else {
                        break;
                    };
                    origin = next;
                    hops += 1;
                }
                discoveries[source]
                    .origin_results
                    .insert(locus, Some(origin));
            }
        }
        if !prune_redirected_body {
            return Ok(());
        }
        // Reuse discovery's existing state tables as marks. Only the original
        // caller exports and fields of still-live copied bodies seed work;
        // synthesized wrapper exports are auxiliary graph coordinates.
        for discovery in discoveries.iter_mut() {
            discovery.states.clear();
        }
        work.clear();
        for source in 0..input_sources {
            for root in discoveries[source]
                .roots
                .iter()
                .take(sources[source].root_count())
                .copied()
            {
                work.try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                work.push(VisitFrame::copy(source, root, false));
            }
        }
        while let Some(frame) = work.pop() {
            let locus = FragmentLocus::from(frame.root);
            let discovery = discoveries
                .get_mut(frame.source)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            if discovery.states.contains_key(&locus) {
                continue;
            }
            discovery
                .states
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            discovery.states.insert(locus, VisitState::Complete);
            if let Some(origin) = discovery.origin_results.get(&locus).copied().flatten() {
                if let DiscoveredFragmentOrigin::Planned(target) = origin {
                    work.try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    work.push(VisitFrame::copy(target.source, target.root, false));
                }
                continue;
            }
            if let Some(rows) = discovery.copied_maps.get(&locus) {
                for (_, key, value) in rows {
                    for field in [key, value] {
                        if let PreparedCopiedMapField::Source { source, root } = field {
                            work.try_reserve(1)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            work.push(VisitFrame::copy(*source, *root, false));
                        }
                    }
                }
                continue;
            }
            let source = &sources[frame.source];
            let fields = match frame.root.shape() {
                FragmentObjectShape::Tuple
                | FragmentObjectShape::Cons
                | FragmentObjectShape::Fun
                | FragmentObjectShape::FlatMap
                | FragmentObjectShape::HamtMap => Some(
                    source
                        .storage()
                        .object_fields(frame.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?,
                ),
                FragmentObjectShape::NativeRecord => Some(
                    source
                        .storage()
                        .native_record_projection(frame.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                        .physical_children,
                ),
                _ => None,
            };
            for field in fields.into_iter().flatten() {
                if let DecodedFragmentStorageWord::Local(reference) =
                    field.decode().map_err(FragmentHeapCopyRejection::Word)?
                {
                    let root = source
                        .storage()
                        .resolve_reference(reference)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    work.try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    work.push(VisitFrame::copy(frame.source, root, false));
                }
            }
        }
        for discovery in discoveries {
            let states = &discovery.states;
            let origins = &discovery.origin_results;
            discovery
                .discovered
                .retain(|root| states.contains_key(&FragmentLocus::from(*root)));
            discovery
                .roots
                .retain(|root| states.contains_key(&FragmentLocus::from(*root)));
            discovery.copied_maps.retain(|locus, _| {
                states.contains_key(locus) && origins.get(locus).is_none_or(Option::is_none)
            });
            discovery
                .resource_by_locus
                .retain(|locus, _| states.contains_key(locus));
            discovery
                .magic_by_locus
                .retain(|locus, _| states.contains_key(locus));
            discovery
                .binary_by_locus
                .retain(|locus, _| states.contains_key(locus));
            discovery.binary_lease_by_carrier.retain(|carrier, _| discovery.binary_by_locus.values().any(|binary|
                matches!(binary, UnplacedFragmentBinary::Leased { carrier: used, .. } if used == carrier)));
        }
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one source cohort owns discovery, qualified origins and final layout"
    )]
    pub(super) fn prepare_alias_preserving_fragment_plans(
        &self,
        lease: &SchedulerTermLease,
        destination: &FragmentHeapCopyDestination,
        sources: &mut Vec<FragmentHeapCopySource>,
        resident: &LiveB5Source<'_>,
        first_direct: usize,
        first_descriptor: usize,
        faults: &FragmentHeapCopyFaultSelector,
        import_faults: &OwnedTermImportBatchFaultSelector,
    ) -> Result<Vec<FragmentCopyPlan>, FragmentHeapCopyRejection> {
        let input_sources = sources.len();
        let vm = lease.vm_identity_domain();
        let allocator = capture_allocator();
        let mut discoveries = Vec::new();
        discoveries
            .try_reserve_exact(sources.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mode = |source: &FragmentHeapCopySource| {
            if source.module_literal_hamt_states().is_some() {
                FragmentCopyMapMode::ModuleLiteral
            } else {
                FragmentCopyMapMode::Canonical
            }
        };
        for (index, source) in sources.iter().enumerate() {
            source
                .prepare_persistent_literal_borrowing(Some(&sources[..index]))
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            discoveries.push(FragmentCopyPlan::open_discovery(
                source,
                mode(source),
                Some((resident, &vm, None, None)),
            )?);
        }
        let mut work = PlanVec::new_in(allocator.clone());
        let roots = discoveries
            .iter()
            .try_fold(0_usize, |count, discovery| {
                count.checked_add(discovery.roots.len())
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        work.try_reserve(roots)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        // Distinct source roots can retain the same immutable Fragment
        // backing. Keep one destination representative for each original
        // allocation locus across the complete import cohort.
        let mut allocation_memo: PlanMap<
            (crate::execution_word::UniqueFragmentIdentity, FragmentLocus),
            (usize, ResolvedFragmentRoot),
        > = plan_map(&allocator);
        allocation_memo
            .try_reserve(roots)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for (source, discovery) in discoveries.iter().enumerate().rev() {
            for root in discovery.roots.iter().rev().copied() {
                work.push(VisitFrame::copy(source, root, false));
            }
        }
        let mut nested = NestedMapCopyMemo::new(&allocator);
        let mut joined_head = false;
        let mut redirected_head_body = false;
        while let Some(frame) = work.pop() {
            let source = frame.source;
            let locus = FragmentLocus::from(frame.root);
            let allocation_key = (sources[source].fragment_identity(), locus);
            let origin = if frame.exit || discoveries[source].states.contains_key(&locus) {
                None
            } else if let Some((prior, root)) = allocation_memo
                .get(&allocation_key)
                .filter(|(prior, root)| *prior != source || *root != frame.root)
            {
                Some(
                    discoveries[*prior]
                        .origin_results
                        .get(&FragmentLocus::from(*root))
                        .copied()
                        .flatten()
                        .unwrap_or(DiscoveredFragmentOrigin::Planned(PlannedFragmentOrigin {
                            source: *prior,
                            root: *root,
                        })),
                )
            } else {
                FragmentCopyPlan::lookup_discovered_literal_origin(
                    &vm,
                    &sources[source],
                    frame.root,
                    sources,
                    &discoveries,
                )?
            };
            let head_edge = if frame.exit || discoveries[source].states.contains_key(&locus) {
                None
            } else {
                sources[source]
                    .detached_map_head(frame.root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                    .map(|head| PersistentNestedStoreEdge::from_shared(Arc::clone(head)))
            };
            let head_key = head_edge
                .as_ref()
                .map(|edge| NestedMapCopyKey::new(edge, sources[source].persistent_value_source()));
            let prior_head = head_key.and_then(|key| nested.get(key));
            joined_head |= matches!(prior_head,
                Some(PreparedCopiedMapField::Source { source: prior, root })
                    if prior != source || root != frame.root);
            let origin = origin.or_else(|| match prior_head {
                Some(PreparedCopiedMapField::Source {
                    source: prior,
                    root,
                }) if prior != source || root != frame.root => Some(
                    discoveries[prior]
                        .origin_results
                        .get(&FragmentLocus::from(root))
                        .copied()
                        .flatten()
                        .unwrap_or(DiscoveredFragmentOrigin::Planned(PlannedFragmentOrigin {
                            source: prior,
                            root,
                        })),
                ),
                _ => None,
            });
            if let Some(edge) = head_edge
                && let Some(key) = head_key
                && prior_head.is_none()
            {
                nested.insert(
                    key,
                    edge,
                    PreparedCopiedMapField::Source {
                        source,
                        root: frame.root,
                    },
                )?;
            }
            if !frame.exit && !discoveries[source].states.contains_key(&locus) {
                if !allocation_memo.contains_key(&allocation_key) {
                    allocation_memo
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    allocation_memo.insert(allocation_key, (source, frame.root));
                }
            }
            let mut captured = None;
            let mut charge = None;
            let mut ref_events: Option<&mut dyn FnMut([u32; 3])> = None;
            if !FragmentCopyPlan::discover_frame(
                &mut discoveries[source],
                &sources[source],
                frame,
                &mut work,
                faults,
                mode(&sources[source]),
                Some((resident, &vm, None, None)),
                &mut charge,
                None,
                origin,
                Some(&mut captured),
                &mut ref_events,
            )? {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            // A later exact head can discover stronger literal reuse than its
            // earlier generic graft. Redirect that representative too; final
            // normalization and reachability prune its obsolete body.
            if let Some(PreparedCopiedMapField::Source {
                source: prior,
                root,
            }) = prior_head
                && (prior != source || root != frame.root)
                && let Some(actual) = discoveries[source]
                    .origin_results
                    .get(&FragmentLocus::from(frame.root))
                    .copied()
                    .flatten()
            {
                let points_to_prior = matches!(actual, DiscoveredFragmentOrigin::Planned(target)
                    if target.source == prior && target.root == root);
                if !points_to_prior {
                    redirected_head_body = true;
                    discoveries[prior]
                        .origin_results
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    discoveries[prior]
                        .origin_results
                        .insert(FragmentLocus::from(root), Some(actual));
                }
            }
            let Some(captured) = captured else {
                continue;
            };
            let persistent = sources[source].persistent_value_source().map(Arc::clone);
            let mut rows = Vec::new();
            rows.try_reserve_exact(captured.rows.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for (hash, key, value) in captured.rows {
                let key = self.admit_discovered_map_field(
                    lease,
                    destination,
                    key,
                    source,
                    sources,
                    persistent.as_ref(),
                    &mut nested,
                )?;
                let value = self.admit_discovered_map_field(
                    lease,
                    destination,
                    value,
                    source,
                    sources,
                    persistent.as_ref(),
                    &mut nested,
                )?;
                rows.push((hash, key, value));
            }
            // New owners already reside in the original source vector before
            // any discovery allocation or projection can fail or unwind.
            while discoveries.len() < sources.len() {
                let index = discoveries.len();
                sources[index]
                    .prepare_persistent_literal_borrowing(Some(&sources[..index]))
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                discoveries
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                discoveries.push(FragmentCopyPlan::open_discovery(
                    &sources[index],
                    mode(&sources[index]),
                    Some((resident, &vm, None, None)),
                )?);
            }
            for (_, key, value) in rows.iter().rev() {
                for field in [value, key] {
                    if let PreparedCopiedMapField::Source { source, root } = field {
                        discoveries[*source]
                            .roots
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        discoveries[*source].roots.push(*root);
                        work.try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        work.push(VisitFrame::copy(*source, *root, false));
                    }
                }
            }
            discoveries[source]
                .copied_maps
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            if discoveries[source]
                .copied_maps
                .insert(FragmentLocus::from(captured.root), rows)
                .is_some()
            {
                return Err(FragmentHeapCopyRejection::DuplicateObject);
            }
        }
        if joined_head {
            Self::normalize_copy_forest(
                &mut discoveries,
                sources,
                input_sources,
                &mut work,
                redirected_head_body,
            )?;
        }
        if let Some(first) = discoveries.first_mut() {
            first.stack = work;
        }
        for (source, discovery) in sources.iter().zip(&mut discoveries) {
            FragmentCopyPlan::prepare_discovery_schedule(source, mode(source), discovery)?;
            let mut charge = None;
            FragmentCopyPlan::finish_discovery(
                source,
                Some((resident, &vm, None, None)),
                &mut charge,
                discovery,
                None,
            )?;
        }
        let mut layouts = Vec::new();
        layouts
            .try_reserve_exact(discoveries.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut direct = first_direct;
        let mut descriptor = first_descriptor;
        for (index, discovery) in discoveries.into_iter().enumerate() {
            let layout = FragmentCopyPlan::layout_discovery(
                &sources[index],
                direct,
                descriptor,
                faults,
                mode(&sources[index]),
                Some((resident, &vm, None, None)),
                Some((&sources[..index], &layouts)),
                None,
                discovery,
            )?;
            direct = direct
                .checked_add(layout.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            descriptor = descriptor
                .checked_add(layout.descriptor_inputs.len())
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            layouts.push(layout);
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(index + 1))?;
        }
        UnsealedFragmentCopyLayout::seal_forest(layouts)
    }
}
