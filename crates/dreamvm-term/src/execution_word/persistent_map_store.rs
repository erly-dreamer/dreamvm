//! Detached persistent map for the currently portable root universe.
//!
//! This module owns the current persistent-map semantic store. It owns no
//! process word and exposes no runtime facade. The store admits portable
//! immediates and sealed local Fragment roots for tuples, native records,
//! dormant Fun values,
//! cons cells, finite floats, canonical bignums, resources, ordinary
//! VM-local and manifest-joined External identities, manifest-joined local
//! MagicRef numeric shells, and validated binary or bit binary windows from one
//! exact VM. Structurally sealed Fragment flat-map and
//! raw-HAMT pair enumerations use the same representation-neutral iterative map
//! engine at any admitted graph depth. A consuming same-VM constructor
//! separately admits a direct nested Store root.
//! Immutable HAMT nodes path-copy across versions while each compound key or
//! value retains an independently retireable Fragment cohort or nested Store
//! edge.

mod owned_comparison;
pub use owned_comparison::{
    OwnedTermContainerShape, OwnedTermContainerShapeProgress, OwnedTermExactCompareProgress,
    OwnedTermExactCompareWorkspace, OwnedTermValueProjectionProgress,
};

use allocator_api2::{boxed::Box as ControlBox, vec::Vec as ControlVec};
use core::cmp::Ordering;
use core::convert::Infallible;
use core::fmt;
use core::hash::BuildHasherDefault;
use core::hash::{Hash, Hasher};
use core::mem::{align_of, size_of, size_of_val};
use dreamvm_alloc::{OriginAllocator, capture_allocator};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Weak};

use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, Sign as NumBigIntSign};

use crate::VmIdentityDomain;
use crate::atom_registry;
use crate::otp_hamt::{
    BulkKeySemantics, Entry as OtpHamtEntry, InsertPolicy, KeySemantics, MapKeyHash64,
    MapKeyHasher64, OtpHamtAllocationIdentity, OtpHamtConsumingVisitor, OtpHamtCursor,
    OtpHamtCursorCheckpoint, OtpHamtError, OtpHamtHashNode, OtpHamtHashNodeTag, OtpHamtMap,
    OtpHamtPhysicalEvent, OtpHamtPreparedSelectedRemoval, OtpHamtQueryRoute, OtpHamtResumeError,
    PreplannedRow, ValueIdentity,
};
use crate::vm_identity::ValidatedLocalIdentityPayload;
use crate::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
use crate::{FunKind, ResourceRef};

use super::fragment_lifecycle::{
    FragmentHeapCopySource, JoinedFragmentBinarySemanticView,
    JoinedFragmentExternalIdentityNumericRef, JoinedFragmentExternalIdentitySemantic,
    JoinedFragmentLocalMagicIdentityRejection, JoinedFragmentResourceIdentity,
    LocalFragmentBuilding, ModuleLiteralInternalRootRejection, OwnedTerm,
    OwnedTermPublicationRejection, OwnedTermStorage, RootResolutionRejection,
};
use super::hamt_layout::{
    HamtLayoutRejection, HamtRouteHashChild, HamtRouteLayout, HamtRouteLeaf, HamtRouteNode,
    HamtRouteStart, build_hamt_route_layout_with_bound,
};
use super::otp_internal_hash::{
    OtpHashEntryRole, OtpHashReport, OtpHashTask, OtpHashVisit, OtpMapHashPath, is_immediate_value,
    otp_immediate_value_word, otp_internal_hash_with_workspace,
};
use super::persistent_map::{
    PersistentFragmentSemanticEdge, PersistentFragmentSemanticWeakEdge, PersistentMapPairRoot,
    PersistentRoot, PersistentRootProjection, PortableImmediate,
};
use super::region_set::{RegionSetFragmentDetachRejection, seal_nested_store_owned_fragment};
use super::structural_fragment::{
    FragmentBackingV1, FragmentBigIntLimbs, FragmentBigIntSign, FragmentNumericProjection,
    FragmentProjectionRejection, FragmentStructuralHamtNodeKind, FragmentStructuralMapCursor,
    ResolvedFragmentRoot,
};
use super::term_domain::SchedulerTermLease;
use super::{
    DecodedFragmentStorageWord, FragmentObjectShape, FragmentStorageWord, FragmentStorageWordError,
    LexicalFconvF64, LexicalFunctionArityArgument, LexicalTermClass, ObjectKind, OtpUtfSizingRole,
    SMALL_MAX, SMALL_MIN, SharedFragmentRoot, UniqueFragmentIdentity,
};

mod semantic_kernel;
pub(in crate::execution_word) use semantic_kernel::SemanticEquality;
pub(in crate::execution_word) use semantic_kernel::scalar_equal_with;
#[cfg(test)]
use semantic_kernel::semantic_equal_with;
pub(in crate::execution_word) use semantic_kernel::{
    INLINE_EXACT_WORK, InlineWork, semantic_hash_bounded, semantic_values_equal_bounded,
};

#[cfg(test)]
use super::BINARY_WINDOW_INLINE;

mod lexical;
mod shared_copy_size;
pub(super) use shared_copy_size::{
    module_literal_area_words, module_literal_root_words, persistent_literal_area_words,
    persistent_literal_copy_shape_supported,
};
#[cfg(test)]
mod test_support;
pub use lexical::*;
#[cfg(test)]
use test_support::{
    ARMED_FAULT, FORCE_BULK_SEMANTIC_CONTRACT, OwnedSemanticNestedStoreSortComparator,
    PersistentMapExactCompareProgress, PersistentMapExactCompareReport,
    PersistentMapExactCompareSemanticStage, PersistentMapLookup, PersistentMapNestedRootError,
    SEMANTIC_RESERVE_FAULT, arm_bulk_semantic_contract_fault, arm_lineage_reserve_fault,
    clear_lineage_reserve_fault, clear_pair_latch_reserve_attempts, exact_compare_report,
    exact_semantic_compare, exact_semantic_hash_with_limit, lineage_reserve_attempt,
    record_pair_latch_reserve_attempt, semantic_compare, semantic_equal, semantic_hash,
};
#[cfg(test)]
pub(in crate::execution_word) use test_support::{
    ModuleLiteralHamtStoreCensusReport, PersistentMapFault, arm_fault, arm_semantic_reserve_fault,
    clear_semantic_reserve_fault, exact_semantic_compare_for_test, exact_semantic_equal,
    observe_module_literal_hamt_stores, semantic_hash_with,
};

#[derive(Clone, Copy, Default)]
pub(super) struct FixedMapKeyState;

/// Exact failure before publication of a new immutable map version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapRejection {
    ForeignStoreScope,
    ForeignRoot,
    PublicationClosed,
    ExternalIdentityProvenance,
    InvalidFragmentRoot,
    InvalidFragmentProjection,
    InvalidFragmentWord,
    NonCanonicalSmallInteger,
    NonCanonicalBoxedInteger,
    NonFiniteFloat,
    UnknownCanonicalAtom {
        index: u32,
    },
    CyclicFragmentGraph,
    CyclicNestedMapGraph,
    SharedFragmentCohort {
        strong_count: usize,
    },
    AliasedIndependentCohorts,
    DuplicateKey,
    MissingKey,
    SemanticPlanIdentityMismatch,
    SemanticPlanSourceChanged,
    SemanticPlanRoleMismatch,
    SemanticPlanBindingExpired,
    Storage {
        stage: &'static str,
    },
    SemanticWorkspaceLimit {
        required_pair_visits: usize,
        required_task_slots: usize,
        required_fragment_owner_slots: usize,
        retained_fragment_schedule_count: usize,
        retained_fragment_schedule_payload_bytes: u64,
        required_nested_store_slots: usize,
        required_nested_entry_slots: usize,
        required_nested_dependency_slots: usize,
        required_known_payload_bytes: usize,
        configured_known_payload_bytes: usize,
    },
    SemanticContract {
        message: &'static str,
    },
    InvalidHamtInvariant {
        message: &'static str,
    },
    CounterOverflow,
    #[cfg(test)]
    FaultInjected(PersistentMapFault),
}

impl fmt::Display for PersistentMapRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForeignStoreScope => {
                formatter.write_str("persistent map scope belongs to another VM")
            }
            Self::ForeignRoot => formatter.write_str("persistent root belongs to another VM"),
            Self::PublicationClosed => {
                formatter.write_str("persistent binding publication is closed")
            }
            Self::ExternalIdentityProvenance => {
                formatter.write_str("persistent MagicRef carries external identity provenance")
            }
            Self::InvalidFragmentRoot => {
                formatter.write_str("persistent Fragment root no longer resolves")
            }
            Self::InvalidFragmentProjection => {
                formatter.write_str("persistent Fragment graph projection is invalid")
            }
            Self::InvalidFragmentWord => {
                formatter.write_str("persistent Fragment graph contains an invalid field word")
            }
            Self::NonCanonicalSmallInteger => formatter
                .write_str("persistent map semantic source exposed a non-i60 small integer"),
            Self::NonCanonicalBoxedInteger => formatter
                .write_str("persistent map semantic source exposed an i60 integer as a bignum"),
            Self::NonFiniteFloat => {
                formatter.write_str("persistent map semantic source exposed a nonfinite float")
            }
            Self::UnknownCanonicalAtom { index } => write!(
                formatter,
                "Fragment atom index {index} is absent from the canonical registry"
            ),
            Self::CyclicFragmentGraph => formatter.write_str("persistent Fragment graph is cyclic"),
            Self::CyclicNestedMapGraph => {
                formatter.write_str("persistent nested Store graph is cyclic")
            }
            Self::SharedFragmentCohort { strong_count } => write!(
                formatter,
                "persistent Fragment cohort has {strong_count} strong owners"
            ),
            Self::AliasedIndependentCohorts => formatter
                .write_str("independently replaceable persistent roots share one Fragment cohort"),
            Self::DuplicateKey => {
                formatter.write_str("persistent map input contains an exact duplicate key")
            }
            Self::MissingKey => formatter.write_str("persistent map update key is absent"),
            Self::SemanticPlanIdentityMismatch => {
                formatter.write_str("persistent semantic plan belongs to another source")
            }
            Self::SemanticPlanSourceChanged => {
                formatter.write_str("persistent semantic plan source publication changed")
            }
            Self::SemanticPlanRoleMismatch => {
                formatter.write_str("persistent semantic plan source role changed")
            }
            Self::SemanticPlanBindingExpired => {
                formatter.write_str("persistent semantic plan owner binding expired")
            }
            Self::Storage { stage } => {
                write!(formatter, "persistent map storage exhausted at {stage}")
            }
            Self::SemanticWorkspaceLimit {
                required_pair_visits,
                required_task_slots,
                required_fragment_owner_slots,
                retained_fragment_schedule_count,
                retained_fragment_schedule_payload_bytes,
                required_nested_store_slots,
                required_nested_entry_slots,
                required_nested_dependency_slots,
                required_known_payload_bytes,
                configured_known_payload_bytes,
            } => write!(
                formatter,
                "persistent map semantic workspace requires {required_pair_visits} pair visits, \
                 {required_task_slots} task slots, {required_fragment_owner_slots} Fragment owner \
                 slots, {retained_fragment_schedule_count} Fragment schedules with \
                 {retained_fragment_schedule_payload_bytes} retained known payload bytes, \
                 {required_nested_store_slots} nested Store slots, \
                 {required_nested_entry_slots} nested entry slots, \
                 {required_nested_dependency_slots} nested dependency slots, \
                 {required_known_payload_bytes} known payload bytes, above the \
                 {configured_known_payload_bytes}-byte limit"
            ),
            Self::SemanticContract { message } => {
                write!(
                    formatter,
                    "persistent map semantic contract failed: {message}"
                )
            }
            Self::InvalidHamtInvariant { message } => {
                write!(formatter, "persistent map HAMT invariant failed: {message}")
            }
            Self::CounterOverflow => {
                formatter.write_str("persistent map observation counter overflow")
            }
            #[cfg(test)]
            Self::FaultInjected(stage) => write!(formatter, "persistent map fault at {stage:?}"),
        }
    }
}

impl std::error::Error for PersistentMapRejection {}

impl From<RootResolutionRejection> for PersistentMapRejection {
    fn from(_: RootResolutionRejection) -> Self {
        Self::InvalidFragmentRoot
    }
}

impl From<FragmentProjectionRejection> for PersistentMapRejection {
    fn from(_: FragmentProjectionRejection) -> Self {
        Self::InvalidFragmentProjection
    }
}

impl From<FragmentStorageWordError> for PersistentMapRejection {
    fn from(_: FragmentStorageWordError) -> Self {
        Self::InvalidFragmentWord
    }
}

#[cfg(test)]
fn semantic_reserve_attempt(stage: &'static str) -> Result<(), PersistentMapRejection> {
    SEMANTIC_RESERVE_FAULT.with(|control| {
        let (armed, ordinal) = control.get();
        let next = ordinal
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if armed == Some(ordinal) {
            control.set((None, next));
            Err(PersistentMapRejection::Storage { stage })
        } else {
            control.set((armed, next));
            Ok(())
        }
    })
}

#[cfg(not(test))]
fn semantic_reserve_attempt(_stage: &'static str) -> Result<(), PersistentMapRejection> {
    Ok(())
}

fn reserve_semantic_vec<T>(
    values: &mut Vec<T>,
    additional: usize,
    exact: bool,
    stage: &'static str,
) -> Result<(), PersistentMapRejection> {
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    if required <= values.capacity() {
        return Ok(());
    }
    semantic_reserve_attempt(stage)?;
    if exact {
        values.try_reserve_exact(additional)
    } else {
        values.try_reserve(additional)
    }
    .map_err(|_| PersistentMapRejection::Storage { stage })
}

fn reserve_semantic_table<K, V, S>(
    table: &mut HashMap<K, V, S>,
    additional: usize,
    stage: &'static str,
) -> Result<(), PersistentMapRejection>
where
    K: Eq + Hash,
    S: core::hash::BuildHasher,
{
    let required = table
        .len()
        .checked_add(additional)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    if required <= table.capacity() {
        return Ok(());
    }
    semantic_reserve_attempt(stage)?;
    table
        .try_reserve(additional)
        .map_err(|_| PersistentMapRejection::Storage { stage })?;
    Ok(())
}

pub(super) fn reserve_semantic_vec_with_budget<T>(
    values: &mut Vec<T>,
    additional: usize,
    exact: bool,
    stage: &'static str,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
    match budget {
        Some(budget) => budget.reserve_vec(values, additional, exact, stage),
        None => reserve_semantic_vec(values, additional, exact, stage),
    }
}

pub(super) fn reserve_semantic_table_with_budget<K, V, S>(
    table: &mut HashMap<K, V, S>,
    additional: usize,
    stage: &'static str,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    K: Eq + Hash,
    S: core::hash::BuildHasher,
{
    match budget {
        Some(budget) => budget.reserve_table(table, additional, stage),
        None => reserve_semantic_table(table, additional, stage),
    }
}

fn reserve_schedule_vec_with_budget<T>(
    values: &mut ScheduleVec<T>,
    additional: usize,
    exact: bool,
    stage: &'static str,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection> {
    let required = values
        .len()
        .checked_add(additional)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    if required <= values.capacity() {
        return Ok(());
    }
    let old_capacity = values.capacity();
    if let Some(budget) = budget {
        let amortized_capacity = old_capacity
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        budget.preflight_growth(
            old_capacity,
            required.max(amortized_capacity).max(4),
            size_of::<T>(),
        )?;
    }
    semantic_reserve_attempt(stage)?;
    if exact {
        values.try_reserve_exact(additional)
    } else {
        values.try_reserve(additional)
    }
    .map_err(|_| PersistentMapRejection::Storage { stage })?;
    if let Some(budget) = budget {
        budget.commit_growth(old_capacity, values.capacity(), size_of::<T>())?;
    }
    Ok(())
}

fn reserve_schedule_table_with_budget<K, V>(
    table: &mut ScheduleTable<K, V>,
    additional: usize,
    stage: &'static str,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(), PersistentMapRejection>
where
    K: Eq + Hash,
{
    let required = table
        .len()
        .checked_add(additional)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    if required <= table.capacity() {
        return Ok(());
    }
    let old_capacity = table.capacity();
    if let Some(budget) = budget {
        let authorized_capacity = required
            .max(4)
            .checked_next_power_of_two()
            .and_then(|capacity| capacity.checked_mul(2))
            .map(|capacity| capacity.max(old_capacity))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        budget.preflight_growth(old_capacity, authorized_capacity, size_of::<(K, V)>())?;
    }
    semantic_reserve_attempt(stage)?;
    table
        .try_reserve(additional)
        .map_err(|_| PersistentMapRejection::Storage { stage })?;
    if let Some(budget) = budget {
        budget.commit_growth(old_capacity, table.capacity(), size_of::<(K, V)>())?;
    }
    Ok(())
}

/// One lexical known-payload authority for a prepared semantic operation.
///
/// Store source discovery, canonical-order planning, retained semantic edges,
/// and shared-kernel scratch all charge this authority for one exact equality
/// or hash operation. Callers whose complete preparation boundary is not yet
/// owned here must keep using their existing route.
pub(super) struct SemanticWorkspaceBudget {
    live_known_payload_bytes: Cell<usize>,
    peak_known_payload_bytes: Cell<usize>,
    configured_known_payload_bytes: usize,
}

impl SemanticWorkspaceBudget {
    pub(super) fn new(configured_known_payload_bytes: usize) -> Self {
        Self {
            live_known_payload_bytes: Cell::new(0),
            peak_known_payload_bytes: Cell::new(0),
            configured_known_payload_bytes,
        }
    }

    pub(super) fn scratch(&self) -> SemanticWorkspaceScratchBudget<'_> {
        let checkpoint_known_payload_bytes = self.live_known_payload_bytes.get();
        SemanticWorkspaceScratchBudget {
            owner: self,
            checkpoint_known_payload_bytes,
            restore_checkpoint: true,
        }
    }

    fn preflight_growth(
        &self,
        old_capacity: usize,
        authorized_capacity: usize,
        element_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        let additional_known_payload_bytes = authorized_capacity
            .checked_sub(old_capacity)
            .and_then(|additional| additional.checked_mul(element_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let required_known_payload_bytes = self
            .live_known_payload_bytes
            .get()
            .checked_add(additional_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required_known_payload_bytes > self.configured_known_payload_bytes {
            return Err(self.limit_rejection(required_known_payload_bytes));
        }
        Ok(())
    }

    fn commit_growth(
        &self,
        old_capacity: usize,
        new_capacity: usize,
        element_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        let additional_known_payload_bytes = new_capacity
            .checked_sub(old_capacity)
            .and_then(|additional| additional.checked_mul(element_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let required_known_payload_bytes = self
            .live_known_payload_bytes
            .get()
            .checked_add(additional_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required_known_payload_bytes > self.configured_known_payload_bytes {
            return Err(self.limit_rejection(required_known_payload_bytes));
        }
        self.live_known_payload_bytes
            .set(required_known_payload_bytes);
        self.peak_known_payload_bytes.set(
            self.peak_known_payload_bytes
                .get()
                .max(required_known_payload_bytes),
        );
        Ok(())
    }

    fn release_known_payload_bytes(
        &self,
        released_known_payload_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        let retained = self
            .live_known_payload_bytes
            .get()
            .checked_sub(released_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.live_known_payload_bytes.set(retained);
        Ok(())
    }

    fn retain_owned_payload(
        &self,
        additional_known_payload_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.commit_growth(0, additional_known_payload_bytes, 1)
    }

    fn reserve_vec<T>(
        &self,
        values: &mut Vec<T>,
        additional: usize,
        exact: bool,
        stage: &'static str,
    ) -> Result<(), PersistentMapRejection> {
        let mut scratch = self.scratch();
        scratch.reserve_vec(values, additional, exact, stage)?;
        scratch.retain_all();
        Ok(())
    }

    fn reserve_table<K, V, S>(
        &self,
        table: &mut HashMap<K, V, S>,
        additional: usize,
        stage: &'static str,
    ) -> Result<(), PersistentMapRejection>
    where
        K: Eq + Hash,
        S: core::hash::BuildHasher,
    {
        let mut scratch = self.scratch();
        scratch.reserve_table(table, additional, stage)?;
        scratch.retain_all();
        Ok(())
    }

    fn limit_rejection(&self, required_known_payload_bytes: usize) -> PersistentMapRejection {
        PersistentMapRejection::SemanticWorkspaceLimit {
            required_pair_visits: 0,
            required_task_slots: 0,
            required_fragment_owner_slots: 0,
            retained_fragment_schedule_count: 0,
            retained_fragment_schedule_payload_bytes: 0,
            required_nested_store_slots: 0,
            required_nested_entry_slots: 0,
            required_nested_dependency_slots: 0,
            required_known_payload_bytes,
            configured_known_payload_bytes: self.configured_known_payload_bytes,
        }
    }
}

/// A transient scratch charge that restores its lexical owner's baseline on
/// every return path, including typed failure and unwind.
pub(super) struct SemanticWorkspaceScratchBudget<'owner> {
    owner: &'owner SemanticWorkspaceBudget,
    checkpoint_known_payload_bytes: usize,
    restore_checkpoint: bool,
}

impl SemanticWorkspaceScratchBudget<'_> {
    fn retain_all(&mut self) {
        self.restore_checkpoint = false;
    }

    pub(super) fn retain_known_payload_bytes(
        &mut self,
        retained_known_payload_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        let required = self
            .checkpoint_known_payload_bytes
            .checked_add(retained_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required > self.owner.configured_known_payload_bytes {
            return Err(self.owner.limit_rejection(required));
        }
        self.owner.live_known_payload_bytes.set(required);
        self.owner
            .peak_known_payload_bytes
            .set(self.owner.peak_known_payload_bytes.get().max(required));
        self.restore_checkpoint = false;
        Ok(())
    }

    fn replace_with_exact_retained_payload(
        &mut self,
        retained_known_payload_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        if retained_known_payload_bytes > self.owner.configured_known_payload_bytes {
            return Err(self.owner.limit_rejection(retained_known_payload_bytes));
        }
        self.owner.peak_known_payload_bytes.set(
            self.owner.peak_known_payload_bytes.get().max(
                self.owner
                    .live_known_payload_bytes
                    .get()
                    .max(retained_known_payload_bytes),
            ),
        );
        self.owner
            .live_known_payload_bytes
            .set(retained_known_payload_bytes);
        self.restore_checkpoint = false;
        Ok(())
    }

    pub(super) fn reserve_vec<T>(
        &mut self,
        values: &mut Vec<T>,
        additional: usize,
        exact: bool,
        stage: &'static str,
    ) -> Result<(), PersistentMapRejection> {
        let required = values
            .len()
            .checked_add(additional)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required <= values.capacity() {
            return Ok(());
        }
        let old_capacity = values.capacity();
        let amortized_capacity = old_capacity
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let authorized_capacity = required.max(amortized_capacity).max(4);
        self.owner
            .preflight_growth(old_capacity, authorized_capacity, size_of::<T>())?;
        semantic_reserve_attempt(stage)?;
        if exact {
            values.try_reserve_exact(additional)
        } else {
            values.try_reserve(additional)
        }
        .map_err(|_| PersistentMapRejection::Storage { stage })?;
        self.owner
            .commit_growth(old_capacity, values.capacity(), size_of::<T>())
    }

    pub(super) fn reserve_table<K, V, S>(
        &mut self,
        table: &mut HashMap<K, V, S>,
        additional: usize,
        stage: &'static str,
    ) -> Result<(), PersistentMapRejection>
    where
        K: Eq + Hash,
        S: core::hash::BuildHasher,
    {
        let required = table
            .len()
            .checked_add(additional)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required <= table.capacity() {
            return Ok(());
        }
        let old_capacity = table.capacity();
        let authorized_capacity = required
            .max(4)
            .checked_next_power_of_two()
            .and_then(|capacity| capacity.checked_mul(2))
            .map(|capacity| capacity.max(old_capacity))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.owner
            .preflight_growth(old_capacity, authorized_capacity, size_of::<(K, V)>())?;
        semantic_reserve_attempt(stage)?;
        table
            .try_reserve(additional)
            .map_err(|_| PersistentMapRejection::Storage { stage })?;
        self.owner
            .commit_growth(old_capacity, table.capacity(), size_of::<(K, V)>())
    }

    pub(super) fn reserve_set<K, S>(
        &mut self,
        set: &mut HashSet<K, S>,
        additional: usize,
        stage: &'static str,
    ) -> Result<(), PersistentMapRejection>
    where
        K: Eq + Hash,
        S: core::hash::BuildHasher,
    {
        let required = set
            .len()
            .checked_add(additional)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required <= set.capacity() {
            return Ok(());
        }
        let old_capacity = set.capacity();
        let authorized_capacity = required
            .max(4)
            .checked_next_power_of_two()
            .and_then(|capacity| capacity.checked_mul(2))
            .map(|capacity| capacity.max(old_capacity))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.owner
            .preflight_growth(old_capacity, authorized_capacity, size_of::<K>())?;
        semantic_reserve_attempt(stage)?;
        set.try_reserve(additional)
            .map_err(|_| PersistentMapRejection::Storage { stage })?;
        self.owner
            .commit_growth(old_capacity, set.capacity(), size_of::<K>())
    }
}

impl Drop for SemanticWorkspaceScratchBudget<'_> {
    fn drop(&mut self) {
        if self.restore_checkpoint {
            self.owner
                .live_known_payload_bytes
                .set(self.checkpoint_known_payload_bytes);
        }
    }
}

/// Private preparation envelope for one semantic operation.
///
/// Its generic payload and budget have the same lexical lifetime, so Store
/// preparation and shared-kernel scratch cannot outlive or duplicate the
/// operation's resource authority.
pub(super) struct PreparedSemanticOperation<P> {
    prepared: P,
    budget: SemanticWorkspaceBudget,
}

impl<P> PreparedSemanticOperation<P> {
    fn new(prepared: P) -> Self {
        Self::with_limit(prepared, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
    }

    fn with_limit(prepared: P, configured_known_payload_bytes: usize) -> Self {
        Self {
            prepared,
            budget: SemanticWorkspaceBudget::new(configured_known_payload_bytes),
        }
    }

    #[cfg(test)]
    pub(super) fn try_prepare(
        prepare: impl FnOnce(&SemanticWorkspaceBudget) -> Result<P, PersistentMapRejection>,
    ) -> Result<Self, PersistentMapRejection> {
        Self::try_prepare_with_limit(prepare, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
    }

    pub(super) fn try_prepare_with_limit(
        prepare: impl FnOnce(&SemanticWorkspaceBudget) -> Result<P, PersistentMapRejection>,
        configured_known_payload_bytes: usize,
    ) -> Result<Self, PersistentMapRejection> {
        let budget = SemanticWorkspaceBudget::new(configured_known_payload_bytes);
        let prepared = prepare(&budget)?;
        Ok(Self { prepared, budget })
    }
}

#[cfg(test)]
fn inject_fault(stage: PersistentMapFault) -> Result<(), PersistentMapRejection> {
    ARMED_FAULT.with(|armed| {
        if armed.get() == Some(stage) {
            armed.set(None);
            Err(PersistentMapRejection::FaultInjected(stage))
        } else {
            Ok(())
        }
    })
}

#[cfg(not(test))]
#[inline]
#[cfg(test)]
fn inject_fault(_stage: ()) -> Result<(), PersistentMapRejection> {
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SemanticWork {
    object_visits: u64,
    field_visits: u64,
    mixer_finishes: u64,
    exact_comparisons: u64,
    maximum_object_arity: u64,
    task_peak_len: u64,
    task_capacity: u64,
    digest_peak_len: u64,
    digest_capacity: u64,
    memo_peak_len: u64,
    memo_capacity: u64,
    equality_stack_peak_len: u64,
    equality_stack_capacity: u64,
    equality_seen_peak_len: u64,
    equality_seen_capacity: u64,
    fragment_edge_clone_operations: u64,
    fragment_edge_peak: u64,
    fragment_edge_capacity: u64,
    fragment_edge_index_capacity: u64,
    fragment_owner_schedule_capacity: u64,
    fragment_schedule_count: u64,
    fragment_schedule_known_payload_bytes: u64,
    fragment_schedule_known_allocations: u64,
    nested_store_edge_clone_operations: u64,
    nested_store_edge_peak: u64,
    nested_store_edge_capacity: u64,
    nested_store_index_capacity: u64,
    nested_order_capacity: u64,
    nested_dependency_range_capacity: u64,
    nested_dependency_capacity: u64,
    nested_visit_state_capacity: u64,
    nested_dfs_stack_capacity: u64,
    nested_postorder_capacity: u64,
    nested_entry_checkpoint_capacity: u64,
    nested_order_index_capacity: u64,
    nested_current_order_capacity: u64,
    nested_sort_scratch_capacity: u64,
    scratch_peak_known_payload_bytes: u64,
    hash_table_bucket_layout_unavailable: bool,
    allocator_header_bytes_unavailable: bool,
}

impl SemanticWork {
    fn checked_add(self, other: Self) -> Result<Self, PersistentMapRejection> {
        Ok(Self {
            object_visits: self
                .object_visits
                .checked_add(other.object_visits)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            field_visits: self
                .field_visits
                .checked_add(other.field_visits)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            mixer_finishes: self
                .mixer_finishes
                .checked_add(other.mixer_finishes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            exact_comparisons: self
                .exact_comparisons
                .checked_add(other.exact_comparisons)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            maximum_object_arity: self.maximum_object_arity.max(other.maximum_object_arity),
            task_peak_len: self.task_peak_len.max(other.task_peak_len),
            task_capacity: self.task_capacity.max(other.task_capacity),
            digest_peak_len: self.digest_peak_len.max(other.digest_peak_len),
            digest_capacity: self.digest_capacity.max(other.digest_capacity),
            memo_peak_len: self.memo_peak_len.max(other.memo_peak_len),
            memo_capacity: self.memo_capacity.max(other.memo_capacity),
            equality_stack_peak_len: self
                .equality_stack_peak_len
                .max(other.equality_stack_peak_len),
            equality_stack_capacity: self
                .equality_stack_capacity
                .max(other.equality_stack_capacity),
            equality_seen_peak_len: self
                .equality_seen_peak_len
                .max(other.equality_seen_peak_len),
            equality_seen_capacity: self
                .equality_seen_capacity
                .max(other.equality_seen_capacity),
            fragment_edge_clone_operations: self
                .fragment_edge_clone_operations
                .checked_add(other.fragment_edge_clone_operations)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            fragment_edge_peak: self.fragment_edge_peak.max(other.fragment_edge_peak),
            fragment_edge_capacity: self
                .fragment_edge_capacity
                .max(other.fragment_edge_capacity),
            fragment_edge_index_capacity: self
                .fragment_edge_index_capacity
                .max(other.fragment_edge_index_capacity),
            fragment_owner_schedule_capacity: self
                .fragment_owner_schedule_capacity
                .max(other.fragment_owner_schedule_capacity),
            fragment_schedule_count: self
                .fragment_schedule_count
                .max(other.fragment_schedule_count),
            fragment_schedule_known_payload_bytes: self
                .fragment_schedule_known_payload_bytes
                .max(other.fragment_schedule_known_payload_bytes),
            fragment_schedule_known_allocations: self
                .fragment_schedule_known_allocations
                .max(other.fragment_schedule_known_allocations),
            nested_store_edge_clone_operations: self
                .nested_store_edge_clone_operations
                .checked_add(other.nested_store_edge_clone_operations)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            nested_store_edge_peak: self
                .nested_store_edge_peak
                .max(other.nested_store_edge_peak),
            nested_store_edge_capacity: self
                .nested_store_edge_capacity
                .max(other.nested_store_edge_capacity),
            nested_store_index_capacity: self
                .nested_store_index_capacity
                .max(other.nested_store_index_capacity),
            nested_order_capacity: self.nested_order_capacity.max(other.nested_order_capacity),
            nested_dependency_range_capacity: self
                .nested_dependency_range_capacity
                .max(other.nested_dependency_range_capacity),
            nested_dependency_capacity: self
                .nested_dependency_capacity
                .max(other.nested_dependency_capacity),
            nested_visit_state_capacity: self
                .nested_visit_state_capacity
                .max(other.nested_visit_state_capacity),
            nested_dfs_stack_capacity: self
                .nested_dfs_stack_capacity
                .max(other.nested_dfs_stack_capacity),
            nested_postorder_capacity: self
                .nested_postorder_capacity
                .max(other.nested_postorder_capacity),
            nested_entry_checkpoint_capacity: self
                .nested_entry_checkpoint_capacity
                .max(other.nested_entry_checkpoint_capacity),
            nested_order_index_capacity: self
                .nested_order_index_capacity
                .max(other.nested_order_index_capacity),
            nested_current_order_capacity: self
                .nested_current_order_capacity
                .max(other.nested_current_order_capacity),
            nested_sort_scratch_capacity: self
                .nested_sort_scratch_capacity
                .max(other.nested_sort_scratch_capacity),
            scratch_peak_known_payload_bytes: self
                .scratch_peak_known_payload_bytes
                .max(other.scratch_peak_known_payload_bytes),
            hash_table_bucket_layout_unavailable: self.hash_table_bucket_layout_unavailable
                || other.hash_table_bucket_layout_unavailable,
            allocator_header_bytes_unavailable: self.allocator_header_bytes_unavailable
                || other.allocator_header_bytes_unavailable,
        })
    }
}

fn usize_u64(value: usize) -> Result<u64, PersistentMapRejection> {
    u64::try_from(value).map_err(|_| PersistentMapRejection::CounterOverflow)
}

fn payload_bytes(capacity: usize, element_bytes: usize) -> Result<u64, PersistentMapRejection> {
    usize_u64(
        capacity
            .checked_mul(element_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
    )
}

/// One canonical immediate integer.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CanonicalSmall(i64);

impl CanonicalSmall {
    pub(super) fn new(value: i64) -> Result<Self, PersistentMapRejection> {
        PortableImmediate::small(value)
            .map(|_| Self(value))
            .map_err(|_| PersistentMapRejection::NonCanonicalSmallInteger)
    }

    pub(super) fn value(self) -> i64 {
        self.0
    }
}

/// Borrowed canonical boxed-integer semantics from either selected owner.
///
/// Both arms expose one sign and the same little-endian `u64` limb stream.
/// Construction revalidates the nonempty, high-nonzero, outside-i60 contract
/// before equality or routing can observe the value. This keeps the adapter
/// allocation-free and prevents source representation from entering key
/// identity.
#[derive(Clone, Copy)]
pub(super) enum CanonicalBigInt<'source> {
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "constructed only by test-gated constructors")
    )]
    NumBigInt(&'source NumBigInt),
    Fragment {
        negative: bool,
        limbs: FragmentBigIntLimbs<'source>,
    },
    Borrowed {
        negative: bool,
        limbs: &'source [u64],
    },
}

impl<'source> CanonicalBigInt<'source> {
    #[cfg(test)]
    pub(super) fn new(value: &'source NumBigInt) -> Result<Self, PersistentMapRejection> {
        let negative = match value.sign() {
            NumBigIntSign::Minus => true,
            NumBigIntSign::Plus => false,
            NumBigIntSign::NoSign => {
                return Err(PersistentMapRejection::NonCanonicalBoxedInteger);
            }
        };
        let limb_count = value.iter_u64_digits().len();
        let high = value
            .iter_u64_digits()
            .next_back()
            .filter(|high| *high != 0)
            .ok_or(PersistentMapRejection::NonCanonicalBoxedInteger)?;
        let low = value
            .iter_u64_digits()
            .next()
            .ok_or(PersistentMapRejection::NonCanonicalBoxedInteger)?;
        Self::validate_range(negative, limb_count, low, high)?;
        Ok(Self::NumBigInt(value))
    }

    pub(super) fn from_fragment(
        sign: FragmentBigIntSign,
        limbs: FragmentBigIntLimbs<'source>,
    ) -> Result<Self, PersistentMapRejection> {
        let negative = matches!(sign, FragmentBigIntSign::Negative);
        let limb_count = limbs.len();
        let high = limbs
            .get(limb_count.saturating_sub(1))
            .filter(|high| *high != 0)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let low = limbs
            .get(0)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Self::validate_range(negative, limb_count, low, high)?;
        Ok(Self::Fragment { negative, limbs })
    }

    pub(super) fn from_borrowed(
        negative: bool,
        limbs: &'source [u64],
    ) -> Result<Self, PersistentMapRejection> {
        let high = limbs
            .last()
            .copied()
            .filter(|high| *high != 0)
            .ok_or(PersistentMapRejection::NonCanonicalBoxedInteger)?;
        let low = limbs
            .first()
            .copied()
            .ok_or(PersistentMapRejection::NonCanonicalBoxedInteger)?;
        Self::validate_range(negative, limbs.len(), low, high)?;
        Ok(Self::Borrowed { negative, limbs })
    }

    fn validate_range(
        negative: bool,
        limb_count: usize,
        low: u64,
        high: u64,
    ) -> Result<(), PersistentMapRejection> {
        if limb_count == 0 || high == 0 {
            return Err(PersistentMapRejection::NonCanonicalBoxedInteger);
        }
        let canonical_limit = if negative {
            SMALL_MIN.unsigned_abs()
        } else {
            SMALL_MAX as u64
        };
        if limb_count == 1 && low <= canonical_limit {
            return Err(PersistentMapRejection::NonCanonicalBoxedInteger);
        }
        Ok(())
    }

    pub(super) fn negative(self) -> bool {
        match self {
            Self::NumBigInt(value) => matches!(value.sign(), NumBigIntSign::Minus),
            Self::Fragment { negative, .. } => negative,
            Self::Borrowed { negative, .. } => negative,
        }
    }

    pub(super) fn limb_count(self) -> usize {
        match self {
            Self::NumBigInt(value) => value.iter_u64_digits().len(),
            Self::Fragment { limbs, .. } => limbs.len(),
            Self::Borrowed { limbs, .. } => limbs.len(),
        }
    }

    pub(super) fn limb(self, index: usize) -> Option<u64> {
        match self {
            Self::NumBigInt(value) => value.iter_u64_digits().nth(index),
            Self::Fragment { limbs, .. } => limbs.get(index),
            Self::Borrowed { limbs, .. } => limbs.get(index).copied(),
        }
    }

    fn to_f64(self) -> Option<f64> {
        #[cfg(target_pointer_width = "64")]
        {
            const DIGIT_BASE: f64 = 18_446_744_073_709_551_616.0;

            fn magnitude(digits: impl DoubleEndedIterator<Item = u64>) -> Option<f64> {
                let mut converted = 0.0;
                for digit in digits.rev() {
                    converted *= DIGIT_BASE;
                    converted += digit as f64;
                    if !converted.is_finite() {
                        return None;
                    }
                }
                Some(converted)
            }

            fn indexed_magnitude(
                len: usize,
                mut digit: impl FnMut(usize) -> Option<u64>,
            ) -> Option<f64> {
                let mut converted = 0.0;
                for index in (0..len).rev() {
                    converted *= DIGIT_BASE;
                    converted += digit(index)? as f64;
                    if !converted.is_finite() {
                        return None;
                    }
                }
                Some(converted)
            }

            let converted = match self {
                CanonicalBigInt::NumBigInt(value) => magnitude(value.iter_u64_digits())?,
                CanonicalBigInt::Fragment { limbs, .. } => {
                    indexed_magnitude(limbs.len(), |index| limbs.get(index))?
                }
                CanonicalBigInt::Borrowed { limbs, .. } => magnitude(limbs.iter().copied())?,
            };
            Some(if self.negative() {
                -converted
            } else {
                converted
            })
        }

        #[cfg(target_pointer_width = "32")]
        {
            const DIGIT_BASE: f64 = 4_294_967_296.0;

            fn magnitude(digits: impl DoubleEndedIterator<Item = u32>) -> Option<f64> {
                let mut converted = 0.0;
                for digit in digits.rev() {
                    converted *= DIGIT_BASE;
                    converted += f64::from(digit);
                    if !converted.is_finite() {
                        return None;
                    }
                }
                Some(converted)
            }

            fn indexed_magnitude(
                len: usize,
                mut limb: impl FnMut(usize) -> Option<u64>,
            ) -> Option<f64> {
                let mut converted = 0.0;
                for index in (0..len).rev() {
                    let limb = limb(index)?;
                    for digit in [(limb >> 32) as u32, limb as u32] {
                        converted *= DIGIT_BASE;
                        converted += f64::from(digit);
                        if !converted.is_finite() {
                            return None;
                        }
                    }
                }
                Some(converted)
            }

            let converted = match self {
                CanonicalBigInt::NumBigInt(value) => magnitude(value.iter_u32_digits())?,
                CanonicalBigInt::Fragment { limbs, .. } => {
                    indexed_magnitude(limbs.len(), |index| limbs.get(index))?
                }
                CanonicalBigInt::Borrowed { limbs, .. } => magnitude(
                    limbs
                        .iter()
                        .copied()
                        .flat_map(|limb| [limb as u32, (limb >> 32) as u32]),
                )?,
            };
            return Some(if self.negative() {
                -converted
            } else {
                converted
            });
        }
    }
}

impl PartialEq for CanonicalBigInt<'_> {
    fn eq(&self, other: &Self) -> bool {
        if self.negative() != other.negative() || self.limb_count() != other.limb_count() {
            return false;
        }
        match (*self, *other) {
            (Self::NumBigInt(left), Self::NumBigInt(right)) => left == right,
            (Self::NumBigInt(left), Self::Fragment { limbs: right, .. }) => {
                left.iter_u64_digits().eq(right.iter())
            }
            (Self::Fragment { limbs: left, .. }, Self::NumBigInt(right)) => {
                left.iter().eq(right.iter_u64_digits())
            }
            (Self::Fragment { limbs: left, .. }, Self::Fragment { limbs: right, .. }) => {
                left.iter().eq(right.iter())
            }
            (Self::NumBigInt(left), Self::Borrowed { limbs: right, .. }) => {
                left.iter_u64_digits().eq(right.iter().copied())
            }
            (Self::Borrowed { limbs: left, .. }, Self::NumBigInt(right)) => {
                left.iter().copied().eq(right.iter_u64_digits())
            }
            (Self::Fragment { limbs: left, .. }, Self::Borrowed { limbs: right, .. }) => {
                left.iter().eq(right.iter().copied())
            }
            (Self::Borrowed { limbs: left, .. }, Self::Fragment { limbs: right, .. }) => {
                left.iter().copied().eq(right.iter())
            }
            (Self::Borrowed { limbs: left, .. }, Self::Borrowed { limbs: right, .. }) => {
                left == right
            }
        }
    }
}

impl Eq for CanonicalBigInt<'_> {}

impl Hash for CanonicalBigInt<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.negative().hash(state);
        self.limb_count().hash(state);
        match *self {
            Self::NumBigInt(value) => {
                for limb in value.iter_u64_digits() {
                    limb.hash(state);
                }
            }
            Self::Fragment { limbs, .. } => {
                for limb in limbs.iter() {
                    limb.hash(state);
                }
            }
            Self::Borrowed { limbs, .. } => {
                for limb in limbs {
                    limb.hash(state);
                }
            }
        }
    }
}

/// Raw bits of one finite BEAM float.
///
/// Keeping the bits preserves exact signed-zero identity for equality and the
/// store-private routing hash. Public `phash` and `phash2` are separate cores.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ExactFiniteFloat(pub(super) u64);

impl ExactFiniteFloat {
    #[cfg(test)]
    pub(super) fn new(value: f64) -> Result<Self, PersistentMapRejection> {
        Self::from_bits(value.to_bits())
    }

    pub(super) fn from_bits(bits: u64) -> Result<Self, PersistentMapRejection> {
        if !f64::from_bits(bits).is_finite() {
            return Err(PersistentMapRejection::NonFiniteFloat);
        }
        Ok(Self(bits))
    }
}

/// One same-VM identity leaf after the sealed Fragment validated its shell.
///
/// Store admission separately proves that every root belongs to one exact VM.
/// Keeping only the numeric shell here makes routing stable across that VM's
/// distribution lifecycle and grants no identity, wire, owner, or lease
/// authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SemanticLocalIdentity {
    Ref {
        words: [u32; erly_symbols::REF_MAX_IDS],
        len: u8,
    },
    Port {
        id: u64,
    },
    Pid {
        id: u32,
        serial: u32,
    },
}

impl SemanticLocalIdentity {
    const fn rank(self) -> u8 {
        match self {
            Self::Ref { .. } => 3,
            Self::Port { .. } => 5,
            Self::Pid { .. } => 6,
        }
    }

    pub(super) fn from_validated(payload: ValidatedLocalIdentityPayload) -> Self {
        match payload {
            ValidatedLocalIdentityPayload::Reference { words, len } => Self::Ref { words, len },
            ValidatedLocalIdentityPayload::Port { id } => Self::Port { id },
            ValidatedLocalIdentityPayload::Pid { id, serial } => Self::Pid { id, serial },
        }
    }

    pub(super) fn reference(words: &[u32]) -> Result<Self, PersistentMapRejection> {
        if words.is_empty() || words.len() > erly_symbols::REF_MAX_IDS {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let mut stored = [0; erly_symbols::REF_MAX_IDS];
        stored[..words.len()].copy_from_slice(words);
        Ok(Self::Ref {
            words: stored,
            len: u8::try_from(words.len())
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
        })
    }

    fn normalized_reference_words(&self) -> Option<&[u32]> {
        let Self::Ref { words, len } = self else {
            return None;
        };
        let words = &words[..usize::from(*len)];
        let normalized = words
            .iter()
            .rposition(|word| *word != 0)
            .map_or(0, |index| index + 1);
        Some(&words[..normalized])
    }

    fn compare_same_family(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Ref { .. }, Self::Ref { .. }) => {
                let left = self
                    .normalized_reference_words()
                    .expect("Ref exposes normalized words");
                let right = other
                    .normalized_reference_words()
                    .expect("Ref exposes normalized words");
                left.len()
                    .cmp(&right.len())
                    .then_with(|| left.iter().rev().cmp(right.iter().rev()))
            }
            (Self::Port { id: left }, Self::Port { id: right }) => left.cmp(right),
            (
                Self::Pid {
                    id: left_id,
                    serial: left_serial,
                },
                Self::Pid {
                    id: right_id,
                    serial: right_serial,
                },
            ) => left_serial
                .cmp(right_serial)
                .then_with(|| left_id.cmp(right_id)),
            _ => Ordering::Equal,
        }
    }
}

fn identity_rank(kind: ObjectKind) -> u8 {
    match kind {
        ObjectKind::Ref => 3,
        ObjectKind::Port => 5,
        ObjectKind::Pid => 6,
        _ => unreachable!("ordinary identity kind is closed"),
    }
}

fn compare_node_creation(
    left_node: &erly_symbols::Atom,
    left_creation: u32,
    right_node: &erly_symbols::Atom,
    right_creation: u32,
) -> Ordering {
    left_node
        .cmp(right_node)
        .then_with(|| left_creation.cmp(&right_creation))
}

fn normalized_reference_words(words: &[u32]) -> &[u32] {
    let normalized = words
        .iter()
        .rposition(|word| *word != 0)
        .map_or(0, |index| index + 1);
    &words[..normalized]
}

fn compare_reference_words(left: &[u32], right: &[u32]) -> Ordering {
    let left = normalized_reference_words(left);
    let right = normalized_reference_words(right);
    left.len()
        .cmp(&right.len())
        .then_with(|| left.iter().rev().cmp(right.iter().rev()))
}

fn compare_external_numeric_to_local(
    kind: ObjectKind,
    external: JoinedFragmentExternalIdentityNumericRef<'_>,
    local: &SemanticLocalIdentity,
) -> Ordering {
    match (kind, external, local) {
        (
            ObjectKind::Ref,
            JoinedFragmentExternalIdentityNumericRef::Ref(left),
            SemanticLocalIdentity::Ref { .. },
        ) => compare_reference_words(
            left,
            local
                .normalized_reference_words()
                .expect("Ref exposes normalized words"),
        ),
        (
            ObjectKind::Port,
            JoinedFragmentExternalIdentityNumericRef::Port(left),
            SemanticLocalIdentity::Port { id: right },
        ) => left.cmp(right),
        (
            ObjectKind::Pid,
            JoinedFragmentExternalIdentityNumericRef::Pid {
                id: left_id,
                serial: left_serial,
            },
            SemanticLocalIdentity::Pid {
                id: right_id,
                serial: right_serial,
            },
        ) => left_serial
            .cmp(right_serial)
            .then_with(|| left_id.cmp(right_id)),
        _ => Ordering::Equal,
    }
}

fn compare_external_numeric(
    kind: ObjectKind,
    left: JoinedFragmentExternalIdentityNumericRef<'_>,
    right: JoinedFragmentExternalIdentityNumericRef<'_>,
) -> Ordering {
    match (kind, left, right) {
        (
            ObjectKind::Ref,
            JoinedFragmentExternalIdentityNumericRef::Ref(left),
            JoinedFragmentExternalIdentityNumericRef::Ref(right),
        ) => compare_reference_words(left, right),
        (
            ObjectKind::Port,
            JoinedFragmentExternalIdentityNumericRef::Port(left),
            JoinedFragmentExternalIdentityNumericRef::Port(right),
        ) => left.cmp(&right),
        (
            ObjectKind::Pid,
            JoinedFragmentExternalIdentityNumericRef::Pid {
                id: left_id,
                serial: left_serial,
            },
            JoinedFragmentExternalIdentityNumericRef::Pid {
                id: right_id,
                serial: right_serial,
            },
        ) => left_serial
            .cmp(&right_serial)
            .then_with(|| left_id.cmp(&right_id)),
        _ => Ordering::Equal,
    }
}

fn compare_external_to_local(
    external: &JoinedFragmentExternalIdentitySemantic<'_>,
    local: &SemanticLocalIdentity,
) -> Ordering {
    let rank = identity_rank(external.kind()).cmp(&local.rank());
    if rank != Ordering::Equal {
        return rank;
    }
    external.with_parts(|kind, external_node, external_creation, external_numeric| {
        external.with_local_node_creation(|local_node, local_creation| match kind {
            ObjectKind::Ref | ObjectKind::Port => {
                compare_node_creation(external_node, external_creation, local_node, local_creation)
                    .then_with(|| compare_external_numeric_to_local(kind, external_numeric, local))
            }
            ObjectKind::Pid => compare_external_numeric_to_local(kind, external_numeric, local)
                .then_with(|| {
                    compare_node_creation(
                        external_node,
                        external_creation,
                        local_node,
                        local_creation,
                    )
                }),
            _ => unreachable!("ordinary identity kind is closed"),
        })
    })
}

fn compare_external_to_canonical(
    external: &JoinedFragmentExternalIdentitySemantic<'_>,
    canonical: &SemanticCanonicalIdentity,
) -> Ordering {
    let rank = identity_rank(external.kind()).cmp(&canonical.rank());
    if rank != Ordering::Equal {
        return rank;
    }
    external.with_parts(|kind, node, creation, numeric| {
        let node_order = compare_node_creation(node, creation, &canonical.node, canonical.creation);
        let numeric_order = compare_external_numeric_to_local(kind, numeric, &canonical.value);
        match kind {
            ObjectKind::Ref | ObjectKind::Port => node_order.then(numeric_order),
            ObjectKind::Pid => numeric_order.then(node_order),
            _ => unreachable!("ordinary identity kind is closed"),
        }
    })
}

fn compare_external_identities(
    left: &JoinedFragmentExternalIdentitySemantic<'_>,
    right: &JoinedFragmentExternalIdentitySemantic<'_>,
) -> Ordering {
    let rank = identity_rank(left.kind()).cmp(&identity_rank(right.kind()));
    if rank != Ordering::Equal {
        return rank;
    }
    left.with_parts(|kind, left_node, left_creation, left_numeric| {
        right.with_parts(|right_kind, right_node, right_creation, right_numeric| {
            debug_assert_eq!(kind, right_kind);
            match kind {
                ObjectKind::Ref | ObjectKind::Port => {
                    compare_node_creation(left_node, left_creation, right_node, right_creation)
                        .then_with(|| compare_external_numeric(kind, left_numeric, right_numeric))
                }
                ObjectKind::Pid => compare_external_numeric(kind, left_numeric, right_numeric)
                    .then_with(|| {
                        compare_node_creation(left_node, left_creation, right_node, right_creation)
                    }),
                _ => unreachable!("ordinary identity kind is closed"),
            }
        })
    })
}

pub(super) enum SemanticScalar<'source> {
    Small(CanonicalSmall),
    BigInt(CanonicalBigInt<'source>),
    Float(ExactFiniteFloat),
    Atom(&'source str),
    LocalIdentity(SemanticLocalIdentity),
    ExternalIdentity(JoinedFragmentExternalIdentitySemantic<'source>),
    CanonicalIdentity(SemanticCanonicalIdentity),
    Resource(SemanticResourceIdentity<'source>),
    Binary(SemanticBinary<'source>),
    EmptyTuple,
    Nil,
}

/// Count a copied container shell without following its child edges.
/// Large maps require their original canonical routes instead.
pub(super) fn semantic_container_copy_words(
    header: SemanticObjectHeader<'_>,
) -> Result<Option<u64>, PersistentMapRejection> {
    let words = match header {
        SemanticObjectHeader::Cons => Some(2),
        SemanticObjectHeader::Tuple { arity: 0 } => Some(0),
        SemanticObjectHeader::Tuple { arity } => (arity as u64).checked_add(1),
        SemanticObjectHeader::FunExternal { .. } => Some(2),
        SemanticObjectHeader::FunLocal { env_count, .. } => (env_count as u64).checked_add(2),
        SemanticObjectHeader::NativeRecord { field_count, .. } => {
            // erl_record.h: instance, definition tuple and field-order tuple.
            (field_count as u64)
                .checked_mul(3)
                .and_then(|words| words.checked_add(if field_count == 0 { 8 } else { 9 }))
        }
        SemanticObjectHeader::Map { pair_count, .. } if pair_count <= 32 => (pair_count as u64)
            .checked_mul(2)
            .and_then(|words| words.checked_add(if pair_count == 0 { 3 } else { 4 })),
        SemanticObjectHeader::Map { .. } => return Ok(None),
    };
    words
        .map(Some)
        .ok_or(PersistentMapRejection::CounterOverflow)
}

/// Count the copied BEAM shell of an already-qualified scalar.
/// Repeated edges are handled by the borrowed graph observer, not here.
pub(super) fn semantic_scalar_flat_copy_words(
    scalar: SemanticScalar<'_>,
) -> Result<u64, PersistentMapRejection> {
    let local = |identity: SemanticLocalIdentity, internal: bool| match identity {
        SemanticLocalIdentity::Ref { len, .. } if internal => {
            if len == 5 {
                4
            } else {
                3
            }
        }
        SemanticLocalIdentity::Ref { len, .. } => 4 + u64::from(len) / 2,
        SemanticLocalIdentity::Pid { .. } | SemanticLocalIdentity::Port { .. } => {
            if internal {
                0
            } else {
                4
            }
        }
    };
    Ok(match scalar {
        SemanticScalar::Small(_)
        | SemanticScalar::Atom(_)
        | SemanticScalar::EmptyTuple
        | SemanticScalar::Nil => 0,
        SemanticScalar::BigInt(value) => u64::try_from(value.limb_count())
            .ok()
            .and_then(|words| words.checked_add(1))
            .ok_or(PersistentMapRejection::CounterOverflow)?,
        SemanticScalar::Float(_) => 2,
        SemanticScalar::LocalIdentity(value) => local(value, true),
        SemanticScalar::CanonicalIdentity(value) => local(value.value, value.internal),
        SemanticScalar::ExternalIdentity(value) => value.flat_copy_words(),
        // Legacy resources project as magic-reference shells.
        SemanticScalar::Resource(_) => 3,
        SemanticScalar::Binary(value) => match value {
            SemanticBinary::Fragment(value) => value.flat_copy_words(),
            SemanticBinary::Leased { .. } => 8,
            SemanticBinary::Source { bit_len, .. } | SemanticBinary::Borrowed { bit_len, .. } => {
                2 + bit_len.div_ceil(64)
            }
        },
    })
}

/// One live resident identity plus the current local node incarnation needed
/// to compare it with a detached Store's compact local identity shell.
#[derive(Clone)]
pub(super) struct SemanticCanonicalIdentity {
    pub(super) value: SemanticLocalIdentity,
    node: erly_symbols::Atom,
    creation: u32,
    local_node: erly_symbols::Atom,
    local_creation: u32,
    internal: bool,
}

impl SemanticCanonicalIdentity {
    pub(super) fn reference(
        identity: &crate::Ref,
        local_node: erly_symbols::Atom,
        local_creation: u32,
    ) -> Result<Self, PersistentMapRejection> {
        Ok(Self {
            value: SemanticLocalIdentity::reference(identity.ids())?,
            node: identity.node_atom(),
            creation: identity.creation(),
            local_node,
            local_creation,
            internal: identity.is_internal(),
        })
    }

    pub(super) fn port(
        identity: &crate::Port,
        local_node: erly_symbols::Atom,
        local_creation: u32,
    ) -> Self {
        Self {
            value: SemanticLocalIdentity::Port { id: identity.id() },
            node: identity.node_atom(),
            creation: identity.creation(),
            local_node,
            local_creation,
            internal: identity.is_internal(),
        }
    }

    pub(super) fn pid(
        identity: &crate::Pid,
        local_node: erly_symbols::Atom,
        local_creation: u32,
    ) -> Self {
        Self {
            value: SemanticLocalIdentity::Pid {
                id: identity.id(),
                serial: identity.serial(),
            },
            node: identity.node_atom(),
            creation: identity.creation(),
            local_node,
            local_creation,
            internal: identity.is_internal(),
        }
    }

    fn rank(&self) -> u8 {
        self.value.rank()
    }

    fn compare_numeric(&self, other: &Self) -> Ordering {
        self.value.compare_same_family(&other.value)
    }

    fn compare_local(&self, local: &SemanticLocalIdentity) -> Ordering {
        let rank = self.rank().cmp(&local.rank());
        if rank != Ordering::Equal {
            return rank;
        }
        let node = if self.internal {
            Ordering::Equal
        } else {
            compare_node_creation(
                &self.node,
                self.creation,
                &self.local_node,
                self.local_creation,
            )
        };
        match self.value {
            SemanticLocalIdentity::Pid { .. } => self.value.compare_same_family(local).then(node),
            SemanticLocalIdentity::Ref { .. } | SemanticLocalIdentity::Port { .. } => {
                node.then_with(|| self.value.compare_same_family(local))
            }
        }
    }

    fn compare_same_family(&self, other: &Self) -> Ordering {
        let rank = self.rank().cmp(&other.rank());
        if rank != Ordering::Equal {
            return rank;
        }
        let node = compare_node_creation(&self.node, self.creation, &other.node, other.creation);
        match self.value {
            SemanticLocalIdentity::Pid { .. } => self.compare_numeric(other).then(node),
            SemanticLocalIdentity::Ref { .. } | SemanticLocalIdentity::Port { .. } => {
                node.then_with(|| self.compare_numeric(other))
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum SemanticBinary<'source> {
    Fragment(JoinedFragmentBinarySemanticView<'source>),
    Source {
        source: &'source dyn SemanticBinarySource,
        token: u64,
        bit_len: u64,
    },
    Leased {
        data: &'source [u8],
        bit_start: u64,
        bit_len: u64,
    },
    Borrowed {
        data: &'source [u8],
        bit_start: u64,
        bit_len: u64,
    },
}

pub(super) trait SemanticBinarySource {
    fn chunk_bits(&self, token: u64, start: u64) -> Option<(u64, u8)>;
}

impl SemanticBinary<'_> {
    pub(super) fn bit_len(self) -> u64 {
        match self {
            Self::Fragment(view) => view.bit_len(),
            Self::Source { bit_len, .. } => bit_len,
            Self::Borrowed { bit_len, .. } | Self::Leased { bit_len, .. } => bit_len,
        }
    }

    pub(super) fn chunk_bits(self, start: u64) -> Option<(u64, u8)> {
        match self {
            Self::Fragment(view) => view.chunk_bits(start),
            Self::Source { source, token, .. } => source.chunk_bits(token, start),
            Self::Borrowed {
                data,
                bit_start,
                bit_len,
            }
            | Self::Leased {
                data,
                bit_start,
                bit_len,
            } => {
                if start >= bit_len {
                    return None;
                }
                let width = u8::try_from((bit_len - start).min(64)).ok()?;
                if width == 64 {
                    let absolute = bit_start.checked_add(start)?;
                    let byte_start = usize::try_from(absolute / 8).ok()?;
                    let packed: [u8; 8] = data
                        .get(byte_start..byte_start.checked_add(8)?)?
                        .try_into()
                        .ok()?;
                    let mut chunk = u64::from_be_bytes(packed);
                    let shift = absolute % 8;
                    if shift != 0 {
                        let next = u64::from(*data.get(byte_start.checked_add(8)?)?);
                        chunk = (chunk << shift) | (next >> (8 - shift));
                    }
                    return Some((chunk, width));
                }
                let mut chunk = 0_u64;
                for offset in 0..u64::from(width) {
                    let absolute = bit_start.checked_add(start)?.checked_add(offset)?;
                    let byte = *data.get(usize::try_from(absolute / 8).ok()?)?;
                    let bit = u64::from((byte >> (7 - (absolute % 8))) & 1);
                    chunk |= bit << (63 - offset);
                }
                Some((chunk, width))
            }
        }
    }
}

/// Copy one qualified semantic binary into exact MSB-first host bytes.
///
/// Binary construction uses this only before an irreversible writable append.
/// The allocation is therefore retryable, while the resulting typed bytes can
/// survive the later stopped transaction without retaining a storage borrow.
pub(super) fn copy_semantic_binary(
    binary: SemanticBinary<'_>,
) -> Result<(Vec<u8>, u64), PersistentMapRejection> {
    let bit_len = binary.bit_len();
    let byte_len =
        usize::try_from(bit_len.div_ceil(8)).map_err(|_| PersistentMapRejection::Storage {
            stage: "binary-construction semantic extent",
        })?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "binary-construction semantic bytes",
        })?;
    bytes.resize(byte_len, 0);
    let mut start = 0_u64;
    while start < bit_len {
        let (chunk, width) = binary
            .chunk_bits(start)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let byte_bits = if start.is_multiple_of(8) {
            let byte_len = usize::from(width) / 8;
            let first = usize::try_from(start / 8)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let end = first
                .checked_add(byte_len)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            bytes
                .get_mut(first..end)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .copy_from_slice(&chunk.to_be_bytes()[..byte_len]);
            (byte_len * 8) as u64
        } else {
            0
        };
        for offset in byte_bits..u64::from(width) {
            let absolute = start
                .checked_add(offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let index = usize::try_from(absolute / 8)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let shift = 7 - (absolute % 8);
            let bit = ((chunk >> (63 - offset)) & 1) as u8;
            bytes[index] |= bit << shift;
        }
        start = start
            .checked_add(u64::from(width))
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    }
    Ok((bytes, bit_len))
}

fn compare_binary_bits(left: SemanticBinary<'_>, right: SemanticBinary<'_>) -> Ordering {
    let shared = left.bit_len().min(right.bit_len());
    let mut start = 0_u64;
    while start < shared {
        let (left_chunk, left_width) = left
            .chunk_bits(start)
            .expect("validated binary view covers its significant extent");
        let (right_chunk, right_width) = right
            .chunk_bits(start)
            .expect("validated binary view covers its significant extent");
        let width = left_width
            .min(right_width)
            .min(u8::try_from(shared - start).unwrap_or(64));
        let mask = u64::MAX << (64 - u32::from(width));
        let order = (left_chunk & mask).cmp(&(right_chunk & mask));
        if order != Ordering::Equal {
            return order;
        }
        start += u64::from(width);
    }
    left.bit_len().cmp(&right.bit_len())
}

#[derive(Clone, Copy)]
pub(super) enum SemanticResourceIdentity<'source> {
    Fragment(JoinedFragmentResourceIdentity<'source>),
    Borrowed(&'source ResourceRef),
}

impl SemanticResourceIdentity<'_> {
    fn clone_resource(self) -> ResourceRef {
        match self {
            Self::Fragment(resource) => resource.clone_resource(),
            Self::Borrowed(resource) => resource.clone(),
        }
    }

    fn ptr_eq(self, other: Self) -> bool {
        match (self, other) {
            (Self::Fragment(left), Self::Fragment(right)) => left.ptr_eq(right),
            (Self::Fragment(left), Self::Borrowed(right)) => left.ptr_eq_resource(right),
            (Self::Borrowed(left), Self::Fragment(right)) => right.ptr_eq_resource(left),
            (Self::Borrowed(left), Self::Borrowed(right)) => left.ptr_eq(right),
        }
    }

    pub(super) fn address(self) -> usize {
        match self {
            Self::Fragment(resource) => resource.address(),
            Self::Borrowed(resource) => resource.as_ptr().addr(),
        }
    }
}

trait FragmentSemanticOwner {
    fn fragment_identity(&self) -> UniqueFragmentIdentity;

    fn fragment_backing(&self) -> Result<&FragmentBackingV1, PersistentMapRejection>;

    fn semantic_resource_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, PersistentMapRejection>;

    fn semantic_binary_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, PersistentMapRejection>;

    fn semantic_local_magic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<ValidatedLocalIdentityPayload, PersistentMapRejection>;

    fn semantic_external_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, PersistentMapRejection>;

    fn is_opaque_persistent_map(
        &self,
        _resolved: ResolvedFragmentRoot,
    ) -> Result<bool, PersistentMapRejection> {
        Ok(false)
    }

    fn clone_opaque_persistent_map(
        &self,
        _resolved: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, PersistentMapRejection> {
        Ok(None)
    }

    fn uses_loader_flat_map_order(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, PersistentMapRejection> {
        Ok(resolved.shape() == FragmentObjectShape::FlatMap)
    }
}

impl FragmentSemanticOwner for PersistentFragmentSemanticEdge {
    fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.identity()
    }

    fn fragment_backing(&self) -> Result<&FragmentBackingV1, PersistentMapRejection> {
        self.semantic_backing()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_resource_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, PersistentMapRejection> {
        self.joined_resource_identity(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_binary_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, PersistentMapRejection> {
        self.joined_binary_semantic_view(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_local_magic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<ValidatedLocalIdentityPayload, PersistentMapRejection> {
        self.joined_local_magic_identity(resolved)
            .map(|identity| identity.into_payload())
            .map_err(|rejection| match rejection {
                JoinedFragmentLocalMagicIdentityRejection::ExternalIdentityProvenance => {
                    PersistentMapRejection::ExternalIdentityProvenance
                }
                JoinedFragmentLocalMagicIdentityRejection::Manifest(_)
                | JoinedFragmentLocalMagicIdentityRejection::ForeignVm => {
                    PersistentMapRejection::InvalidFragmentProjection
                }
            })
    }

    fn semantic_external_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, PersistentMapRejection> {
        self.joined_external_identity_semantic(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn is_opaque_persistent_map(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, PersistentMapRejection> {
        if resolved.shape() != FragmentObjectShape::HamtMap {
            return Ok(false);
        }
        self.has_joined_persistent_map_for_semantic_operation(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn clone_opaque_persistent_map(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, PersistentMapRejection> {
        if resolved.shape() != FragmentObjectShape::HamtMap {
            return Ok(None);
        }
        self.clone_joined_persistent_map_for_semantic_operation(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn uses_loader_flat_map_order(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, PersistentMapRejection> {
        Ok(match self.module_literal_map_lineage() {
            Ok(Some(lineage)) => matches!(
                lineage.representation(resolved),
                Some(ModuleLiteralMapRepresentation::Flat { .. })
            ),
            Ok(None) => resolved.shape() == FragmentObjectShape::FlatMap,
            Err(_) => return Err(PersistentMapRejection::InvalidFragmentProjection),
        })
    }
}

impl FragmentSemanticOwner for FragmentHeapCopySource {
    fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.fragment_identity()
    }

    fn fragment_backing(&self) -> Result<&FragmentBackingV1, PersistentMapRejection> {
        Ok(self.storage())
    }

    fn semantic_resource_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, PersistentMapRejection> {
        self.joined_resource_identity(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_binary_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, PersistentMapRejection> {
        self.joined_binary_semantic_view(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_local_magic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<ValidatedLocalIdentityPayload, PersistentMapRejection> {
        self.joined_local_magic_identity(resolved)
            .map(|identity| identity.into_payload())
            .map_err(|rejection| match rejection {
                JoinedFragmentLocalMagicIdentityRejection::ExternalIdentityProvenance => {
                    PersistentMapRejection::ExternalIdentityProvenance
                }
                JoinedFragmentLocalMagicIdentityRejection::Manifest(_)
                | JoinedFragmentLocalMagicIdentityRejection::ForeignVm => {
                    PersistentMapRejection::InvalidFragmentProjection
                }
            })
    }

    fn semantic_external_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, PersistentMapRejection> {
        self.joined_external_identity_semantic_for_store(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn clone_opaque_persistent_map(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, PersistentMapRejection> {
        self.clone_persistent_map_for_b5(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn is_opaque_persistent_map(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, PersistentMapRejection> {
        self.has_joined_persistent_map(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }
}

impl FragmentSemanticOwner for LocalFragmentBuilding {
    fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.module_literal_identity()
    }

    fn fragment_backing(&self) -> Result<&FragmentBackingV1, PersistentMapRejection> {
        Ok(self.module_literal_storage())
    }

    fn semantic_resource_identity(
        &self,
        _resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_binary_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, PersistentMapRejection> {
        self.module_literal_joined_binary_semantic_view(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_local_magic(
        &self,
        _resolved: ResolvedFragmentRoot,
    ) -> Result<ValidatedLocalIdentityPayload, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn semantic_external_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, PersistentMapRejection> {
        self.module_literal_joined_external_identity_semantic(resolved)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }
}

fn semantic_fragment_identity<'owner>(
    owner: &'owner impl FragmentSemanticOwner,
    resolved: ResolvedFragmentRoot,
) -> Result<SemanticScalar<'owner>, PersistentMapRejection> {
    if let Some(identity) = owner.semantic_external_identity(resolved)? {
        return Ok(SemanticScalar::ExternalIdentity(identity));
    }
    Ok(SemanticScalar::LocalIdentity(
        SemanticLocalIdentity::from_validated(
            owner.fragment_backing()?.identity_projection(resolved)?,
        ),
    ))
}

pub(super) enum SemanticValue<'source, Object> {
    Scalar(SemanticScalar<'source>),
    Object(Object),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct SemanticFragmentOwnerLocus(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SemanticMapLocation {
    Store(usize),
    Fragment {
        owner: SemanticFragmentOwnerLocus,
        map: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PreparedSemanticObject {
    Fragment {
        owner: SemanticFragmentOwnerLocus,
        object: ResolvedFragmentRoot,
    },
    Map(SemanticMapLocation),
}

#[derive(Clone, Copy)]
pub(super) enum SemanticObjectHeader<'source> {
    FunLocal {
        module: &'source str,
        index: u32,
        old_uniq: u32,
        arity: u32,
        env_count: usize,
    },
    FunExternal {
        module: &'source str,
        function: &'source str,
        arity: u32,
    },
    Tuple {
        arity: usize,
    },
    /// Metadata compares and hashes inline. Only the values are graph children.
    NativeRecord {
        module: &'source str,
        name: &'source str,
        is_exported: bool,
        field_count: usize,
    },
    Cons,
    Map {
        pair_count: usize,
        field_count: usize,
    },
}

impl SemanticObjectHeader<'_> {
    pub(super) const fn value_count(self) -> usize {
        match self {
            Self::FunLocal { env_count, .. } => env_count,
            Self::FunExternal { .. } => 0,
            Self::Tuple { arity } => arity,
            Self::NativeRecord { field_count, .. } => field_count,
            Self::Cons => 2,
            Self::Map { field_count, .. } => field_count,
        }
    }

    pub(super) const fn rank(self) -> u8 {
        match self {
            Self::FunLocal { .. } | Self::FunExternal { .. } => 4,
            Self::Tuple { .. } => 7,
            Self::NativeRecord { .. } => 8,
            Self::Map { .. } => 9,
            Self::Cons => 11,
        }
    }
}

fn fragment_fun_semantic_header(
    backing: &FragmentBackingV1,
    object: ResolvedFragmentRoot,
) -> Result<SemanticObjectHeader<'static>, PersistentMapRejection> {
    let fun = backing.fun_projection(object)?;
    let module = atom_registry::resolve(fun.module.index())
        .ok_or(PersistentMapRejection::UnknownCanonicalAtom {
            index: fun.module.index(),
        })?
        .name();
    match fun.carrier.kind() {
        FunKind::Local => Ok(SemanticObjectHeader::FunLocal {
            module,
            index: fun.index,
            old_uniq: fun.old_uniq,
            arity: fun.arity,
            env_count: fun.env.len(),
        }),
        FunKind::External => {
            let function = atom_registry::resolve(fun.function.index())
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom {
                    index: fun.function.index(),
                })?
                .name();
            Ok(SemanticObjectHeader::FunExternal {
                module,
                function,
                arity: fun.arity,
            })
        }
    }
}

/// One private typed source for exact admitted-universe map-key semantics.
///
/// Store nodes never retain this interface. Adapters project one borrowed
/// root into typed scalars and immutable tuple, record, or cons objects. Boxed
/// numeric roots and descendants become scalars before entering the object
/// walk. Production storage uses the reusable fallible workspace below.
/// Test-only adapters feed the same typed projection into an independent
/// oracle so storage layout cannot silently broaden this closed universe.
pub(super) trait ExactMapKeySemanticSource {
    type Object: Copy + Eq + Hash;

    fn semantic_workspace_budget(&self) -> Option<&SemanticWorkspaceBudget> {
        None
    }

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection>;

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection>;

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection>;

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection>;

    /// Inspect the next byte of a possible string without requiring an
    /// unrelated object head to be admitted as a semantic child. The full
    /// field is visited later if the list is not a byte string.
    fn object_field_small_byte(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<u8>, PersistentMapRejection> {
        Ok(match self.object_field_value(object, index)? {
            SemanticValue::Scalar(SemanticScalar::Small(small))
                if (0..=255).contains(&small.value()) =>
            {
                Some(small.value() as u8)
            }
            _ => None,
        })
    }

    /// Visit the map's physical entries without building an indexed pair
    /// cache. The callback returns `true` to continue and `false` to stop;
    /// this method returns whether the complete map was visited. Resident
    /// HAMT sources override this with their typed pair cursor.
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

    /// Borrow an original Store HAMT when this source has one for the map.
    /// Other source adapters retain their existing flat semantic projection.
    fn map_hash_node(
        &self,
        _object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        Ok(None)
    }

    /// Borrow the actual typed Hamt route behind a resident large map.
    /// Unlike `map_hash_node`, this token is source-qualified but owns no
    /// Store entries and is valid only during the current immutable read.
    fn resident_map_hash_node(
        &self,
        _object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        Ok(None)
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        _node: ResidentMapHashNode<Self::Object>,
        _index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn resident_map_hash_child_kind(
        &self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChildKind<Self::Object>, PersistentMapRejection> {
        Ok(match self.resident_map_hash_child(node, index)? {
            ResidentMapHashChild::Node(child) => ResidentMapHashChildKind::Node(child),
            ResidentMapHashChild::Entry { .. } => ResidentMapHashChildKind::Entry,
        })
    }

    /// Classify an entry prefix before its deferred value task is admitted.
    /// Rooted sources inspect the underlying child without requiring a
    /// compound child's canonical role at this earlier source position.
    fn resident_map_hash_entry_immediate_word(
        &self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<Option<u64>, PersistentMapRejection> {
        let ResidentMapHashChild::Entry { key, value } =
            self.resident_map_hash_child(node, index)?
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let selected = match role {
            OtpHashEntryRole::Key => &key,
            OtpHashEntryRole::Value => &value,
        };
        if is_immediate_value(selected) {
            Ok(Some(otp_immediate_value_word(selected)?))
        } else {
            Ok(None)
        }
    }

    fn map_hash_entry_value<'borrow>(
        &'borrow self,
        _root: &'borrow PersistentRoot,
    ) -> Result<SemanticValue<'borrow, Self::Object>, PersistentMapRejection> {
        Err(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let root = self
            .map_hash_node(map)?
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let node = path.resolve(root)?;
        let Some(crate::otp_hamt::OtpHamtHashChild::Entry(entry)) = node.child(index) else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.map_hash_entry_value(match role {
            OtpHashEntryRole::Key => entry.key(),
            OtpHashEntryRole::Value => entry.value(),
        })
    }

    fn object_field_magic_resource(
        &self,
        _object: Self::Object,
        _index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        Ok(None)
    }
}

/// A synchronous source-qualified position in one resident Hamt. The path is
/// rederived from the original public map object at every child read; it never
/// retains private words or a process coordinate across a yielding operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResidentMapHashNode<Object> {
    object: Object,
    path: [u8; 16],
    depth: u8,
    tag: OtpHamtHashNodeTag,
    child_count: usize,
}

impl<Object: Copy> ResidentMapHashNode<Object> {
    pub(super) const fn new(
        object: Object,
        path: [u8; 16],
        depth: u8,
        tag: OtpHamtHashNodeTag,
        child_count: usize,
    ) -> Self {
        Self {
            object,
            path,
            depth,
            tag,
            child_count,
        }
    }

    pub(super) const fn object(self) -> Object {
        self.object
    }

    pub(super) const fn path(self) -> [u8; 16] {
        self.path
    }

    pub(super) const fn depth(self) -> u8 {
        self.depth
    }

    pub(super) const fn tag(self) -> OtpHamtHashNodeTag {
        self.tag
    }

    pub(super) const fn child_count(self) -> usize {
        self.child_count
    }

    pub(super) fn map_object<Other: Copy>(
        self,
        map: impl FnOnce(Object) -> Other,
    ) -> ResidentMapHashNode<Other> {
        ResidentMapHashNode {
            object: map(self.object),
            path: self.path,
            depth: self.depth,
            tag: self.tag,
            child_count: self.child_count,
        }
    }
}

pub(super) enum ResidentMapHashChild<'source, Object> {
    Node(ResidentMapHashNode<Object>),
    Entry {
        key: SemanticValue<'source, Object>,
        value: SemanticValue<'source, Object>,
    },
}

/// A HAMT edge shape inspected before a deferred entry value needs its
/// source role. This carries no child value across a lexical yield.
pub(super) enum ResidentMapHashChildKind<Object> {
    Node(ResidentMapHashNode<Object>),
    Entry,
}

/// One checked raw Fragment HAMT edge. Each semantic owner decodes the leaf
/// words through its own source so this projection grants no identity or root.
pub(in crate::execution_word) enum FragmentHashChild<Object> {
    Node(ResidentMapHashNode<Object>),
    Entry {
        key: FragmentStorageWord,
        value: FragmentStorageWord,
    },
}

pub(in crate::execution_word) fn fragment_hash_node<Object: Copy>(
    object: Object,
    backing: &FragmentBackingV1,
    current: ResolvedFragmentRoot,
    path: [u8; 16],
    depth: u8,
) -> Result<ResidentMapHashNode<Object>, PersistentMapRejection> {
    let projection = backing
        .structural_hamt_node(current)
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
    let tag = match projection.kind {
        FragmentStructuralHamtNodeKind::Head { bitmap, map_size } if depth == 0 => {
            if bitmap == u16::MAX {
                OtpHamtHashNodeTag::HeadArray16 { size: map_size }
            } else {
                OtpHamtHashNodeTag::HeadBitmap { size: map_size }
            }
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

pub(in crate::execution_word) fn fragment_hash_child<Object: Copy>(
    backing: &FragmentBackingV1,
    root: ResolvedFragmentRoot,
    node: ResidentMapHashNode<Object>,
    index: usize,
) -> Result<FragmentHashChild<Object>, PersistentMapRejection> {
    let depth = usize::from(node.depth());
    if depth > 16 || index >= node.child_count() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut current = root;
    for &ordinal in &node.path()[..depth] {
        current = backing
            .structural_hamt_child(current, usize::from(ordinal))
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    }
    let checked = fragment_hash_node(node.object(), backing, current, node.path(), node.depth())?;
    if checked.tag() != node.tag() || checked.child_count() != node.child_count() {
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
        return Ok(FragmentHashChild::Entry {
            key: *key,
            value: *value,
        });
    }
    let child_depth = depth
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    if child_depth > 16 {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut path = node.path();
    path[depth] = u8::try_from(index).map_err(|_| PersistentMapRejection::CounterOverflow)?;
    Ok(FragmentHashChild::Node(fragment_hash_node(
        node.object(),
        backing,
        child,
        path,
        u8::try_from(child_depth).map_err(|_| PersistentMapRejection::CounterOverflow)?,
    )?))
}

impl<Source> ExactMapKeySemanticSource for &Source
where
    Source: ExactMapKeySemanticSource,
{
    type Object = Source::Object;

    fn semantic_workspace_budget(&self) -> Option<&SemanticWorkspaceBudget> {
        Source::semantic_workspace_budget(self)
    }

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Source::root_value(self)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        Source::object_header(self, object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        Source::native_record_field_name(self, object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Source::object_field_value(self, object, index)
    }

    fn object_field_small_byte(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<u8>, PersistentMapRejection> {
        Source::object_field_small_byte(self, object, index)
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
        Source::visit_map_pairs(*self, object, pair_count, visit)
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        Source::map_hash_node(self, object)
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Source::map_hash_entry_at(self, map, path, index, role)
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        Source::resident_map_hash_node(self, object)
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        Source::resident_map_hash_child(self, node, index)
    }

    fn resident_map_hash_child_kind(
        &self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChildKind<Self::Object>, PersistentMapRejection> {
        Source::resident_map_hash_child_kind(self, node, index)
    }

    fn map_hash_entry_value<'borrow>(
        &'borrow self,
        root: &'borrow PersistentRoot,
    ) -> Result<SemanticValue<'borrow, Self::Object>, PersistentMapRejection> {
        Source::map_hash_entry_value(self, root)
    }

    fn object_field_magic_resource(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        Source::object_field_magic_resource(self, object, index)
    }
}

fn immediate_value<Object>(immediate: &PortableImmediate) -> SemanticValue<'_, Object> {
    if let Some(value) = immediate.as_small() {
        SemanticValue::Scalar(SemanticScalar::Small(
            CanonicalSmall::new(value).expect("PortableImmediate small is canonical i60"),
        ))
    } else if let Some(atom) = immediate.as_atom() {
        SemanticValue::Scalar(SemanticScalar::Atom(atom.as_str()))
    } else if immediate.is_empty_tuple() {
        SemanticValue::Scalar(SemanticScalar::EmptyTuple)
    } else {
        debug_assert!(immediate.is_nil());
        SemanticValue::Scalar(SemanticScalar::Nil)
    }
}

enum PersistentSemanticProjection<'root> {
    Inline(&'root PortableImmediate),
    Fragment {
        backing: &'root FragmentBackingV1,
        root: ResolvedFragmentRoot,
    },
}

struct PersistentRootSemanticSource<'root> {
    owner: Option<&'root PersistentRoot>,
    projection: PersistentSemanticProjection<'root>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CanonicalFragmentMapOrder {
    order_start: usize,
    pair_count: usize,
    field_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CanonicalFragmentMapScheduleReport {
    semantic_work: SemanticWork,
    schedule_inline_bytes: usize,
    builder_control_inline_bytes: usize,
    map_count: usize,
    pair_count: usize,
    retained_map_locus_bytes: u64,
    retained_order_range_bytes: u64,
    retained_pair_index_bytes: u64,
    retained_postorder_bytes: u64,
    retained_map_index_entry_capacity: usize,
    retained_map_index_entry_payload_bytes: u64,
    retained_known_payload_bytes: u64,
    retained_known_allocations: u64,
    builder_map_capacity: usize,
    builder_order_capacity: usize,
    builder_pair_index_capacity: usize,
    transient_discovery_visit_capacity: usize,
    transient_discovery_stack_capacity: usize,
    transient_postorder_capacity: usize,
    transient_compare_task_capacity: usize,
    transient_compare_seen_capacity: usize,
    transient_current_order_capacity: usize,
    transient_map_key_capacity: usize,
    transient_sort_scratch_capacity: usize,
    transient_validation_task_capacity: usize,
    transient_validation_digest_capacity: usize,
    transient_validation_memo_capacity: usize,
    transient_validation_seen_capacity: usize,
    transient_known_payload_bytes: u64,
    /// Upper bound when route construction runs; earlier schedule phases use
    /// observed capacities, while the route builder sums growth without frees.
    simultaneous_peak_known_payload_bytes: u64,
    hash_table_bucket_bytes: Option<u64>,
    allocator_header_bytes: Option<u64>,
    rss_bytes: Option<u64>,
}

/// One consumer-validated semantic schedule for every reachable Fragment map
/// in one exact backing. The plan owns object loci, pair indices, and the
/// unpublished output routes for oversized Flat maps. It retains no Fragment,
/// manifest, Store, lease, or source payload owner.
pub(super) struct CanonicalFragmentMapSchedule {
    identity: UniqueFragmentIdentity,
    maps: ScheduleBox<ResolvedFragmentRoot>,
    map_indices: ScheduleTable<ResolvedFragmentRoot, usize>,
    orders: ScheduleBox<CanonicalFragmentMapOrder>,
    pair_indices: ScheduleBox<usize>,
    /// OTP Flat-map order for physical import and nested loader comparisons.
    ///
    /// Ordinary map comparison, hashing, and enumeration continue to use
    /// `pair_indices`. Physical Flat descriptor copies use this sibling order,
    /// as do the virtual arrays observed by `beam_load_map_key_sort` fallback.
    loader_pair_indices: ScheduleBox<usize>,
    postorder: ScheduleBox<usize>,
    /// Actual unpublished HAMT routes for oversized raw Flat maps. The copy
    /// and module-literal writers consume these same immutable layouts.
    route_layouts: Vec<Option<Arc<PreparedFragmentMapRoute>>>,
    report: CanonicalFragmentMapScheduleReport,
}

struct PreparedFragmentMapRoute {
    pair_hashes: Vec<u64>,
    layout: Arc<HamtRouteLayout>,
}

fn route_node_payload(node: &HamtRouteNode) -> Result<(u64, u64), PersistentMapRejection> {
    let (bytes, allocations) = match node {
        HamtRouteNode::Leaf { .. } => return Ok((0, 0)),
        HamtRouteNode::Bitmap { children, .. } => {
            let mut bytes = payload_bytes(children.capacity(), size_of::<HamtRouteNode>())?;
            let mut allocations = u64::from(children.capacity() != 0);
            for child in children {
                let (child_bytes, child_allocations) = route_node_payload(child)?;
                bytes = bytes
                    .checked_add(child_bytes)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                allocations = allocations
                    .checked_add(child_allocations)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
            (bytes, allocations)
        }
        HamtRouteNode::Collision { pairs, .. } => (
            payload_bytes(pairs.capacity(), size_of::<HamtRouteLeaf>())?,
            u64::from(pairs.capacity() != 0),
        ),
    };
    Ok((bytes, allocations))
}

fn route_layout_payload(layout: &HamtRouteLayout) -> Result<(u64, u64), PersistentMapRejection> {
    let mut bytes = usize_u64(size_of::<HamtRouteLayout>())?
        .checked_add(payload_bytes(
            layout.children.capacity(),
            size_of::<HamtRouteNode>(),
        )?)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    bytes = bytes
        .checked_add(payload_bytes(
            layout.starts.capacity(),
            size_of::<HamtRouteStart>(),
        )?)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let mut allocations = 1_u64
        .checked_add(u64::from(layout.children.capacity() != 0))
        .and_then(|count| count.checked_add(u64::from(layout.starts.capacity() != 0)))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    for child in &layout.children {
        let (child_bytes, child_allocations) = route_node_payload(child)?;
        bytes = bytes
            .checked_add(child_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        allocations = allocations
            .checked_add(child_allocations)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    Ok((bytes, allocations))
}

/// Census only allocations created for one newly built Store. Its Fragment
/// keys and values keep their original owners, so their backing payload is
/// outside this charge. Bulk construction gives this map unique HAMT nodes.
fn prepared_hamt_store_payload(
    map: &OtpHamtMap<PersistentRoot, PersistentRoot>,
) -> Result<usize, PersistentMapRejection> {
    let mut bytes = size_of::<PersistentMapStore>();
    for event in map.physical_events() {
        let additional = match event {
            OtpHamtPhysicalEvent::HeadBitmapStart {
                node_bytes,
                child_bytes,
                ..
            }
            | OtpHamtPhysicalEvent::HeadArray16Start {
                node_bytes,
                child_bytes,
                ..
            }
            | OtpHamtPhysicalEvent::BitmapStart {
                node_bytes,
                child_bytes,
                ..
            }
            | OtpHamtPhysicalEvent::CollisionSequenceBranchStart {
                node_bytes,
                child_bytes,
                ..
            } => node_bytes
                .checked_add(child_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            OtpHamtPhysicalEvent::CollisionStart { node_bytes, .. } => node_bytes,
            OtpHamtPhysicalEvent::CollisionSequenceLeafStart {
                node_bytes,
                entry_bytes,
                ..
            } => node_bytes
                .checked_add(entry_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            OtpHamtPhysicalEvent::Entry(_) => {
                size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>()
            }
            OtpHamtPhysicalEvent::Empty
            | OtpHamtPhysicalEvent::HeadEnd
            | OtpHamtPhysicalEvent::BitmapEnd
            | OtpHamtPhysicalEvent::CollisionEnd
            | OtpHamtPhysicalEvent::CollisionSequenceEnd => 0,
        };
        bytes = bytes
            .checked_add(additional)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    Ok(bytes)
}

/// Canonical pair routing prepared from one sealed module-literal Flat map.
/// Pair ordinals name the physical key/value positions in that scratch map.
pub(super) struct ModuleLiteralFragmentMapBuildPlan {
    pub(super) pair_hashes: Vec<u64>,
    pub(super) semantic_order: Vec<usize>,
    pub(super) loader_order: Vec<usize>,
    pub(super) hamt: Option<Arc<HamtRouteLayout>>,
}

#[derive(Clone, Copy)]
pub(super) enum ModuleLiteralMapRepresentation {
    Flat {
        order_start: usize,
        pair_count: usize,
    },
    Hamt {
        state_index: usize,
        pair_count: usize,
    },
}

#[derive(Clone, Copy)]
struct ModuleLiteralMapLineageEntry {
    locus: ResolvedFragmentRoot,
    representation: ModuleLiteralMapRepresentation,
}

#[derive(Clone, Copy)]
struct ModuleLiteralInternalRootEntry {
    locus: ResolvedFragmentRoot,
    ordinal: NonZeroU32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ModuleLiteralMapLineageReport {
    public_root_count: usize,
    internal_root_count: usize,
    map_count: usize,
    flat_pair_count: usize,
    hamt_map_count: usize,
    retained_requested_bytes: u64,
    retained_requested_allocations: u64,
    compaction_peak_known_payload_bytes: u64,
    planner_retained_known_payload_bytes: u64,
    hash_table_bucket_bytes: Option<u64>,
    allocator_header_bytes: Option<u64>,
    rss_bytes: Option<u64>,
}

#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "evidence fields are read by tests; production consumers read only the outcome"
    )
)]
pub(super) struct ModuleLiteralMapLineage {
    identity: UniqueFragmentIdentity,
    declared_root_count: usize,
    public_root_count: usize,
    maps: Box<[ModuleLiteralMapLineageEntry]>,
    // Semantic pair ordinal to the physical pair position in the sealed
    // module-literal FlatMap. Values and the separate keys tuple use loader
    // order physically, so semantic readers compose the two build schedules
    // once here instead of retaining both permutations.
    flat_pair_indices: Box<[usize]>,
    large_map_indices: Box<[usize]>,
    large_postorder: Box<[usize]>,
    internal_roots: Box<[ModuleLiteralInternalRootEntry]>,
    retained_requested_bytes: u64,
    retained_requested_allocations: u64,
    report: ModuleLiteralMapLineageReport,
}

pub(super) type ModuleLiteralMapLineageOwner = Box<[ModuleLiteralMapLineage; 1]>;

impl ModuleLiteralMapLineage {
    pub(super) fn belongs_to(
        &self,
        identity: UniqueFragmentIdentity,
        declared_root_count: usize,
    ) -> bool {
        self.identity == identity && self.declared_root_count == declared_root_count
    }

    pub(super) const fn retained_requested_bytes(&self) -> u64 {
        self.retained_requested_bytes
    }

    pub(super) const fn retained_requested_allocations(&self) -> u64 {
        self.retained_requested_allocations
    }

    pub(super) const fn public_root_count(&self) -> usize {
        self.public_root_count
    }

    pub(super) const fn declared_root_count(&self) -> usize {
        self.declared_root_count
    }

    #[cfg(test)]
    pub(super) const fn report(&self) -> ModuleLiteralMapLineageReport {
        self.report
    }

    pub(super) fn representation(
        &self,
        locus: ResolvedFragmentRoot,
    ) -> Option<ModuleLiteralMapRepresentation> {
        self.maps
            .binary_search_by(|entry| compare_fragment_locus(entry.locus, locus))
            .ok()
            .and_then(|index| self.maps.get(index))
            .map(|entry| entry.representation)
    }

    pub(super) fn large_postorder(&self) -> &[usize] {
        &self.large_postorder
    }

    pub(super) fn large_map(&self, state_index: usize) -> Option<(ResolvedFragmentRoot, usize)> {
        let map_index = *self.large_map_indices.get(state_index)?;
        let entry = self.maps.get(map_index)?;
        match entry.representation {
            ModuleLiteralMapRepresentation::Hamt {
                state_index: selected,
                pair_count,
            } if selected == state_index => Some((entry.locus, pair_count)),
            _ => None,
        }
    }

    /// Return semantic pair ordinals as physical positions in the sealed
    /// FlatMap's keys tuple and values array.
    pub(super) fn flat_order(&self, locus: ResolvedFragmentRoot) -> Option<&[usize]> {
        let ModuleLiteralMapRepresentation::Flat {
            order_start,
            pair_count,
        } = self.representation(locus)?
        else {
            return None;
        };
        let end = order_start.checked_add(pair_count)?;
        self.flat_pair_indices.get(order_start..end)
    }

    pub(super) fn internal_root_ordinal(&self, locus: ResolvedFragmentRoot) -> Option<NonZeroU32> {
        self.internal_roots
            .binary_search_by(|entry| compare_fragment_locus(entry.locus, locus))
            .ok()
            .and_then(|index| self.internal_roots.get(index))
            .map(|entry| entry.ordinal)
    }
}

fn compare_fragment_locus(left: ResolvedFragmentRoot, right: ResolvedFragmentRoot) -> Ordering {
    left.segment()
        .cmp(&right.segment())
        .then_with(|| left.word_offset().cmp(&right.word_offset()))
}

impl CanonicalFragmentMapSchedule {
    fn prepare_route_layouts(
        &mut self,
        owner: &impl FragmentSemanticOwner,
        opaque_maps: &[FragmentOpaquePersistentMap],
    ) -> Result<(), PersistentMapRejection> {
        if owner.fragment_identity() != self.identity || !self.route_layouts.is_empty() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        self.route_layouts
            .try_reserve_exact(self.maps.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "prepared Fragment map route slots",
            })?;
        self.route_layouts.resize_with(self.maps.len(), || None);
        let base_bytes = self.report.retained_known_payload_bytes;
        let mut route_bytes = payload_bytes(
            self.route_layouts.capacity(),
            size_of::<Option<Arc<PreparedFragmentMapRoute>>>(),
        )?;
        let mut route_allocations = u64::from(self.route_layouts.capacity() != 0);
        let mut route_peak = base_bytes
            .checked_add(route_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for position in 0..self.postorder.len() {
            let map = self.postorder[position];
            let object = *self
                .maps
                .get(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let order = self
                .order(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if object.shape() != FragmentObjectShape::FlatMap
                || order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT
            {
                continue;
            }
            let projection = owner
                .fragment_backing()?
                .structural_map_projection(object)?;
            if projection.pair_count() != order.pair_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            let mut hashes = Vec::new();
            hashes.try_reserve_exact(order.pair_count).map_err(|_| {
                PersistentMapRejection::Storage {
                    stage: "prepared Fragment map route hashes",
                }
            })?;
            let hash_bytes = payload_bytes(hashes.capacity(), size_of::<u64>())?;
            for physical in 0..order.pair_count {
                let key = projection
                    .pair(physical)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .0;
                let source = FragmentMapSemanticSource::new(
                    owner,
                    self,
                    opaque_maps,
                    FragmentPlanRoot::Word(key),
                )?;
                let (hash, work) = exact_semantic_hash(&FixedMapKeyState, &source)?;
                hashes.push(hash);
                let key_peak = base_bytes
                    .checked_add(route_bytes)
                    .and_then(|bytes| bytes.checked_add(hash_bytes))
                    .and_then(|bytes| bytes.checked_add(work.scratch_peak_known_payload_bytes))
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                route_peak = route_peak.max(key_peak);
            }
            let end = order
                .order_start
                .checked_add(order.pair_count)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let semantic_order = self
                .pair_indices
                .get(order.order_start..end)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let (layout, constructor_bound) =
                build_hamt_route_layout_with_bound(&hashes, semantic_order).map_err(|error| {
                    match error {
                        HamtLayoutRejection::Allocation => PersistentMapRejection::Storage {
                            stage: "prepared Fragment HAMT route",
                        },
                        HamtLayoutRejection::Capacity => PersistentMapRejection::CounterOverflow,
                        HamtLayoutRejection::InvalidInput => {
                            PersistentMapRejection::InvalidFragmentProjection
                        }
                    }
                })?;
            // The constructor bound includes every temporary and output Vec
            // capacity it requested, even when an earlier buffer was freed.
            // Prior routes and this map's hash vector are still live here.
            let constructor_peak = base_bytes
                .checked_add(route_bytes)
                .and_then(|bytes| bytes.checked_add(hash_bytes))
                .and_then(|bytes| bytes.checked_add(constructor_bound))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            route_peak = route_peak.max(constructor_peak);
            let (layout_bytes, layout_allocations) = route_layout_payload(&layout)?;
            let prepared_bytes = usize_u64(size_of::<PreparedFragmentMapRoute>())?
                .checked_add(hash_bytes)
                .and_then(|bytes| bytes.checked_add(layout_bytes))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.route_layouts[map] = Some(Arc::new(PreparedFragmentMapRoute {
                pair_hashes: hashes,
                layout: Arc::new(layout),
            }));
            route_bytes = route_bytes
                .checked_add(prepared_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            route_allocations = route_allocations
                .checked_add(1 + u64::from(hash_bytes != 0))
                .and_then(|count| count.checked_add(layout_allocations))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            route_peak = route_peak.max(
                base_bytes
                    .checked_add(route_bytes)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            );
        }
        // The route slots and their layouts remain live while module-literal
        // lineage compacts the schedule. Count each constructed route once;
        // writer plans only clone its Arc and do not own another layout.
        self.report.retained_known_payload_bytes = self
            .report
            .retained_known_payload_bytes
            .checked_add(route_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.report.retained_known_allocations = self
            .report
            .retained_known_allocations
            .checked_add(route_allocations)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.report.simultaneous_peak_known_payload_bytes = self
            .report
            .simultaneous_peak_known_payload_bytes
            .max(route_peak);
        Ok(())
    }

    pub(super) fn belongs_to(&self, identity: UniqueFragmentIdentity) -> bool {
        self.identity == identity
    }

    pub(super) fn requires_module_literal_lineage(&self) -> bool {
        !self.maps.is_empty()
    }

    pub(super) fn module_literal_build_plan(
        &self,
        building: &LocalFragmentBuilding,
        map: ResolvedFragmentRoot,
    ) -> Result<ModuleLiteralFragmentMapBuildPlan, PersistentMapRejection> {
        if !self.belongs_to(building.module_literal_identity()) {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let map_index = self
            .map_index(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = self
            .order(map_index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let backing = building.module_literal_storage();
        let projection = backing.structural_map_projection(map)?;
        if projection.pair_count() != order.pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }

        let prepared_route = self.route_layouts.get(map_index).and_then(Option::as_ref);
        let mut pair_hashes = Vec::new();
        pair_hashes
            .try_reserve_exact(order.pair_count)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "module literal map route hashes",
            })?;
        if order.pair_count > PERSISTENT_FLAT_MAP_LIMIT {
            let route = prepared_route.ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            pair_hashes.extend_from_slice(&route.pair_hashes);
        } else {
            let mut cursor = projection.cursor()?;
            for _ in 0..order.pair_count {
                let key = cursor
                    .next_pair(backing)?
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .0;
                let semantic_source = FragmentMapSemanticSource::new(
                    building,
                    self,
                    &[],
                    FragmentPlanRoot::Word(key),
                )?;
                let hash = exact_semantic_hash(&FixedMapKeyState, &semantic_source)?.0;
                pair_hashes.push(hash);
            }
            if cursor.next_pair(backing)?.is_some() {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        }

        let end = order
            .order_start
            .checked_add(order.pair_count)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let semantic = self
            .pair_indices
            .get(order.order_start..end)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let loader = self
            .loader_pair_indices
            .get(order.order_start..end)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let mut semantic_order = Vec::new();
        semantic_order
            .try_reserve_exact(semantic.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "module literal semantic pair order",
            })?;
        semantic_order.extend_from_slice(semantic);
        let mut loader_order = Vec::new();
        loader_order.try_reserve_exact(loader.len()).map_err(|_| {
            PersistentMapRejection::Storage {
                stage: "module literal loader pair order",
            }
        })?;
        loader_order.extend_from_slice(loader);

        Ok(ModuleLiteralFragmentMapBuildPlan {
            pair_hashes,
            semantic_order,
            loader_order,
            hamt: prepared_route.map(|route| Arc::clone(&route.layout)),
        })
    }

    pub(super) fn compact_module_literal_lineage(
        &self,
        source: &LocalFragmentBuilding,
        public_root_count: usize,
    ) -> Result<ModuleLiteralMapLineageOwner, PersistentMapRejection> {
        if !self.belongs_to(source.module_literal_identity()) {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        if !self.requires_module_literal_lineage() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let declared_root_count = source.module_literal_root_count();
        if public_root_count == 0 || public_root_count > declared_root_count {
            return Err(PersistentMapRejection::InvalidFragmentRoot);
        }
        let internal_root_count = declared_root_count - public_root_count;
        let mut internal_roots = Vec::new();
        reserve_semantic_vec(
            &mut internal_roots,
            internal_root_count,
            true,
            "module literal compact internal roots",
        )?;
        let mut internal_root_indices = SemanticTable::default();
        reserve_semantic_table(
            &mut internal_root_indices,
            internal_root_count,
            "module literal compact internal root index",
        )?;
        let mut internal_root_seen = Vec::new();
        reserve_semantic_vec(
            &mut internal_root_seen,
            internal_root_count,
            true,
            "module literal compact internal root visits",
        )?;
        for index in public_root_count..declared_root_count {
            let locus = source
                .module_literal_resolve_root(index)
                .map_err(|_| PersistentMapRejection::InvalidFragmentRoot)?;
            let ordinal = u32::try_from(
                index
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
            reserve_semantic_table(
                &mut internal_root_indices,
                1,
                "module literal compact internal root index",
            )?;
            if internal_root_indices
                .insert(locus, internal_roots.len())
                .is_some()
            {
                return Err(PersistentMapRejection::InvalidFragmentRoot);
            }
            internal_roots.push(ModuleLiteralInternalRootEntry { locus, ordinal });
            internal_root_seen.push(false);
        }

        let mut maps = Vec::new();
        reserve_semantic_vec(
            &mut maps,
            self.maps.len(),
            true,
            "module literal compact map loci",
        )?;
        let flat_pair_count = self
            .orders
            .iter()
            .filter(|order| order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT)
            .try_fold(0_usize, |total, order| {
                total
                    .checked_add(order.pair_count)
                    .ok_or(PersistentMapRejection::CounterOverflow)
            })?;
        let mut flat_pair_indices = Vec::new();
        reserve_semantic_vec(
            &mut flat_pair_indices,
            flat_pair_count,
            true,
            "module literal compact flat order",
        )?;
        let mut large_count = 0_usize;
        let backing = source.module_literal_storage();
        for (map, order) in self.maps.iter().copied().zip(self.orders.iter().copied()) {
            let representation = if order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT {
                let order_start = flat_pair_indices.len();
                let end = order
                    .order_start
                    .checked_add(order.pair_count)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let semantic = self
                    .pair_indices
                    .get(order.order_start..end)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let loader = self
                    .loader_pair_indices
                    .get(order.order_start..end)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let mut loader_positions = [usize::MAX; PERSISTENT_FLAT_MAP_LIMIT];
                for (physical, &pair) in loader.iter().enumerate() {
                    let position = loader_positions
                        .get_mut(pair)
                        .filter(|position| **position == usize::MAX)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    *position = physical;
                }
                for &pair in semantic {
                    let physical = *loader_positions
                        .get(pair)
                        .filter(|position| **position != usize::MAX)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    flat_pair_indices.push(physical);
                }
                ModuleLiteralMapRepresentation::Flat {
                    order_start,
                    pair_count: order.pair_count,
                }
            } else {
                let state_index = large_count;
                large_count = large_count
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                ModuleLiteralMapRepresentation::Hamt {
                    state_index,
                    pair_count: order.pair_count,
                }
            };
            maps.push(ModuleLiteralMapLineageEntry {
                locus: map,
                representation,
            });

            let projection = backing.structural_map_projection(map)?;
            let pair_count = projection.pair_count();
            let mut pairs = projection.cursor()?;
            for _ in 0..pair_count {
                let (key, value) = pairs
                    .next_pair(backing)?
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                for word in [key, value] {
                    match word.decode()? {
                        DecodedFragmentStorageWord::Local(reference) => {
                            let child = backing.resolve_reference(reference)?;
                            let index = internal_root_indices
                                .get(&child)
                                .copied()
                                .ok_or(PersistentMapRejection::InvalidFragmentRoot)?;
                            *internal_root_seen
                                .get_mut(index)
                                .ok_or(PersistentMapRejection::InvalidFragmentRoot)? = true;
                        }
                        DecodedFragmentStorageWord::Small(_)
                        | DecodedFragmentStorageWord::Atom(_)
                        | DecodedFragmentStorageWord::EmptyTuple
                        | DecodedFragmentStorageWord::Nil => {}
                        DecodedFragmentStorageWord::Header(_) => {
                            return Err(PersistentMapRejection::InvalidFragmentWord);
                        }
                    }
                }
            }
            if pairs.next_pair(backing)?.is_some() {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        }
        if internal_root_seen.iter().any(|seen| !seen) {
            return Err(PersistentMapRejection::InvalidFragmentRoot);
        }
        let mut large_postorder = Vec::new();
        reserve_semantic_vec(
            &mut large_postorder,
            large_count,
            true,
            "module literal compact HAMT postorder",
        )?;
        for map in self.postorder.iter().copied() {
            let representation = maps
                .get(map)
                .map(|entry| entry.representation)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if let ModuleLiteralMapRepresentation::Hamt { state_index, .. } = representation {
                large_postorder.push(state_index);
            }
        }
        if large_postorder.len() != large_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        maps.sort_unstable_by(|left, right| compare_fragment_locus(left.locus, right.locus));
        internal_roots
            .sort_unstable_by(|left, right| compare_fragment_locus(left.locus, right.locus));
        let mut large_map_indices = Vec::new();
        reserve_semantic_vec(
            &mut large_map_indices,
            large_count,
            true,
            "module literal compact HAMT state index",
        )?;
        large_map_indices.resize(large_count, usize::MAX);
        for (map_index, entry) in maps.iter().enumerate() {
            if let ModuleLiteralMapRepresentation::Hamt { state_index, .. } = entry.representation {
                let selected = large_map_indices
                    .get_mut(state_index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if *selected != usize::MAX {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                *selected = map_index;
            }
        }
        if large_map_indices.contains(&usize::MAX) {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let planner_retained_known_payload_bytes = self.report.retained_known_payload_bytes();
        let internal_index_entry_payload_bytes = payload_bytes(
            internal_root_indices.capacity(),
            size_of::<(ResolvedFragmentRoot, usize)>(),
        )?;
        let internal_seen_payload_bytes =
            payload_bytes(internal_root_seen.capacity(), size_of::<bool>())?;
        let maps_builder_bytes =
            payload_bytes(maps.capacity(), size_of::<ModuleLiteralMapLineageEntry>())?;
        let flat_builder_bytes = payload_bytes(flat_pair_indices.capacity(), size_of::<usize>())?;
        let large_map_index_builder_bytes =
            payload_bytes(large_map_indices.capacity(), size_of::<usize>())?;
        let postorder_builder_bytes =
            payload_bytes(large_postorder.capacity(), size_of::<usize>())?;
        let internal_builder_bytes = payload_bytes(
            internal_roots.capacity(),
            size_of::<ModuleLiteralInternalRootEntry>(),
        )?;
        let builder_payload_bytes = maps_builder_bytes
            .checked_add(flat_builder_bytes)
            .and_then(|bytes| bytes.checked_add(large_map_index_builder_bytes))
            .and_then(|bytes| bytes.checked_add(postorder_builder_bytes))
            .and_then(|bytes| bytes.checked_add(internal_builder_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let construction_peak = planner_retained_known_payload_bytes
            .checked_add(builder_payload_bytes)
            .and_then(|bytes| bytes.checked_add(internal_index_entry_payload_bytes))
            .and_then(|bytes| bytes.checked_add(internal_seen_payload_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        drop(internal_root_indices);
        drop(internal_root_seen);

        let mut boxing_live = planner_retained_known_payload_bytes
            .checked_add(builder_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut boxing_peak = construction_peak.max(boxing_live);
        record_exact_box_peak::<ModuleLiteralMapLineageEntry>(
            maps.len(),
            maps.capacity(),
            &mut boxing_live,
            &mut boxing_peak,
        )?;
        let maps = finish_semantic_exact_box(maps, "module literal compact map loci box", None)?;
        record_exact_box_peak::<usize>(
            flat_pair_indices.len(),
            flat_pair_indices.capacity(),
            &mut boxing_live,
            &mut boxing_peak,
        )?;
        let flat_pair_indices = finish_semantic_exact_box(
            flat_pair_indices,
            "module literal compact flat order box",
            None,
        )?;
        record_exact_box_peak::<usize>(
            large_map_indices.len(),
            large_map_indices.capacity(),
            &mut boxing_live,
            &mut boxing_peak,
        )?;
        let large_map_indices = finish_semantic_exact_box(
            large_map_indices,
            "module literal compact HAMT state index box",
            None,
        )?;
        record_exact_box_peak::<usize>(
            large_postorder.len(),
            large_postorder.capacity(),
            &mut boxing_live,
            &mut boxing_peak,
        )?;
        let large_postorder = finish_semantic_exact_box(
            large_postorder,
            "module literal compact HAMT postorder box",
            None,
        )?;
        record_exact_box_peak::<ModuleLiteralInternalRootEntry>(
            internal_roots.len(),
            internal_roots.capacity(),
            &mut boxing_live,
            &mut boxing_peak,
        )?;
        let internal_roots = finish_semantic_exact_box(
            internal_roots,
            "module literal compact internal roots box",
            None,
        )?;
        let retained_requested_bytes =
            payload_bytes(maps.len(), size_of::<ModuleLiteralMapLineageEntry>())?
                .checked_add(payload_bytes(flat_pair_indices.len(), size_of::<usize>())?)
                .and_then(|bytes| {
                    bytes.checked_add(
                        payload_bytes(large_map_indices.len(), size_of::<usize>()).ok()?,
                    )
                })
                .and_then(|bytes| {
                    bytes
                        .checked_add(payload_bytes(large_postorder.len(), size_of::<usize>()).ok()?)
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        payload_bytes(
                            internal_roots.len(),
                            size_of::<ModuleLiteralInternalRootEntry>(),
                        )
                        .ok()?,
                    )
                })
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        let retained_requested_allocations = u64::from(!maps.is_empty())
            .checked_add(u64::from(!flat_pair_indices.is_empty()))
            .and_then(|count| count.checked_add(u64::from(!large_map_indices.is_empty())))
            .and_then(|count| count.checked_add(u64::from(!large_postorder.is_empty())))
            .and_then(|count| count.checked_add(u64::from(!internal_roots.is_empty())))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let owner_inline_bytes = u64::try_from(size_of::<ModuleLiteralMapLineage>())
            .map_err(|_| PersistentMapRejection::CounterOverflow)?;
        let retained_requested_bytes = retained_requested_bytes
            .checked_add(owner_inline_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let retained_requested_allocations = retained_requested_allocations
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut owner = Vec::new();
        reserve_semantic_vec(&mut owner, 1, true, "module literal lineage owner")?;
        let owner_builder_bytes =
            payload_bytes(owner.capacity(), size_of::<ModuleLiteralMapLineage>())?;
        let owner_builder_live = boxing_live
            .checked_add(owner_builder_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut compaction_peak_known_payload_bytes = boxing_peak.max(owner_builder_live);
        if owner.capacity() != 1 {
            compaction_peak_known_payload_bytes = compaction_peak_known_payload_bytes.max(
                owner_builder_live
                    .checked_add(owner_inline_bytes)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            );
        }
        let report = ModuleLiteralMapLineageReport {
            public_root_count,
            internal_root_count,
            map_count: maps.len(),
            flat_pair_count: flat_pair_indices.len(),
            hamt_map_count: large_postorder.len(),
            retained_requested_bytes,
            retained_requested_allocations,
            compaction_peak_known_payload_bytes,
            planner_retained_known_payload_bytes,
            hash_table_bucket_bytes: None,
            allocator_header_bytes: None,
            rss_bytes: None,
        };
        let lineage = ModuleLiteralMapLineage {
            identity: self.identity,
            declared_root_count,
            public_root_count,
            maps,
            flat_pair_indices,
            large_map_indices,
            large_postorder,
            internal_roots,
            retained_requested_bytes,
            retained_requested_allocations,
            report,
        };
        owner.push(lineage);
        let owner = finish_semantic_exact_box(owner, "module literal lineage owner box", None)?;
        owner
            .try_into()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
    }

    fn map_index(&self, object: ResolvedFragmentRoot) -> Option<usize> {
        self.map_indices.get(&object).copied()
    }

    fn order(&self, map: usize) -> Option<CanonicalFragmentMapOrder> {
        self.orders.get(map).copied()
    }

    fn ordered_pair(
        &self,
        owner: &impl FragmentSemanticOwner,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<(FragmentStorageWord, FragmentStorageWord), PersistentMapRejection> {
        if owner.fragment_identity() != self.identity {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let map = self
            .map_index(object)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = self
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if index >= order.pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let physical = *self
            .pair_indices
            .get(
                order
                    .order_start
                    .checked_add(index)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        owner
            .fragment_backing()?
            .structural_map_projection(object)?
            .pair(physical)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }
}

impl CanonicalFragmentMapScheduleReport {
    pub(super) const fn retained_known_payload_bytes(self) -> u64 {
        self.retained_known_payload_bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FragmentPlanObject {
    Object(ResolvedFragmentRoot),
    Map(usize),
    OpaqueMap {
        map: usize,
        object: PreparedSemanticObject,
    },
}

#[derive(Clone, Copy)]
enum FragmentPlanRoot {
    Object(ResolvedFragmentRoot),
    Word(FragmentStorageWord),
}

#[derive(Clone, Copy)]
enum FragmentMapValidationPolicy {
    CompleteRoots,
    CopyMapKeys,
}

struct FragmentMapSemanticSource<'owner, Owner> {
    owner: &'owner Owner,
    plan: FragmentMapScheduleView<'owner>,
    opaque_maps: &'owner [FragmentOpaquePersistentMap],
    root: FragmentPlanRoot,
}

struct FragmentOpaquePersistentMap {
    locus: ResolvedFragmentRoot,
    store: Arc<PersistentMapStore>,
    semantic: PersistentSemanticForest,
}

/// One borrowed view of either a finished canonical plan or the detached
/// source's in-progress order arrays. Comparisons retain only source-relative
/// map and pair loci across yields; this view is recreated for each call.
#[derive(Clone, Copy)]
struct FragmentMapScheduleView<'plan> {
    identity: UniqueFragmentIdentity,
    maps: &'plan [ResolvedFragmentRoot],
    map_indices: FragmentMapIndexView<'plan>,
    orders: &'plan [CanonicalFragmentMapOrder],
    pair_indices: &'plan [usize],
    loader_pair_indices: &'plan [usize],
    route_layouts: Option<&'plan [Option<Arc<PreparedFragmentMapRoute>>]>,
}

#[derive(Clone, Copy)]
enum FragmentMapIndexView<'plan> {
    Canonical(&'plan ScheduleTable<ResolvedFragmentRoot, usize>),
    Incremental(&'plan SemanticTable<ResolvedFragmentRoot, usize>),
}

impl<'plan> FragmentMapScheduleView<'plan> {
    fn from_canonical(plan: &'plan CanonicalFragmentMapSchedule) -> Self {
        Self {
            identity: plan.identity,
            maps: &plan.maps,
            map_indices: FragmentMapIndexView::Canonical(&plan.map_indices),
            orders: &plan.orders,
            pair_indices: &plan.pair_indices,
            loader_pair_indices: &plan.loader_pair_indices,
            route_layouts: Some(&plan.route_layouts),
        }
    }

    fn map_index(&self, object: ResolvedFragmentRoot) -> Option<usize> {
        match self.map_indices {
            FragmentMapIndexView::Canonical(indices) => indices.get(&object).copied(),
            FragmentMapIndexView::Incremental(indices) => indices.get(&object).copied(),
        }
    }

    fn order(&self, map: usize) -> Option<CanonicalFragmentMapOrder> {
        self.orders.get(map).copied()
    }

    fn route(&self, map: usize) -> Option<&PreparedFragmentMapRoute> {
        self.route_layouts?.get(map)?.as_deref()
    }

    fn ordered_pair(
        &self,
        owner: &impl FragmentSemanticOwner,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<(FragmentStorageWord, FragmentStorageWord), PersistentMapRejection> {
        if owner.fragment_identity() != self.identity {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let map = self
            .map_index(object)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = self
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if index >= order.pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let physical = *self
            .pair_indices
            .get(
                order
                    .order_start
                    .checked_add(index)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        owner
            .fragment_backing()?
            .structural_map_projection(object)?
            .pair(physical)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }
}

impl<'owner, Owner> FragmentMapSemanticSource<'owner, Owner>
where
    Owner: FragmentSemanticOwner,
{
    fn raw_hash_root(
        &self,
        object: FragmentPlanObject,
    ) -> Result<Option<ResolvedFragmentRoot>, PersistentMapRejection> {
        let FragmentPlanObject::Map(map) = object else {
            return Ok(None);
        };
        let resolved = *self
            .plan
            .maps
            .get(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = self
            .plan
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok((resolved.shape() == FragmentObjectShape::HamtMap
            && order.pair_count > PERSISTENT_FLAT_MAP_LIMIT)
            .then_some(resolved))
    }

    fn new(
        owner: &'owner Owner,
        plan: &'owner CanonicalFragmentMapSchedule,
        opaque_maps: &'owner [FragmentOpaquePersistentMap],
        root: FragmentPlanRoot,
    ) -> Result<Self, PersistentMapRejection> {
        Self::new_view(
            owner,
            FragmentMapScheduleView::from_canonical(plan),
            opaque_maps,
            root,
        )
    }

    fn new_view(
        owner: &'owner Owner,
        plan: FragmentMapScheduleView<'owner>,
        opaque_maps: &'owner [FragmentOpaquePersistentMap],
        root: FragmentPlanRoot,
    ) -> Result<Self, PersistentMapRejection> {
        if owner.fragment_identity() != plan.identity {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        Ok(Self {
            owner,
            plan,
            opaque_maps,
            root,
        })
    }

    fn opaque_value<'value>(
        &self,
        map: usize,
        value: SemanticValue<'value, PreparedSemanticObject>,
    ) -> SemanticValue<'value, FragmentPlanObject> {
        match value {
            SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
            SemanticValue::Object(object) => {
                SemanticValue::Object(FragmentPlanObject::OpaqueMap { map, object })
            }
        }
    }

    fn object_value(
        &self,
        object: ResolvedFragmentRoot,
    ) -> Result<SemanticValue<'_, FragmentPlanObject>, PersistentMapRejection> {
        if matches!(
            object.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) {
            if let Some((map, opaque)) = self
                .opaque_maps
                .iter()
                .enumerate()
                .find(|(_, opaque)| opaque.locus == object)
            {
                return opaque
                    .semantic
                    .root_value_at(0)
                    .map(|value| self.opaque_value(map, value));
            }
            return self
                .plan
                .map_index(object)
                .map(FragmentPlanObject::Map)
                .map(SemanticValue::Object)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection);
        }
        match object.shape() {
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord => {
                Ok(SemanticValue::Object(FragmentPlanObject::Object(object)))
            }
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                match self.owner.fragment_backing()?.numeric_projection(object)? {
                    FragmentNumericProjection::FloatBits(bits) => Ok(SemanticValue::Scalar(
                        SemanticScalar::Float(ExactFiniteFloat::from_bits(bits)?),
                    )),
                    FragmentNumericProjection::BigInt { sign, limbs } => Ok(SemanticValue::Scalar(
                        SemanticScalar::BigInt(CanonicalBigInt::from_fragment(sign, limbs)?),
                    )),
                }
            }
            FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => Ok(
                SemanticValue::Scalar(semantic_fragment_identity(self.owner, object)?),
            ),
            FragmentObjectShape::Resource => Ok(SemanticValue::Scalar(SemanticScalar::Resource(
                SemanticResourceIdentity::Fragment(self.owner.semantic_resource_identity(object)?),
            ))),
            FragmentObjectShape::MagicRef => {
                Ok(SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                    SemanticLocalIdentity::from_validated(self.owner.semantic_local_magic(object)?),
                )))
            }
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                let view = self.owner.semantic_binary_view(object)?;
                let family_matches = matches!(
                    (object.shape(), view.kind()),
                    (FragmentObjectShape::Binary, ObjectKind::Binary)
                        | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                );
                if !family_matches {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Fragment(view),
                )))
            }
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                unreachable!("map returned above")
            }
        }
    }

    fn value_for_root(
        &self,
        root: FragmentPlanRoot,
    ) -> Result<SemanticValue<'_, FragmentPlanObject>, PersistentMapRejection> {
        match root {
            FragmentPlanRoot::Object(object) => self.object_value(object),
            FragmentPlanRoot::Word(word) => self.word_value(word),
        }
    }

    fn word_value(
        &self,
        word: FragmentStorageWord,
    ) -> Result<SemanticValue<'_, FragmentPlanObject>, PersistentMapRejection> {
        match word.decode()? {
            DecodedFragmentStorageWord::Small(value) => Ok(SemanticValue::Scalar(
                SemanticScalar::Small(CanonicalSmall::new(value)?),
            )),
            DecodedFragmentStorageWord::Atom(index) => atom_registry::resolve(index)
                .map(|entry| SemanticValue::Scalar(SemanticScalar::Atom(entry.name())))
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index }),
            DecodedFragmentStorageWord::EmptyTuple => {
                Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
            }
            DecodedFragmentStorageWord::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            DecodedFragmentStorageWord::Local(reference) => self.object_value(
                self.owner
                    .fragment_backing()?
                    .resolve_reference(reference)?,
            ),
            DecodedFragmentStorageWord::Header(_) => {
                Err(PersistentMapRejection::InvalidFragmentWord)
            }
        }
    }

    fn map_field_value(
        &self,
        map: usize,
        index: usize,
        loader_order: bool,
    ) -> Result<SemanticValue<'_, FragmentPlanObject>, PersistentMapRejection> {
        let object = *self
            .plan
            .maps
            .get(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = self
            .plan
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if index >= order.field_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let (semantic_pair, side) = if index < order.pair_count {
            (index, 0_usize)
        } else {
            (index - order.pair_count, 1_usize)
        };
        let indices = if loader_order && self.owner.uses_loader_flat_map_order(object)? {
            &self.plan.loader_pair_indices
        } else {
            &self.plan.pair_indices
        };
        let physical_pair = *indices
            .get(
                order
                    .order_start
                    .checked_add(semantic_pair)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let pair = self
            .owner
            .fragment_backing()?
            .structural_map_projection(object)?
            .pair(physical_pair)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        self.word_value(if side == 0 { pair.0 } else { pair.1 })
    }
}

impl<Owner> ExactMapKeySemanticSource for FragmentMapSemanticSource<'_, Owner>
where
    Owner: FragmentSemanticOwner,
{
    type Object = FragmentPlanObject;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match self.root {
            FragmentPlanRoot::Object(object) => self.object_value(object),
            FragmentPlanRoot::Word(word) => self.word_value(word),
        }
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match object {
            FragmentPlanObject::Map(map) => {
                let order = self
                    .plan
                    .order(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(SemanticObjectHeader::Map {
                    pair_count: order.pair_count,
                    field_count: order.field_count,
                })
            }
            FragmentPlanObject::OpaqueMap { map, object } => self
                .opaque_maps
                .get(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .semantic
                .object_header_at(0, object),
            FragmentPlanObject::Object(object) => match object.shape() {
                FragmentObjectShape::Tuple => Ok(SemanticObjectHeader::Tuple {
                    arity: self.owner.fragment_backing()?.object_fields(object)?.len(),
                }),
                FragmentObjectShape::Cons => Ok(SemanticObjectHeader::Cons),
                FragmentObjectShape::Fun => {
                    fragment_fun_semantic_header(self.owner.fragment_backing()?, object)
                }
                FragmentObjectShape::NativeRecord => {
                    let record = self
                        .owner
                        .fragment_backing()?
                        .native_record_projection(object)?;
                    Ok(SemanticObjectHeader::NativeRecord {
                        module: record.module_str(),
                        name: record.name_str(),
                        is_exported: record.is_exported,
                        field_count: record.field_count(),
                    })
                }
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            },
        }
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        let FragmentPlanObject::Object(object) = object else {
            if let FragmentPlanObject::OpaqueMap { map, object } = object {
                return self
                    .opaque_maps
                    .get(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .semantic
                    .native_record_field_name_at(0, object, index);
            }
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.owner
            .fragment_backing()?
            .native_record_projection(object)?
            .field_name_str(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match object {
            FragmentPlanObject::Map(map) => self.map_field_value(map, index, false),
            FragmentPlanObject::OpaqueMap { map, object } => {
                let opaque = self
                    .opaque_maps
                    .get(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                opaque
                    .semantic
                    .object_field_value_at(0, object, index)
                    .map(|value| self.opaque_value(map, value))
            }
            FragmentPlanObject::Object(object) => {
                let backing = self.owner.fragment_backing()?;
                let word = if object.shape() == FragmentObjectShape::NativeRecord {
                    backing
                        .native_record_projection(object)?
                        .value(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                } else {
                    *backing
                        .object_fields(object)?
                        .get(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                };
                self.word_value(word)
            }
        }
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        let FragmentPlanObject::OpaqueMap { map, object } = object else {
            return Ok(None);
        };
        self.opaque_maps
            .get(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .semantic
            .map_hash_node_at(0, object)
    }

    fn map_hash_entry_at(
        &self,
        object: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let FragmentPlanObject::OpaqueMap { map, object } = object else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let value = self
            .opaque_maps
            .get(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .semantic
            .map_hash_entry_at(0, object, path, index, role)?;
        Ok(self.opaque_value(map, value))
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        if let FragmentPlanObject::OpaqueMap { map, object } = object {
            return Ok(self
                .opaque_maps
                .get(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .semantic
                .resident_map_hash_node_at(0, object)?
                .map(|node| {
                    node.map_object(|object| FragmentPlanObject::OpaqueMap { map, object })
                }));
        }
        if let FragmentPlanObject::Map(map) = object
            && let Some(route) = self.plan.route(map)
        {
            let count = self
                .plan
                .order(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .pair_count;
            return Ok(Some(route.layout.hash_root(object, count)));
        }
        let Some(resolved) = self.raw_hash_root(object)? else {
            return Ok(None);
        };
        Ok(Some(fragment_hash_node(
            object,
            self.owner.fragment_backing()?,
            resolved,
            [0; 16],
            0,
        )?))
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        if let FragmentPlanObject::OpaqueMap { map, object } = node.object() {
            let child = self
                .opaque_maps
                .get(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .semantic
                .resident_map_hash_child_at(0, node.map_object(|_| object), index)?;
            return Ok(match child {
                ResidentMapHashChild::Node(child) => ResidentMapHashChild::Node(
                    child.map_object(|object| FragmentPlanObject::OpaqueMap { map, object }),
                ),
                ResidentMapHashChild::Entry { key, value } => ResidentMapHashChild::Entry {
                    key: self.opaque_value(map, key),
                    value: self.opaque_value(map, value),
                },
            });
        }
        if let FragmentPlanObject::Map(map) = node.object()
            && let Some(route) = self.plan.route(map)
        {
            return match route.layout.hash_child(node, index)? {
                HamtRouteHashChild::Node(child) => Ok(ResidentMapHashChild::Node(child)),
                HamtRouteHashChild::Pair(physical) => {
                    let object = *self
                        .plan
                        .maps
                        .get(map)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let (key, value) = self
                        .owner
                        .fragment_backing()?
                        .structural_map_projection(object)?
                        .pair(physical)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    Ok(ResidentMapHashChild::Entry {
                        key: self.word_value(key)?,
                        value: self.word_value(value)?,
                    })
                }
            };
        }
        let resolved = self
            .raw_hash_root(node.object())?
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        match fragment_hash_child(self.owner.fragment_backing()?, resolved, node, index)? {
            FragmentHashChild::Node(child) => Ok(ResidentMapHashChild::Node(child)),
            FragmentHashChild::Entry { key, value } => Ok(ResidentMapHashChild::Entry {
                key: self.word_value(key)?,
                value: self.word_value(value)?,
            }),
        }
    }
}

/// Exact semantic source whose nested Flat maps follow the loader's virtual
/// physical schedule while every descendant scalar keeps ordinary exact
/// ordering. HAMT maps continue to use the canonical minimum-key schedule.
struct FragmentLoaderMapSemanticSource<'owner, Owner> {
    inner: FragmentMapSemanticSource<'owner, Owner>,
}

impl<'owner, Owner> FragmentLoaderMapSemanticSource<'owner, Owner>
where
    Owner: FragmentSemanticOwner,
{
    fn new(
        owner: &'owner Owner,
        plan: &'owner CanonicalFragmentMapSchedule,
        opaque_maps: &'owner [FragmentOpaquePersistentMap],
        root: FragmentPlanRoot,
    ) -> Result<Self, PersistentMapRejection> {
        FragmentMapSemanticSource::new(owner, plan, opaque_maps, root).map(|inner| Self { inner })
    }

    fn new_view(
        owner: &'owner Owner,
        plan: FragmentMapScheduleView<'owner>,
        opaque_maps: &'owner [FragmentOpaquePersistentMap],
        root: FragmentPlanRoot,
    ) -> Result<Self, PersistentMapRejection> {
        FragmentMapSemanticSource::new_view(owner, plan, opaque_maps, root)
            .map(|inner| Self { inner })
    }
}

impl<Owner> ExactMapKeySemanticSource for FragmentLoaderMapSemanticSource<'_, Owner>
where
    Owner: FragmentSemanticOwner,
{
    type Object = FragmentPlanObject;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.inner.value_for_root(self.inner.root)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        self.inner.object_header(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        self.inner.native_record_field_name(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match object {
            FragmentPlanObject::Map(map) => self.inner.map_field_value(map, index, true),
            FragmentPlanObject::Object(_) | FragmentPlanObject::OpaqueMap { .. } => {
                self.inner.object_field_value(object, index)
            }
        }
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        self.inner.map_hash_node(object)
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.inner.map_hash_entry_at(map, path, index, role)
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        self.inner.resident_map_hash_node(object)
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        self.inner.resident_map_hash_child(node, index)
    }
}

enum SemanticValidationTask<'source, Object> {
    Value(SemanticValue<'source, Object>),
    Finish(Object),
}

fn validate_fragment_semantic_roots<'source, Owner>(
    source: &'source FragmentMapSemanticSource<'source, Owner>,
    roots: &[ResolvedFragmentRoot],
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<SemanticWork, PersistentMapRejection>
where
    Owner: FragmentSemanticOwner,
{
    validate_semantic_values(
        source,
        roots
            .iter()
            .copied()
            .map(|root| source.value_for_root(FragmentPlanRoot::Object(root))),
        budget,
    )
}

/// Validate each source-qualified object once. A value check does not need to
/// replay every shared occurrence through the routing mixer.
fn validate_semantic_values<'source, Source>(
    source: &'source Source,
    roots: impl ExactSizeIterator
    + DoubleEndedIterator<
        Item = Result<SemanticValue<'source, Source::Object>, PersistentMapRejection>,
    >,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<SemanticWork, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let mut validation_scratch = budget.map(SemanticWorkspaceBudget::scratch);
    let mut tasks = Vec::new();
    match validation_scratch.as_mut() {
        Some(scratch) => scratch.reserve_vec(
            &mut tasks,
            roots.len(),
            true,
            "Fragment map semantic validation tasks",
        )?,
        None => reserve_semantic_vec(
            &mut tasks,
            roots.len(),
            true,
            "Fragment map semantic validation tasks",
        )?,
    }
    for root in roots.rev() {
        tasks.push(SemanticValidationTask::Value(root?));
    }
    let mut seen = SemanticTable::<Source::Object, EqualityVisit>::default();
    let mut task_peak = tasks.len();
    let mut seen_peak = 0_usize;
    let mut work = SemanticWork::default();
    while let Some(task) = tasks.pop() {
        match task {
            SemanticValidationTask::Finish(object) => {
                seen.insert(object, EqualityVisit::Done);
            }
            SemanticValidationTask::Value(SemanticValue::Scalar(_)) => {
                work.exact_comparisons = work
                    .exact_comparisons
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
            SemanticValidationTask::Value(SemanticValue::Object(object)) => {
                work.exact_comparisons = work
                    .exact_comparisons
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                match seen.get(&object).copied() {
                    Some(EqualityVisit::Visiting) => {
                        return Err(PersistentMapRejection::CyclicFragmentGraph);
                    }
                    Some(EqualityVisit::Done) => continue,
                    None => {
                        match validation_scratch.as_mut() {
                            Some(scratch) => scratch.reserve_table(
                                &mut seen,
                                1,
                                "Fragment map semantic validation visits",
                            )?,
                            None => reserve_semantic_table(
                                &mut seen,
                                1,
                                "Fragment map semantic validation visits",
                            )?,
                        }
                        seen.insert(object, EqualityVisit::Visiting);
                    }
                }
                let header = source.object_header(object)?;
                let field_count = header.value_count();
                let additional = field_count
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                match validation_scratch.as_mut() {
                    Some(scratch) => scratch.reserve_vec(
                        &mut tasks,
                        additional,
                        false,
                        "Fragment map semantic validation tasks",
                    )?,
                    None => reserve_semantic_vec(
                        &mut tasks,
                        additional,
                        false,
                        "Fragment map semantic validation tasks",
                    )?,
                }
                tasks.push(SemanticValidationTask::Finish(object));
                for index in (0..field_count).rev() {
                    tasks.push(SemanticValidationTask::Value(
                        source.object_field_value(object, index)?,
                    ));
                }
                work.object_visits = work
                    .object_visits
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                work.field_visits = work
                    .field_visits
                    .checked_add(usize_u64(field_count)?)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        }
        task_peak = task_peak.max(tasks.len());
        seen_peak = seen_peak.max(seen.len());
    }
    work.equality_stack_peak_len = usize_u64(task_peak)?;
    work.equality_stack_capacity = usize_u64(tasks.capacity())?;
    work.equality_seen_peak_len = usize_u64(seen_peak)?;
    work.equality_seen_capacity = usize_u64(seen.capacity())?;
    work.scratch_peak_known_payload_bytes = payload_bytes(
        tasks.capacity(),
        size_of::<SemanticValidationTask<'_, Source::Object>>(),
    )?
    .checked_add(payload_bytes(
        seen.capacity(),
        size_of::<(Source::Object, EqualityVisit)>(),
    )?)
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    work.hash_table_bucket_layout_unavailable = true;
    work.allocator_header_bytes_unavailable = true;
    Ok(work)
}

enum PreparedSemanticRoot<'source> {
    Inline(&'source PortableImmediate),
    Object(PreparedSemanticObject),
}

pub(super) struct PreparedSemanticSource<'source> {
    root: PreparedSemanticRoot<'source>,
    owners: PreparedSemanticOwners<'source>,
    fragment_edge_indices: PreparedFragmentOwnerIndices<'source>,
    fragment_owner_schedule_indices: PreparedFragmentScheduleIndices<'source>,
    fragment_schedules: PreparedFragmentSchedules<'source>,
    fragment_map_store_overrides:
        Option<&'source SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>>,
    available_stores: Option<&'source [bool]>,
    nested_store_indices: &'source SemanticTable<PersistentNestedStoreIdentity, usize>,
    nested_orders: PreparedNestedOrders<'source>,
    nested_entry_checkpoints: &'source [OtpHamtCursorCheckpoint],
    nested_order_indices: &'source [usize],
}

enum PreparedFragmentSchedules<'source> {
    Canonical(&'source [CanonicalFragmentMapSchedule]),
    Borrowed(&'source [OwnedSemanticMapSorter]),
}

impl<'source> PreparedFragmentSchedules<'source> {
    fn get(
        &self,
        index: usize,
    ) -> Result<Option<FragmentMapScheduleView<'source>>, PersistentMapRejection> {
        match self {
            Self::Canonical(schedules) => Ok(schedules
                .get(index)
                .map(FragmentMapScheduleView::from_canonical)),
            Self::Borrowed(sorters) => sorters
                .get(index)
                .map(|sorter| sorter.builder.plan_view())
                .transpose(),
        }
    }
}

enum PreparedFragmentScheduleIndices<'source> {
    Canonical(&'source [Option<usize>]),
    Direct,
}

enum PreparedFragmentOwnerIndices<'source> {
    Canonical(&'source SemanticTable<UniqueFragmentIdentity, usize>),
    Borrowed {
        initial: Option<UniqueFragmentIdentity>,
        foreign: &'source SemanticTable<UniqueFragmentIdentity, usize>,
    },
}

impl PreparedFragmentOwnerIndices<'_> {
    fn get(&self, identity: &UniqueFragmentIdentity) -> Option<usize> {
        match self {
            Self::Canonical(indices) => indices.get(identity).copied(),
            Self::Borrowed { initial, foreign } => {
                if initial.as_ref() == Some(identity) {
                    Some(0)
                } else {
                    foreign
                        .get(identity)
                        .and_then(|index| index.checked_add(usize::from(initial.is_some())))
                }
            }
        }
    }
}

enum PreparedNestedOrders<'source> {
    Canonical(&'source [Option<NestedMapOrder>]),
    Borrowed(&'source [NestedMapOrder]),
}

impl PreparedNestedOrders<'_> {
    fn get(&self, store: usize) -> Option<NestedMapOrder> {
        match self {
            Self::Canonical(orders) => orders.get(store).copied().flatten(),
            Self::Borrowed(orders) => orders.get(store).copied(),
        }
    }
}

impl PreparedFragmentScheduleIndices<'_> {
    fn get(&self, owner: usize) -> Option<usize> {
        match self {
            Self::Canonical(indices) => indices.get(owner).copied().flatten(),
            Self::Direct => Some(owner),
        }
    }
}

enum PreparedSemanticOwners<'source> {
    Dense {
        fragment_edges: &'source [PersistentFragmentSemanticEdge],
        nested_stores: &'source [PersistentNestedStoreEdge],
    },
    Sparse {
        fragment_edges: &'source [(usize, PersistentFragmentSemanticEdge)],
        fragment_indices: &'source SemanticTable<usize, usize>,
        nested_stores: &'source [(usize, PersistentNestedStoreEdge)],
        nested_indices: &'source SemanticTable<usize, usize>,
    },
    Borrowed {
        fragment_edge: &'source dyn Fn(usize) -> Option<&'source PersistentFragmentSemanticEdge>,
        nested_store: &'source dyn Fn(usize) -> Option<&'source Arc<PersistentMapStore>>,
    },
}

#[derive(Clone, Copy)]
enum PreparedNestedStoreOwner<'source> {
    Edge(&'source PersistentNestedStoreEdge),
    Shared(&'source Arc<PersistentMapStore>),
}

impl<'source> PreparedNestedStoreOwner<'source> {
    fn store(self) -> &'source PersistentMapStore {
        match self {
            Self::Edge(edge) => edge.store(),
            Self::Shared(store) => store.as_ref(),
        }
    }

    fn clone_for_root(self) -> PersistentNestedStoreEdge {
        match self {
            Self::Edge(edge) => edge.clone_for_root(),
            Self::Shared(store) => PersistentNestedStoreEdge::from_shared(Arc::clone(store)),
        }
    }
}

impl<'source> PreparedSemanticSource<'source> {
    fn fragment_hash_child_borrowed(
        &self,
        node: ResidentMapHashNode<PreparedSemanticObject>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'source, PreparedSemanticObject>, PersistentMapRejection> {
        let Some((owner, resolved)) = self.fragment_hash_root(node.object())? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let backing = self.fragment_edge(owner)?.fragment_backing()?;
        match fragment_hash_child(backing, resolved, node, index)? {
            FragmentHashChild::Node(child) => Ok(ResidentMapHashChild::Node(child)),
            FragmentHashChild::Entry { key, value } => Ok(ResidentMapHashChild::Entry {
                key: self.fragment_word_value(owner, key)?,
                value: self.fragment_word_value(owner, value)?,
            }),
        }
    }

    fn fragment_hash_root(
        &self,
        object: PreparedSemanticObject,
    ) -> Result<Option<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot)>, PersistentMapRejection>
    {
        let PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) = object
        else {
            return Ok(None);
        };
        let resolved = *self
            .fragment_plan(owner)?
            .maps
            .get(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = self
            .fragment_plan(owner)?
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok((resolved.shape() == FragmentObjectShape::HamtMap
            && order.pair_count > PERSISTENT_FLAT_MAP_LIMIT)
            .then_some((owner, resolved)))
    }

    fn fragment_edge(
        &self,
        owner: SemanticFragmentOwnerLocus,
    ) -> Result<&'source PersistentFragmentSemanticEdge, PersistentMapRejection> {
        match &self.owners {
            PreparedSemanticOwners::Dense { fragment_edges, .. } => fragment_edges
                .get(owner.0)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
            PreparedSemanticOwners::Sparse {
                fragment_edges,
                fragment_indices,
                ..
            } => fragment_indices
                .get(&owner.0)
                .and_then(|index| fragment_edges.get(*index))
                .filter(|(ordinal, _)| *ordinal == owner.0)
                .map(|(_, edge)| edge)
                .ok_or(PersistentMapRejection::SemanticPlanBindingExpired),
            PreparedSemanticOwners::Borrowed { fragment_edge, .. } => {
                fragment_edge(owner.0).ok_or(PersistentMapRejection::SemanticPlanBindingExpired)
            }
        }
    }

    fn nested_store_edge(
        &self,
        store: usize,
    ) -> Result<PreparedNestedStoreOwner<'source>, PersistentMapRejection> {
        match &self.owners {
            PreparedSemanticOwners::Dense { nested_stores, .. } => nested_stores
                .get(store)
                .map(PreparedNestedStoreOwner::Edge)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
            PreparedSemanticOwners::Sparse {
                nested_stores,
                nested_indices,
                ..
            } => nested_indices
                .get(&store)
                .and_then(|index| nested_stores.get(*index))
                .filter(|(ordinal, _)| *ordinal == store)
                .map(|(_, edge)| edge)
                .map(PreparedNestedStoreOwner::Edge)
                .ok_or(PersistentMapRejection::SemanticPlanBindingExpired),
            PreparedSemanticOwners::Borrowed { nested_store, .. } => nested_store(store)
                .map(PreparedNestedStoreOwner::Shared)
                .ok_or(PersistentMapRejection::SemanticPlanBindingExpired),
        }
    }

    fn fragment_plan(
        &self,
        owner: SemanticFragmentOwnerLocus,
    ) -> Result<FragmentMapScheduleView<'source>, PersistentMapRejection> {
        let schedule = self
            .fragment_owner_schedule_indices
            .get(owner.0)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let plan = self
            .fragment_schedules
            .get(schedule)?
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if self.fragment_edge(owner)?.identity() != plan.identity {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        Ok(plan)
    }

    fn fragment_object_value(
        &self,
        owner: SemanticFragmentOwnerLocus,
        object: ResolvedFragmentRoot,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        if matches!(
            object.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) {
            if let Some(store) = self
                .fragment_map_store_overrides
                .and_then(|overrides| overrides.get(&(owner, object)))
                .copied()
            {
                self.require_available_store(store)?;
                return Ok(SemanticValue::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                )));
            }
            let map = self
                .fragment_plan(owner)?
                .map_index(object)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            return Ok(SemanticValue::Object(PreparedSemanticObject::Map(
                SemanticMapLocation::Fragment { owner, map },
            )));
        }
        let edge = self.fragment_edge(owner)?;
        match object.shape() {
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord => {
                Ok(SemanticValue::Object(PreparedSemanticObject::Fragment {
                    owner,
                    object,
                }))
            }
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                match edge.fragment_backing()?.numeric_projection(object)? {
                    FragmentNumericProjection::FloatBits(bits) => Ok(SemanticValue::Scalar(
                        SemanticScalar::Float(ExactFiniteFloat::from_bits(bits)?),
                    )),
                    FragmentNumericProjection::BigInt { sign, limbs } => Ok(SemanticValue::Scalar(
                        SemanticScalar::BigInt(CanonicalBigInt::from_fragment(sign, limbs)?),
                    )),
                }
            }
            FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => Ok(
                SemanticValue::Scalar(semantic_fragment_identity(edge, object)?),
            ),
            FragmentObjectShape::Resource => Ok(SemanticValue::Scalar(SemanticScalar::Resource(
                SemanticResourceIdentity::Fragment(edge.semantic_resource_identity(object)?),
            ))),
            FragmentObjectShape::MagicRef => {
                Ok(SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                    SemanticLocalIdentity::from_validated(edge.semantic_local_magic(object)?),
                )))
            }
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                let view = edge.semantic_binary_view(object)?;
                let family_matches = matches!(
                    (object.shape(), view.kind()),
                    (FragmentObjectShape::Binary, ObjectKind::Binary)
                        | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                );
                if !family_matches {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Fragment(view),
                )))
            }
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                unreachable!("map returned above")
            }
        }
    }

    fn fragment_word_value(
        &self,
        owner: SemanticFragmentOwnerLocus,
        word: FragmentStorageWord,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        match word.decode()? {
            DecodedFragmentStorageWord::Small(value) => Ok(SemanticValue::Scalar(
                SemanticScalar::Small(CanonicalSmall::new(value)?),
            )),
            DecodedFragmentStorageWord::Atom(index) => atom_registry::resolve(index)
                .map(|entry| SemanticValue::Scalar(SemanticScalar::Atom(entry.name())))
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index }),
            DecodedFragmentStorageWord::EmptyTuple => {
                Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
            }
            DecodedFragmentStorageWord::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            DecodedFragmentStorageWord::Local(reference) => self.fragment_object_value(
                owner,
                self.fragment_edge(owner)?
                    .fragment_backing()?
                    .resolve_reference(reference)?,
            ),
            DecodedFragmentStorageWord::Header(_) => {
                Err(PersistentMapRejection::InvalidFragmentWord)
            }
        }
    }

    fn require_available_store(&self, store: usize) -> Result<(), PersistentMapRejection> {
        if self
            .available_stores
            .is_some_and(|available| !available.get(store).copied().unwrap_or(false))
        {
            return Err(PersistentMapRejection::SemanticContract {
                message: "Store map was used before dependency sorting completed",
            });
        }
        Ok(())
    }

    fn nested_order(&self, store: usize) -> Result<NestedMapOrder, PersistentMapRejection> {
        self.require_available_store(store)?;
        self.nested_orders
            .get(store)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map order is absent",
            })
    }

    fn nested_root(
        &self,
        store: usize,
        index: usize,
        side: NestedRootSide,
    ) -> Result<&'source PersistentRoot, PersistentMapRejection> {
        let order = self.nested_order(store)?;
        if index >= order.len {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map index is outside order",
            });
        }
        let order_offset = order
            .order_start
            .checked_add(index)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let physical = *self.nested_order_indices.get(order_offset).ok_or(
            PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map physical index is absent",
            },
        )?;
        let checkpoint_offset = order
            .checkpoint_start
            .checked_add(physical)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let checkpoint = *self.nested_entry_checkpoints.get(checkpoint_offset).ok_or(
            PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map checkpoint is absent",
            },
        )?;
        let edge = self.nested_store_edge(store)?;
        let entry = edge
            .store()
            .map
            .entry_from_checkpoint(checkpoint)
            .map_err(|_| PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map checkpoint is invalid",
            })?;
        Ok(match side {
            NestedRootSide::Key => entry.key(),
            NestedRootSide::Value => entry.value(),
        })
    }

    fn persistent_root_value(
        &self,
        root: &'source PersistentRoot,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        match root.project()? {
            PersistentRootProjection::Inline(immediate) => Ok(immediate_value(immediate)),
            PersistentRootProjection::Fragment { resolved, .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let owner = self
                    .fragment_edge_indices
                    .get(&identity)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.fragment_object_value(SemanticFragmentOwnerLocus(owner), resolved)
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let identity = edge.identity();
                let store = self
                    .nested_store_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.require_available_store(store)?;
                Ok(SemanticValue::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                )))
            }
        }
    }

    pub(super) fn borrowed_map_store(
        &self,
        object: PreparedSemanticObject,
    ) -> Result<Option<&'source PersistentMapStore>, PersistentMapRejection> {
        match object {
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => {
                self.require_available_store(store)?;
                Ok(Some(self.nested_store_edge(store)?.store()))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn map_hash_entry_at_borrowed(
        &self,
        map: PreparedSemanticObject,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        let store = self
            .borrowed_map_store(map)?
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let node = path.resolve(
            store
                .semantic_hash_root_node()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
        )?;
        let Some(crate::otp_hamt::OtpHamtHashChild::Entry(entry)) = node.child(index) else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.persistent_root_value(match role {
            OtpHashEntryRole::Key => entry.key(),
            OtpHashEntryRole::Value => entry.value(),
        })
    }

    pub(super) fn root_value_borrowed(
        &self,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        match self.root {
            PreparedSemanticRoot::Inline(immediate) => Ok(immediate_value(immediate)),
            PreparedSemanticRoot::Object(object) => match object {
                PreparedSemanticObject::Fragment { owner, object } => {
                    self.fragment_object_value(owner, object)
                }
                PreparedSemanticObject::Map(_) => Ok(SemanticValue::Object(object)),
            },
        }
    }

    pub(super) fn object_header_borrowed(
        &self,
        object: PreparedSemanticObject,
    ) -> Result<SemanticObjectHeader<'source>, PersistentMapRejection> {
        match object {
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => {
                // Type and arity come from the immutable Store itself. A
                // child Store can be hashed through its typed HAMT before
                // its separate semantic field order is prepared.
                self.require_available_store(store)?;
                let len = self.nested_store_edge(store)?.store().len();
                Ok(SemanticObjectHeader::Map {
                    pair_count: len,
                    field_count: len
                        .checked_mul(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                })
            }
            PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) => {
                let order = self
                    .fragment_plan(owner)?
                    .order(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(SemanticObjectHeader::Map {
                    pair_count: order.pair_count,
                    field_count: order.field_count,
                })
            }
            PreparedSemanticObject::Fragment { owner, object } => {
                let backing = self.fragment_edge(owner)?.fragment_backing()?;
                match object.shape() {
                    FragmentObjectShape::Tuple => Ok(SemanticObjectHeader::Tuple {
                        arity: backing.object_fields(object)?.len(),
                    }),
                    FragmentObjectShape::Cons => Ok(SemanticObjectHeader::Cons),
                    FragmentObjectShape::Fun => fragment_fun_semantic_header(backing, object),
                    FragmentObjectShape::NativeRecord => {
                        let record = backing.native_record_projection(object)?;
                        Ok(SemanticObjectHeader::NativeRecord {
                            module: record.module_str(),
                            name: record.name_str(),
                            is_exported: record.is_exported,
                            field_count: record.field_count(),
                        })
                    }
                    _ => Err(PersistentMapRejection::InvalidFragmentProjection),
                }
            }
        }
    }

    pub(super) fn native_record_field_name_borrowed(
        &self,
        object: PreparedSemanticObject,
        index: usize,
    ) -> Result<&'source str, PersistentMapRejection> {
        let PreparedSemanticObject::Fragment { owner, object } = object else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.fragment_edge(owner)?
            .fragment_backing()?
            .native_record_projection(object)?
            .field_name_str(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn object_field_value_borrowed(
        &self,
        object: PreparedSemanticObject,
        index: usize,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        match object {
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => {
                let order = self.nested_order(store)?;
                let field_count = order
                    .len
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                if index >= field_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let (pair, side) = if index < order.len {
                    (index, NestedRootSide::Key)
                } else {
                    (index - order.len, NestedRootSide::Value)
                };
                self.persistent_root_value(self.nested_root(store, pair, side)?)
            }
            PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) => {
                let plan = self.fragment_plan(owner)?;
                let object = *plan
                    .maps
                    .get(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let order = plan
                    .order(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if index >= order.field_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let (pair, side) = if index < order.pair_count {
                    (index, 0_usize)
                } else {
                    (index - order.pair_count, 1_usize)
                };
                let (key, value) = plan.ordered_pair(self.fragment_edge(owner)?, object, pair)?;
                self.fragment_word_value(owner, if side == 0 { key } else { value })
            }
            PreparedSemanticObject::Fragment { owner, object } => {
                let backing = self.fragment_edge(owner)?.fragment_backing()?;
                let word = if object.shape() == FragmentObjectShape::NativeRecord {
                    backing
                        .native_record_projection(object)?
                        .value(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                } else {
                    *backing
                        .object_fields(object)?
                        .get(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                };
                self.fragment_word_value(owner, word)
            }
        }
    }

    /// Project one child under OTP loader exact-map ordering.
    ///
    /// Only Fragment-backed Flat maps differ from the ordinary semantic
    /// source. Store-backed HAMTs already expose the exact minimum-key order,
    /// while tuples, lists, records, and every descendant scalar retain the
    /// ordinary exact relation.
    pub(super) fn object_loader_field_value_borrowed(
        &self,
        object: PreparedSemanticObject,
        index: usize,
    ) -> Result<SemanticValue<'source, PreparedSemanticObject>, PersistentMapRejection> {
        let PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) = object
        else {
            return self.object_field_value_borrowed(object, index);
        };
        let plan = self.fragment_plan(owner)?;
        let map_object = *plan
            .maps
            .get(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if !self
            .fragment_edge(owner)?
            .uses_loader_flat_map_order(map_object)?
        {
            return self.object_field_value_borrowed(object, index);
        }
        let order = plan
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if index >= order.field_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let (pair, side) = if index < order.pair_count {
            (index, 0_usize)
        } else {
            (index - order.pair_count, 1_usize)
        };
        let physical = *plan
            .loader_pair_indices
            .get(
                order
                    .order_start
                    .checked_add(pair)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let (key, value) = self
            .fragment_edge(owner)?
            .fragment_backing()?
            .structural_map_projection(map_object)?
            .pair(physical)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        self.fragment_word_value(owner, if side == 0 { key } else { value })
    }

    /// Retain one exact value role from a semantically ordered map.
    ///
    /// The returned root is private to the map-value import transaction. It
    /// exposes no Store, Fragment owner, or semantic coordinate to callers.
    fn map_value_import_borrowed(
        &self,
        object: PreparedSemanticObject,
        pair: usize,
    ) -> Result<PersistentMapPairRoot, PersistentMapRejection> {
        match object {
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => Ok(self
                .nested_root(store, pair, NestedRootSide::Value)?
                .clone_for_map_pair_import()),
            PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) => {
                let plan = self.fragment_plan(owner)?;
                let map_object = *plan
                    .maps
                    .get(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let order = plan
                    .order(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if pair >= order.pair_count {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let (_, value) = plan.ordered_pair(self.fragment_edge(owner)?, map_object, pair)?;
                match value.decode()? {
                    DecodedFragmentStorageWord::Small(value) => Ok(PersistentMapPairRoot::Inline(
                        PortableImmediate::small(value)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
                    )),
                    DecodedFragmentStorageWord::Atom(index) => {
                        let atom = atom_registry::resolve(index)
                            .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?
                            .atom_index()
                            .atom()
                            .clone();
                        Ok(PersistentMapPairRoot::Inline(PortableImmediate::atom(atom)))
                    }
                    DecodedFragmentStorageWord::EmptyTuple => Ok(PersistentMapPairRoot::Inline(
                        PortableImmediate::empty_tuple(),
                    )),
                    DecodedFragmentStorageWord::Nil => {
                        Ok(PersistentMapPairRoot::Inline(PortableImmediate::nil()))
                    }
                    DecodedFragmentStorageWord::Local(reference) => {
                        let resolved = self
                            .fragment_edge(owner)?
                            .fragment_backing()?
                            .resolve_reference(reference)?;
                        if let Some(store) = self
                            .fragment_map_store_overrides
                            .and_then(|overrides| overrides.get(&(owner, resolved)))
                            .copied()
                        {
                            return Ok(PersistentMapPairRoot::NestedMap(
                                self.nested_store_edge(store)?.clone_for_root(),
                            ));
                        }
                        let root = self
                            .fragment_edge(owner)?
                            .select_semantic_child(resolved)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                        Ok(PersistentMapPairRoot::Fragment(root))
                    }
                    DecodedFragmentStorageWord::Header(_) => {
                        Err(PersistentMapRejection::InvalidFragmentWord)
                    }
                }
            }
            PreparedSemanticObject::Fragment { .. } => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }
}

impl<'source> ExactMapKeySemanticSource for PreparedSemanticSource<'source> {
    type Object = PreparedSemanticObject;

    fn root_value(&self) -> Result<SemanticValue<'source, Self::Object>, PersistentMapRejection> {
        self.root_value_borrowed()
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'source>, PersistentMapRejection> {
        self.object_header_borrowed(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&'source str, PersistentMapRejection> {
        self.native_record_field_name_borrowed(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'source, Self::Object>, PersistentMapRejection> {
        self.object_field_value_borrowed(object, index)
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        Ok(self.borrowed_map_store(object)?.and_then(|store| {
            (store.map.len() > 32)
                .then(|| store.map.hash_root_node())
                .flatten()
        }))
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        let Some((owner, resolved)) = self.fragment_hash_root(object)? else {
            return Ok(None);
        };
        let backing = self.fragment_edge(owner)?.fragment_backing()?;
        Ok(Some(fragment_hash_node(
            object, backing, resolved, [0; 16], 0,
        )?))
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        self.fragment_hash_child_borrowed(node, index)
    }

    fn map_hash_entry_value<'borrow>(
        &'borrow self,
        root: &'borrow PersistentRoot,
    ) -> Result<SemanticValue<'borrow, Self::Object>, PersistentMapRejection> {
        match root.project()? {
            PersistentRootProjection::Inline(immediate) => Ok(immediate_value(immediate)),
            PersistentRootProjection::Fragment { resolved, .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let owner = self
                    .fragment_edge_indices
                    .get(&identity)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.fragment_object_value(SemanticFragmentOwnerLocus(owner), resolved)
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let identity = edge.identity();
                let store = self
                    .nested_store_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.require_available_store(store)?;
                Ok(SemanticValue::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                )))
            }
        }
    }
    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.map_hash_entry_at_borrowed(map, path, index, role)
    }
}

impl<'root> PersistentRootSemanticSource<'root> {
    fn new(root: &'root PersistentRoot) -> Result<Self, PersistentMapRejection> {
        let projection = match root.project()? {
            PersistentRootProjection::Inline(immediate) => {
                PersistentSemanticProjection::Inline(immediate)
            }
            PersistentRootProjection::Fragment { backing, resolved } => {
                PersistentSemanticProjection::Fragment {
                    backing,
                    root: resolved,
                }
            }
            PersistentRootProjection::NestedMap => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        };
        Ok(Self {
            owner: Some(root),
            projection,
        })
    }

    #[cfg(test)]
    fn fragment_projection(backing: &'root FragmentBackingV1, root: ResolvedFragmentRoot) -> Self {
        Self {
            owner: None,
            projection: PersistentSemanticProjection::Fragment { backing, root },
        }
    }

    fn backing(&self) -> Result<&'root FragmentBackingV1, PersistentMapRejection> {
        match self.projection {
            PersistentSemanticProjection::Fragment { backing, .. } => Ok(backing),
            PersistentSemanticProjection::Inline(_) => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }

    fn fragment_value(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<SemanticValue<'root, ResolvedFragmentRoot>, PersistentMapRejection> {
        match resolved.shape() {
            FragmentObjectShape::Tuple
            | FragmentObjectShape::Cons
            | FragmentObjectShape::Fun
            | FragmentObjectShape::NativeRecord => Ok(SemanticValue::Object(resolved)),
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                match self.backing()?.numeric_projection(resolved)? {
                    FragmentNumericProjection::FloatBits(bits) => Ok(SemanticValue::Scalar(
                        SemanticScalar::Float(ExactFiniteFloat::from_bits(bits)?),
                    )),
                    FragmentNumericProjection::BigInt { sign, limbs } => Ok(SemanticValue::Scalar(
                        SemanticScalar::BigInt(CanonicalBigInt::from_fragment(sign, limbs)?),
                    )),
                }
            }
            FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => {
                if let Some(identity) = self
                    .owner
                    .and_then(|owner| owner.joined_external_identity_semantic(resolved))
                    .transpose()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .flatten()
                {
                    Ok(SemanticValue::Scalar(SemanticScalar::ExternalIdentity(
                        identity,
                    )))
                } else {
                    Ok(SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                        SemanticLocalIdentity::from_validated(
                            self.backing()?.identity_projection(resolved)?,
                        ),
                    )))
                }
            }
            FragmentObjectShape::Resource => {
                let resource = self
                    .owner
                    .and_then(|owner| owner.joined_resource_identity(resolved))
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(SemanticValue::Scalar(SemanticScalar::Resource(
                    SemanticResourceIdentity::Fragment(resource),
                )))
            }
            FragmentObjectShape::MagicRef => {
                let identity = self
                    .owner
                    .and_then(|owner| owner.joined_local_magic_identity(resolved))
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|rejection| match rejection {
                        JoinedFragmentLocalMagicIdentityRejection::ExternalIdentityProvenance => {
                            PersistentMapRejection::ExternalIdentityProvenance
                        }
                        JoinedFragmentLocalMagicIdentityRejection::Manifest(_)
                        | JoinedFragmentLocalMagicIdentityRejection::ForeignVm => {
                            PersistentMapRejection::InvalidFragmentProjection
                        }
                    })?;
                Ok(SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                    SemanticLocalIdentity::from_validated(identity.into_payload()),
                )))
            }
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                let view = self
                    .owner
                    .and_then(|owner| owner.joined_binary_semantic_view(resolved))
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let family_matches = matches!(
                    (resolved.shape(), view.kind()),
                    (FragmentObjectShape::Binary, ObjectKind::Binary)
                        | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                );
                if !family_matches {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Fragment(view),
                )))
            }
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }

    fn fragment_header(
        &self,
        object: ResolvedFragmentRoot,
    ) -> Result<SemanticObjectHeader<'root>, PersistentMapRejection> {
        let backing = self.backing()?;
        match object.shape() {
            FragmentObjectShape::Tuple => Ok(SemanticObjectHeader::Tuple {
                arity: backing.object_fields(object)?.len(),
            }),
            FragmentObjectShape::Cons => Ok(SemanticObjectHeader::Cons),
            FragmentObjectShape::Fun => fragment_fun_semantic_header(backing, object),
            FragmentObjectShape::NativeRecord => {
                let record = backing.native_record_projection(object)?;
                Ok(SemanticObjectHeader::NativeRecord {
                    module: record.module_str(),
                    name: record.name_str(),
                    is_exported: record.is_exported,
                    field_count: record.field_count(),
                })
            }
            FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
            FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Binary
            | FragmentObjectShape::BitBinary
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }

    fn fragment_field_value(
        &self,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<SemanticValue<'root, ResolvedFragmentRoot>, PersistentMapRejection> {
        let backing = self.backing()?;
        let field = if object.shape() == FragmentObjectShape::NativeRecord {
            backing
                .native_record_projection(object)?
                .value(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
        } else {
            *backing
                .object_fields(object)?
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
        };
        match field.decode()? {
            DecodedFragmentStorageWord::Small(value) => Ok(SemanticValue::Scalar(
                SemanticScalar::Small(CanonicalSmall::new(value)?),
            )),
            DecodedFragmentStorageWord::Atom(index) => atom_registry::resolve(index)
                .map(|entry| SemanticValue::Scalar(SemanticScalar::Atom(entry.name())))
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index }),
            DecodedFragmentStorageWord::EmptyTuple => {
                Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
            }
            DecodedFragmentStorageWord::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            DecodedFragmentStorageWord::Local(reference) => {
                self.fragment_value(backing.resolve_reference(reference)?)
            }
            DecodedFragmentStorageWord::Header(_) => {
                Err(PersistentMapRejection::InvalidFragmentWord)
            }
        }
    }
}

impl ExactMapKeySemanticSource for PersistentRootSemanticSource<'_> {
    type Object = ResolvedFragmentRoot;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match self.projection {
            PersistentSemanticProjection::Inline(immediate) => Ok(immediate_value(immediate)),
            PersistentSemanticProjection::Fragment { root, .. } => self.fragment_value(root),
        }
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        self.fragment_header(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        self.backing()?
            .native_record_projection(object)?
            .field_name_str(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.fragment_field_value(object, index)
    }
}

fn scalar_equal(left: &SemanticScalar<'_>, right: &SemanticScalar<'_>) -> bool {
    match (left, right) {
        (SemanticScalar::Small(left), SemanticScalar::Small(right)) => left == right,
        (SemanticScalar::BigInt(left), SemanticScalar::BigInt(right)) => left == right,
        (SemanticScalar::Float(left), SemanticScalar::Float(right)) => left == right,
        (SemanticScalar::Atom(left), SemanticScalar::Atom(right)) => left == right,
        (SemanticScalar::LocalIdentity(left), SemanticScalar::LocalIdentity(right)) => {
            left.rank() == right.rank() && left.compare_same_family(right) == Ordering::Equal
        }
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::ExternalIdentity(right)) => {
            compare_external_identities(left, right) == Ordering::Equal
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::CanonicalIdentity(right)) => {
            left.compare_same_family(right) == Ordering::Equal
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::LocalIdentity(right)) => {
            left.compare_local(right) == Ordering::Equal
        }
        (SemanticScalar::LocalIdentity(left), SemanticScalar::CanonicalIdentity(right)) => {
            right.compare_local(left) == Ordering::Equal
        }
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::CanonicalIdentity(right)) => {
            compare_external_to_canonical(left, right) == Ordering::Equal
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::ExternalIdentity(right)) => {
            compare_external_to_canonical(right, left) == Ordering::Equal
        }
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::LocalIdentity(right)) => {
            compare_external_to_local(left, right) == Ordering::Equal
        }
        (SemanticScalar::LocalIdentity(left), SemanticScalar::ExternalIdentity(right)) => {
            compare_external_to_local(right, left) == Ordering::Equal
        }
        (SemanticScalar::Resource(left), SemanticScalar::Resource(right)) => left.ptr_eq(*right),
        (SemanticScalar::Binary(left), SemanticScalar::Binary(right)) => {
            compare_binary_bits(*left, *right) == Ordering::Equal
        }
        (SemanticScalar::EmptyTuple, SemanticScalar::EmptyTuple) => true,
        (SemanticScalar::Nil, SemanticScalar::Nil) => true,
        _ => false,
    }
}

pub(super) fn compare_object_headers<Left, Right>(
    left_source: &Left,
    left_object: Left::Object,
    left: SemanticObjectHeader<'_>,
    right_source: &Right,
    right_object: Right::Object,
    right: SemanticObjectHeader<'_>,
) -> Result<Ordering, PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let rank = left.rank().cmp(&right.rank());
    if rank != Ordering::Equal {
        return Ok(rank);
    }
    match (left, right) {
        (
            SemanticObjectHeader::FunLocal {
                module: left_module,
                index: left_index,
                old_uniq: left_old_uniq,
                arity: _,
                env_count: left_env_count,
            },
            SemanticObjectHeader::FunLocal {
                module: right_module,
                index: right_index,
                old_uniq: right_old_uniq,
                arity: _,
                env_count: right_env_count,
            },
        ) => Ok(left_module
            .cmp(right_module)
            .then_with(|| left_index.cmp(&right_index))
            .then_with(|| left_old_uniq.cmp(&right_old_uniq))
            .then_with(|| left_env_count.cmp(&right_env_count))),
        (
            SemanticObjectHeader::FunExternal {
                module: left_module,
                function: left_function,
                arity: left_arity,
            },
            SemanticObjectHeader::FunExternal {
                module: right_module,
                function: right_function,
                arity: right_arity,
            },
        ) => Ok(left_module
            .cmp(right_module)
            .then_with(|| left_function.cmp(right_function))
            .then_with(|| left_arity.cmp(&right_arity))),
        (SemanticObjectHeader::FunLocal { .. }, SemanticObjectHeader::FunExternal { .. }) => {
            Ok(Ordering::Less)
        }
        (SemanticObjectHeader::FunExternal { .. }, SemanticObjectHeader::FunLocal { .. }) => {
            Ok(Ordering::Greater)
        }
        (
            SemanticObjectHeader::Tuple { arity: left },
            SemanticObjectHeader::Tuple { arity: right },
        ) => Ok(left.cmp(&right)),
        (SemanticObjectHeader::Cons, SemanticObjectHeader::Cons) => Ok(Ordering::Equal),
        (
            SemanticObjectHeader::NativeRecord {
                module: left_module,
                name: left_name,
                is_exported: left_exported,
                field_count: left_count,
            },
            SemanticObjectHeader::NativeRecord {
                module: right_module,
                name: right_name,
                is_exported: right_exported,
                field_count: right_count,
            },
        ) => {
            let metadata = left_module
                .cmp(right_module)
                .then_with(|| left_name.cmp(right_name))
                .then_with(|| left_exported.cmp(&right_exported))
                .then_with(|| left_count.cmp(&right_count));
            if metadata != Ordering::Equal {
                return Ok(metadata);
            }
            for index in 0..left_count {
                let field = left_source
                    .native_record_field_name(left_object, index)?
                    .cmp(right_source.native_record_field_name(right_object, index)?);
                if field != Ordering::Equal {
                    return Ok(field);
                }
            }
            Ok(Ordering::Equal)
        }
        (
            SemanticObjectHeader::Map {
                pair_count: left, ..
            },
            SemanticObjectHeader::Map {
                pair_count: right, ..
            },
        ) => Ok(left.cmp(&right)),
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

fn otp_hash_work(report: OtpHashReport) -> Result<SemanticWork, PersistentMapRejection> {
    Ok(SemanticWork {
        object_visits: usize_u64(report.unique_objects)?,
        field_visits: report.field_visits,
        mixer_finishes: 1,
        maximum_object_arity: usize_u64(report.maximum_object_arity)?,
        task_peak_len: usize_u64(report.task_peak_len)?,
        task_capacity: usize_u64(report.task_capacity)?,
        memo_peak_len: usize_u64(report.unique_objects)?,
        memo_capacity: usize_u64(report.visit_capacity)?,
        scratch_peak_known_payload_bytes: usize_u64(report.known_payload_bytes)?,
        hash_table_bucket_layout_unavailable: true,
        allocator_header_bytes_unavailable: true,
        ..SemanticWork::default()
    })
}

enum EqualityTask<'left, 'right, LeftObject, RightObject> {
    Values(
        SemanticValue<'left, LeftObject>,
        SemanticValue<'right, RightObject>,
        SemanticEquality,
    ),
    Finish(LeftObject, RightObject, SemanticEquality),
}

#[derive(Clone, Copy)]
enum EqualityVisit {
    Visiting,
    Done,
}

fn record_equality_scratch<LeftObject, RightObject>(
    work: &mut SemanticWork,
    stack: &Vec<EqualityTask<'_, '_, LeftObject, RightObject>>,
    stack_peak_len: usize,
    seen: &HashMap<(LeftObject, RightObject, SemanticEquality), EqualityVisit>,
    seen_peak_len: usize,
) -> Result<(), PersistentMapRejection> {
    work.equality_stack_peak_len = usize_u64(stack_peak_len)?;
    work.equality_stack_capacity = usize_u64(stack.capacity())?;
    work.equality_seen_peak_len = usize_u64(seen_peak_len)?;
    work.equality_seen_capacity = usize_u64(seen.capacity())?;
    work.scratch_peak_known_payload_bytes = payload_bytes(
        stack.capacity(),
        size_of::<EqualityTask<'_, '_, LeftObject, RightObject>>(),
    )?
    .checked_add(payload_bytes(
        seen.capacity(),
        size_of::<((LeftObject, RightObject, SemanticEquality), EqualityVisit)>(),
    )?)
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    work.hash_table_bucket_layout_unavailable = true;
    work.allocator_header_bytes_unavailable = true;
    Ok(())
}

fn exact_semantic_hash<Source>(
    routing: &FixedMapKeyState,
    source: &Source,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    if let Some(budget) = source.semantic_workspace_budget() {
        return exact_semantic_hash_using_budget(routing, source, budget);
    }
    let mut operation = PreparedSemanticOperation::new((routing, source));
    exact_semantic_hash_prepared(&mut operation)
}

fn exact_semantic_hash_prepared<Source>(
    operation: &mut PreparedSemanticOperation<(&FixedMapKeyState, &Source)>,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let routing = operation.prepared.0;
    let source = operation.prepared.1;
    exact_semantic_hash_using_budget(routing, source, &operation.budget)
}

fn exact_semantic_hash_using_budget<Source>(
    routing: &FixedMapKeyState,
    source: &Source,
    budget: &SemanticWorkspaceBudget,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    exact_semantic_value_hash_using_budget(routing, source, source.root_value()?, budget)
}

pub(in crate::execution_word) fn exact_semantic_value_hash_using_budget<'source, Source>(
    _routing: &FixedMapKeyState,
    source: &'source Source,
    root: SemanticValue<'source, Source::Object>,
    budget: &SemanticWorkspaceBudget,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let _scratch_charge = budget.scratch();
    let mut tasks = Vec::new();
    let mut visited = HashMap::new();
    let (hash, report) = otp_internal_hash_with_workspace(
        source,
        root,
        &mut tasks,
        &mut visited,
        true,
        Some(budget),
    )?;
    Ok((hash, otp_hash_work(report)?))
}

pub(in crate::execution_word) fn semantic_hash_prepared_operation<Source>(
    operation: &PreparedSemanticOperation<Source>,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    exact_semantic_hash_using_budget(&FixedMapKeyState, &operation.prepared, &operation.budget)
}

#[cfg(test)]
pub(in crate::execution_word) fn semantic_equal_prepared_operation<Left, Right>(
    operation: &PreparedSemanticOperation<(Left, Right)>,
    relation: SemanticEquality,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    semantic_kernel::semantic_equal_using_budget(
        &operation.prepared.0,
        &operation.prepared.1,
        relation,
        &operation.budget,
    )
}

pub(in crate::execution_word) fn semantic_compare_prepared_operation<Left, Right>(
    operation: &PreparedSemanticOperation<(Left, Right)>,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    exact_semantic_compare_using_budget(
        &operation.prepared.0,
        &operation.prepared.1,
        Some(&operation.budget),
    )
}

fn compare_reverse_limbs<L, R>(left: L, right: R) -> Ordering
where
    L: DoubleEndedIterator<Item = u64>,
    R: DoubleEndedIterator<Item = u64>,
{
    let mut left = left.rev();
    let mut right = right.rev();
    loop {
        match (left.next(), right.next()) {
            (Some(left), Some(right)) if left != right => return left.cmp(&right),
            (Some(_), Some(_)) => {}
            (None, None) => return Ordering::Equal,
            _ => unreachable!("validated equal-length bignum limbs"),
        }
    }
}

fn compare_num_fragment_limbs(
    mut number: impl DoubleEndedIterator<Item = u64>,
    fragment: FragmentBigIntLimbs<'_>,
) -> Ordering {
    let mut index = fragment.len();
    while index != 0 {
        index -= 1;
        let left = number
            .next_back()
            .expect("validated equal-length bignum limbs");
        let right = fragment
            .get(index)
            .expect("validated Fragment bignum limb index");
        if left != right {
            return left.cmp(&right);
        }
    }
    Ordering::Equal
}

fn compare_fragment_limbs(
    left: FragmentBigIntLimbs<'_>,
    right: FragmentBigIntLimbs<'_>,
) -> Ordering {
    let mut index = left.len();
    while index != 0 {
        index -= 1;
        let left = left.get(index).expect("validated Fragment bignum limb");
        let right = right.get(index).expect("validated Fragment bignum limb");
        if left != right {
            return left.cmp(&right);
        }
    }
    Ordering::Equal
}

fn compare_num_borrowed_limbs(
    mut number: impl DoubleEndedIterator<Item = u64>,
    limbs: &[u64],
) -> Ordering {
    for right in limbs.iter().rev().copied() {
        let left = number
            .next_back()
            .expect("validated equal-length bignum limbs");
        if left != right {
            return left.cmp(&right);
        }
    }
    Ordering::Equal
}

fn compare_fragment_borrowed_limbs(fragment: FragmentBigIntLimbs<'_>, limbs: &[u64]) -> Ordering {
    let mut index = limbs.len();
    while index != 0 {
        index -= 1;
        let left = fragment.get(index).expect("validated Fragment bignum limb");
        let right = limbs[index];
        if left != right {
            return left.cmp(&right);
        }
    }
    Ordering::Equal
}

fn compare_bigints(left: CanonicalBigInt<'_>, right: CanonicalBigInt<'_>) -> Ordering {
    match (left.negative(), right.negative()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (negative, _) => {
            let magnitude =
                left.limb_count()
                    .cmp(&right.limb_count())
                    .then_with(|| match (left, right) {
                        (CanonicalBigInt::NumBigInt(left), CanonicalBigInt::NumBigInt(right)) => {
                            compare_reverse_limbs(left.iter_u64_digits(), right.iter_u64_digits())
                        }
                        (
                            CanonicalBigInt::NumBigInt(left),
                            CanonicalBigInt::Fragment { limbs, .. },
                        ) => compare_num_fragment_limbs(left.iter_u64_digits(), limbs),
                        (
                            CanonicalBigInt::Fragment { limbs, .. },
                            CanonicalBigInt::NumBigInt(right),
                        ) => compare_num_fragment_limbs(right.iter_u64_digits(), limbs).reverse(),
                        (
                            CanonicalBigInt::Fragment { limbs: left, .. },
                            CanonicalBigInt::Fragment { limbs: right, .. },
                        ) => compare_fragment_limbs(left, right),
                        (
                            CanonicalBigInt::NumBigInt(left),
                            CanonicalBigInt::Borrowed { limbs: right, .. },
                        ) => compare_num_borrowed_limbs(left.iter_u64_digits(), right),
                        (
                            CanonicalBigInt::Borrowed { limbs: left, .. },
                            CanonicalBigInt::NumBigInt(right),
                        ) => compare_num_borrowed_limbs(right.iter_u64_digits(), left).reverse(),
                        (
                            CanonicalBigInt::Fragment { limbs: left, .. },
                            CanonicalBigInt::Borrowed { limbs: right, .. },
                        ) => compare_fragment_borrowed_limbs(left, right),
                        (
                            CanonicalBigInt::Borrowed { limbs: left, .. },
                            CanonicalBigInt::Fragment { limbs: right, .. },
                        ) => compare_fragment_borrowed_limbs(right, left).reverse(),
                        (
                            CanonicalBigInt::Borrowed { limbs: left, .. },
                            CanonicalBigInt::Borrowed { limbs: right, .. },
                        ) => left.iter().rev().cmp(right.iter().rev()),
                    });
            if negative {
                magnitude.reverse()
            } else {
                magnitude
            }
        }
    }
}

pub(in crate::execution_word) fn empty_tuple_header_order(
    header: SemanticObjectHeader<'_>,
) -> Result<Ordering, PersistentMapRejection> {
    match header {
        SemanticObjectHeader::Tuple { arity } => Ok(0_usize.cmp(&arity)),
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

pub(in crate::execution_word) fn scalar_rank(value: &SemanticScalar<'_>) -> u8 {
    match value {
        SemanticScalar::Small(_) | SemanticScalar::BigInt(_) => 0,
        SemanticScalar::Float(_) => 1,
        SemanticScalar::Atom(_) => 2,
        SemanticScalar::LocalIdentity(identity) => identity.rank(),
        SemanticScalar::ExternalIdentity(identity) => identity_rank(identity.kind()),
        SemanticScalar::CanonicalIdentity(identity) => identity.rank(),
        SemanticScalar::Resource(_) => 3,
        SemanticScalar::EmptyTuple => 7,
        SemanticScalar::Nil => 10,
        SemanticScalar::Binary(_) => 12,
    }
}

pub(in crate::execution_word) fn compare_scalars(
    left: &SemanticScalar<'_>,
    right: &SemanticScalar<'_>,
) -> Ordering {
    let rank = scalar_rank(left).cmp(&scalar_rank(right));
    if rank != Ordering::Equal {
        return rank;
    }
    match (left, right) {
        (SemanticScalar::Small(left), SemanticScalar::Small(right)) => left.0.cmp(&right.0),
        (SemanticScalar::BigInt(left), SemanticScalar::BigInt(right)) => {
            compare_bigints(*left, *right)
        }
        (SemanticScalar::Small(_), SemanticScalar::BigInt(right)) => {
            if right.negative() {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (SemanticScalar::BigInt(left), SemanticScalar::Small(_)) => {
            if left.negative() {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (SemanticScalar::Float(left), SemanticScalar::Float(right)) => {
            f64::from_bits(left.0).total_cmp(&f64::from_bits(right.0))
        }
        (SemanticScalar::Atom(left), SemanticScalar::Atom(right)) => left.cmp(right),
        (SemanticScalar::LocalIdentity(left), SemanticScalar::LocalIdentity(right)) => {
            left.compare_same_family(right)
        }
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::ExternalIdentity(right)) => {
            compare_external_identities(left, right)
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::CanonicalIdentity(right)) => {
            left.compare_same_family(right)
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::LocalIdentity(right)) => {
            left.compare_local(right)
        }
        (SemanticScalar::LocalIdentity(left), SemanticScalar::CanonicalIdentity(right)) => {
            right.compare_local(left).reverse()
        }
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::CanonicalIdentity(right)) => {
            compare_external_to_canonical(left, right)
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::ExternalIdentity(right)) => {
            compare_external_to_canonical(right, left).reverse()
        }
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::LocalIdentity(right)) => {
            compare_external_to_local(left, right)
        }
        (SemanticScalar::LocalIdentity(left), SemanticScalar::ExternalIdentity(right)) => {
            compare_external_to_local(right, left).reverse()
        }
        (
            SemanticScalar::LocalIdentity(SemanticLocalIdentity::Ref { .. }),
            SemanticScalar::Resource(_),
        ) => Ordering::Less,
        (SemanticScalar::ExternalIdentity(left), SemanticScalar::Resource(_))
            if left.kind() == ObjectKind::Ref =>
        {
            Ordering::Less
        }
        (SemanticScalar::CanonicalIdentity(left), SemanticScalar::Resource(_))
            if left.rank() == identity_rank(ObjectKind::Ref) =>
        {
            Ordering::Less
        }
        (
            SemanticScalar::Resource(_),
            SemanticScalar::LocalIdentity(SemanticLocalIdentity::Ref { .. }),
        ) => Ordering::Greater,
        (SemanticScalar::Resource(_), SemanticScalar::ExternalIdentity(right))
            if right.kind() == ObjectKind::Ref =>
        {
            Ordering::Greater
        }
        (SemanticScalar::Resource(_), SemanticScalar::CanonicalIdentity(right))
            if right.rank() == identity_rank(ObjectKind::Ref) =>
        {
            Ordering::Greater
        }
        (SemanticScalar::Resource(left), SemanticScalar::Resource(right)) => {
            if left.ptr_eq(*right) {
                Ordering::Equal
            } else {
                left.address().cmp(&right.address())
            }
        }
        (SemanticScalar::Binary(left), SemanticScalar::Binary(right)) => {
            compare_binary_bits(*left, *right)
        }
        (SemanticScalar::EmptyTuple, SemanticScalar::EmptyTuple) => Ordering::Equal,
        (SemanticScalar::Nil, SemanticScalar::Nil) => Ordering::Equal,
        _ => Ordering::Equal,
    }
}

fn exact_semantic_compare_using_budget<Left, Right>(
    left_source: &Left,
    right_source: &Right,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let roots = (left_source.root_value()?, right_source.root_value()?);
    if let (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) = &roots {
        return Ok((
            compare_scalars(left, right),
            SemanticWork {
                exact_comparisons: 1,
                hash_table_bucket_layout_unavailable: true,
                allocator_header_bytes_unavailable: true,
                ..SemanticWork::default()
            },
        ));
    }
    let mut operation_scratch = budget.map(SemanticWorkspaceBudget::scratch);
    enum CompareTask<'left, 'right, LeftObject, RightObject> {
        Values(
            SemanticValue<'left, LeftObject>,
            SemanticValue<'right, RightObject>,
        ),
        Finish(LeftObject, RightObject),
    }
    let mut work = SemanticWork::default();
    let mut stack = Vec::new();
    match operation_scratch.as_mut() {
        Some(scratch) => {
            scratch.reserve_vec(&mut stack, 1, true, "exact semantic compare tasks")?
        }
        None => reserve_semantic_vec(&mut stack, 1, true, "exact semantic compare tasks")?,
    }
    stack.push(CompareTask::Values(roots.0, roots.1));

    let mut seen = HashMap::<(Left::Object, Right::Object), EqualityVisit>::new();
    let mut stack_peak = stack.len();
    let mut seen_peak = 0_usize;
    let mut outcome = Ordering::Equal;
    while let Some(task) = stack.pop() {
        let CompareTask::Values(left, right) = task else {
            let CompareTask::Finish(left, right) = task else {
                unreachable!()
            };
            seen.insert((left, right), EqualityVisit::Done);
            continue;
        };
        work.exact_comparisons = work
            .exact_comparisons
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let left_header = match &left {
            SemanticValue::Scalar(_) => None,
            SemanticValue::Object(object) => Some(left_source.object_header(*object)?),
        };
        let right_header = match &right {
            SemanticValue::Scalar(_) => None,
            SemanticValue::Object(object) => Some(right_source.object_header(*object)?),
        };
        let left_rank = match (&left, left_header) {
            (SemanticValue::Scalar(scalar), None) => scalar_rank(scalar),
            (SemanticValue::Object(_), Some(header)) => header.rank(),
            _ => unreachable!(),
        };
        let right_rank = match (&right, right_header) {
            (SemanticValue::Scalar(scalar), None) => scalar_rank(scalar),
            (SemanticValue::Object(_), Some(header)) => header.rank(),
            _ => unreachable!(),
        };
        let rank = left_rank.cmp(&right_rank);
        if rank != Ordering::Equal {
            outcome = rank;
            break;
        }
        match (left, right) {
            (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) => {
                let order = compare_scalars(&left, &right);
                if order != Ordering::Equal {
                    outcome = order;
                    break;
                }
            }
            (SemanticValue::Object(left), SemanticValue::Object(right)) => {
                let left_header = left_header.expect("object has a projected header");
                let right_header = right_header.expect("object has a projected header");
                let header_order = compare_object_headers(
                    left_source,
                    left,
                    left_header,
                    right_source,
                    right,
                    right_header,
                )?;
                if header_order != Ordering::Equal {
                    outcome = header_order;
                    break;
                }
                match seen.get(&(left, right)) {
                    Some(EqualityVisit::Visiting) => {
                        return Err(PersistentMapRejection::CyclicFragmentGraph);
                    }
                    Some(EqualityVisit::Done) => continue,
                    None => {
                        match operation_scratch.as_mut() {
                            Some(scratch) => scratch.reserve_table(
                                &mut seen,
                                1,
                                "exact semantic compare visits",
                            )?,
                            None => reserve_semantic_table(
                                &mut seen,
                                1,
                                "exact semantic compare visits",
                            )?,
                        }
                        seen.insert((left, right), EqualityVisit::Visiting);
                    }
                }
                let left_arity = left_header.value_count();
                let right_arity = right_header.value_count();
                debug_assert_eq!(left_arity, right_arity);
                let additional = left_arity
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                match operation_scratch.as_mut() {
                    Some(scratch) => scratch.reserve_vec(
                        &mut stack,
                        additional,
                        false,
                        "exact semantic compare tasks",
                    )?,
                    None => reserve_semantic_vec(
                        &mut stack,
                        additional,
                        false,
                        "exact semantic compare tasks",
                    )?,
                }
                stack.push(CompareTask::Finish(left, right));
                for index in (0..left_arity).rev() {
                    stack.push(CompareTask::Values(
                        left_source.object_field_value(left, index)?,
                        right_source.object_field_value(right, index)?,
                    ));
                }
            }
            (SemanticValue::Scalar(SemanticScalar::EmptyTuple), SemanticValue::Object(_)) => {
                outcome = empty_tuple_header_order(right_header.expect("object has header"))?;
                if outcome != Ordering::Equal {
                    break;
                }
            }
            (SemanticValue::Object(_), SemanticValue::Scalar(SemanticScalar::EmptyTuple)) => {
                outcome =
                    empty_tuple_header_order(left_header.expect("object has header"))?.reverse();
                if outcome != Ordering::Equal {
                    break;
                }
            }
            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
        }
        stack_peak = stack_peak.max(stack.len());
        seen_peak = seen_peak.max(seen.len());
    }
    work.equality_stack_peak_len = usize_u64(stack_peak)?;
    work.equality_stack_capacity = usize_u64(stack.capacity())?;
    work.equality_seen_peak_len = usize_u64(seen_peak)?;
    work.equality_seen_capacity = usize_u64(seen.capacity())?;
    work.scratch_peak_known_payload_bytes = payload_bytes(
        stack.capacity(),
        size_of::<CompareTask<'_, '_, Left::Object, Right::Object>>(),
    )?
    .checked_add(payload_bytes(
        seen.capacity(),
        size_of::<((Left::Object, Right::Object), EqualityVisit)>(),
    )?)
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    work.hash_table_bucket_layout_unavailable = true;
    work.allocator_header_bytes_unavailable = true;
    Ok((outcome, work))
}

#[derive(Clone, Copy)]
enum OwnedSemanticValueLocus<Object> {
    Root,
    Child { object: Object, index: usize },
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticRoleProgress {
    Pending { work_charged: usize },
    Ready { work_charged: usize },
}

/// Retains only semantic child ordinals and an owner-qualified object locus.
/// Each resume reborrows the prepared source, validates one child, and leaves
/// the previous locus intact if that projection rejects.
struct OwnedSemanticRoleCursor {
    steps: std::collections::VecDeque<usize>,
    next_step: usize,
    locus: OwnedSemanticValueLocus<PreparedSemanticObject>,
}

impl OwnedSemanticRoleCursor {
    #[cfg(test)]
    fn new(steps: Box<[usize]>) -> Self {
        Self::new_deque(Vec::from(steps).into())
    }

    fn new_deque(steps: std::collections::VecDeque<usize>) -> Self {
        Self {
            steps,
            next_step: 0,
            locus: OwnedSemanticValueLocus::Root,
        }
    }

    fn resume(
        &mut self,
        source: &PreparedSemanticSource<'_>,
        work_budget: usize,
    ) -> Result<OwnedSemanticRoleProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic role selection needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            let Some(index) = self.steps.get(self.next_step).copied() else {
                return Ok(OwnedSemanticRoleProgress::Ready {
                    work_charged: charged,
                });
            };
            let SemanticValue::Object(object) =
                OwnedSemanticPairCursor::<PreparedSemanticObject>::value_at(source, self.locus)?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            source.object_field_value_borrowed(object, index)?;
            self.locus = OwnedSemanticValueLocus::Child { object, index };
            self.next_step += 1;
            charged += 1;
        }
        Ok(OwnedSemanticRoleProgress::Pending {
            work_charged: charged,
        })
    }

    fn selected(
        &self,
    ) -> Result<OwnedSemanticValueLocus<PreparedSemanticObject>, PersistentMapRejection> {
        if self.next_step != self.steps.len() {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic role selection is incomplete",
            });
        }
        Ok(self.locus)
    }
}

struct PreparedSemanticLocusSource<'borrow, 'source> {
    source: &'borrow PreparedSemanticSource<'source>,
    locus: OwnedSemanticValueLocus<PreparedSemanticObject>,
}

impl ExactMapKeySemanticSource for PreparedSemanticLocusSource<'_, '_> {
    type Object = PreparedSemanticObject;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        OwnedSemanticPairCursor::<PreparedSemanticObject>::value_at(self.source, self.locus)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        self.source.object_header_borrowed(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        self.source.native_record_field_name_borrowed(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.source.object_field_value_borrowed(object, index)
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        self.source.map_hash_node(object)
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.source.map_hash_entry_at(map, path, index, role)
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        self.source.resident_map_hash_node(object)
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        self.source.resident_map_hash_child(node, index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnedSemanticMapLookupProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Found {
        work_charged: usize,
    },
    Missing {
        work_charged: usize,
    },
}

/// An exact selected value retained independently of its comparison schedule.
/// A nested Store edge remains explicit until the selected value becomes its
/// canonical owned-term backing.
enum OwnedSemanticRetainedMapValue {
    Owned(OwnedTerm),
    Nested(PersistentNestedStoreEdge),
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
enum OwnedSemanticResultProjectionRejection {
    Detach(RegionSetFragmentDetachRejection),
    Root(RootResolutionRejection),
    Publish(OwnedTermPublicationRejection),
}

enum OwnedSemanticMapLookupFinishRejection {
    Lookup(PersistentMapRejection),
    Projection(OwnedSemanticResultProjectionRejection),
    AlreadyFinished,
}

impl OwnedSemanticRetainedMapValue {
    fn into_owned(
        self,
        lease: &SchedulerTermLease,
    ) -> Result<OwnedTerm, (Self, OwnedSemanticResultProjectionRejection)> {
        let edge = match self {
            Self::Owned(owned) => return Ok(owned),
            Self::Nested(edge) => edge,
        };
        let (fragment, _) = match seal_nested_store_owned_fragment(lease, &edge) {
            Ok(result) => result,
            Err(rejection) => {
                return Err((
                    Self::Nested(edge),
                    OwnedSemanticResultProjectionRejection::Detach(rejection),
                ));
            }
        };
        let detached = match fragment.into_detached_root(0) {
            Ok(detached) => detached,
            Err(rejection) => {
                return Err((
                    Self::Nested(edge),
                    OwnedSemanticResultProjectionRejection::Root(rejection),
                ));
            }
        };
        detached.into_owned().map_err(|rejection| {
            (
                Self::Nested(edge),
                OwnedSemanticResultProjectionRejection::Publish(rejection),
            )
        })
    }
}

/// Retains a map value's source-relative locus while the prepared source owns
/// every backing. Comparison of one candidate key can span many reductions;
/// allocation refusal leaves that candidate and its pair cursor intact.
struct OwnedSemanticMapLookupCursor {
    map: OwnedSemanticValueLocus<PreparedSemanticObject>,
    key: OwnedSemanticValueLocus<PreparedSemanticObject>,
    next_pair: usize,
    pair: OwnedSemanticPairCursor<PreparedSemanticObject>,
    found: Option<OwnedSemanticValueLocus<PreparedSemanticObject>>,
    missing: bool,
    retained: Option<OwnedSemanticRetainedMapValue>,
    finished: bool,
}

impl OwnedSemanticMapLookupCursor {
    fn new(
        map: OwnedSemanticValueLocus<PreparedSemanticObject>,
        key: OwnedSemanticValueLocus<PreparedSemanticObject>,
    ) -> Self {
        Self {
            map,
            key,
            next_pair: 0,
            pair: OwnedSemanticPairCursor::new(),
            found: None,
            missing: false,
            retained: None,
            finished: false,
        }
    }

    fn reserve_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.pair.reserve_capacity(required_tasks, required_seen)
    }

    fn selected_value(
        &self,
    ) -> Result<Option<OwnedSemanticValueLocus<PreparedSemanticObject>>, PersistentMapRejection>
    {
        if self.found.is_none() && !self.missing {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map lookup is incomplete",
            });
        }
        Ok(self.found)
    }

    fn retain_selected_value(
        &self,
        map_source: &PreparedSemanticSource<'_>,
    ) -> Result<Option<OwnedSemanticRetainedMapValue>, PersistentMapRejection> {
        if self.selected_value()?.is_none() {
            return Ok(None);
        }
        let SemanticValue::Object(map_object) =
            OwnedSemanticPairCursor::<PreparedSemanticObject>::value_at(map_source, self.map)?
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let retained = match map_source.map_value_import_borrowed(map_object, self.next_pair)? {
            PersistentMapPairRoot::Inline(immediate) => {
                OwnedSemanticRetainedMapValue::Owned(OwnedTerm {
                    storage: OwnedTermStorage::Inline(immediate),
                })
            }
            PersistentMapPairRoot::Fragment(root) => {
                OwnedSemanticRetainedMapValue::Owned(OwnedTerm {
                    storage: OwnedTermStorage::FragmentRoot(root),
                })
            }
            PersistentMapPairRoot::NestedMap(edge) => OwnedSemanticRetainedMapValue::Nested(edge),
        };
        Ok(Some(retained))
    }

    /// Transfers a completed lookup result once. A failed nested projection
    /// puts the exact retained Store edge back in this cursor for retry.
    fn finish_owned(
        &mut self,
        map_source: &PreparedSemanticSource<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Option<OwnedTerm>, OwnedSemanticMapLookupFinishRejection> {
        if self.finished {
            return Err(OwnedSemanticMapLookupFinishRejection::AlreadyFinished);
        }
        if self.missing {
            self.finished = true;
            return Ok(None);
        }
        if self.found.is_none() {
            return Err(OwnedSemanticMapLookupFinishRejection::Lookup(
                PersistentMapRejection::SemanticContract {
                    message: "owned semantic map lookup is incomplete",
                },
            ));
        }
        if self.retained.is_none() {
            self.retained = self
                .retain_selected_value(map_source)
                .map_err(OwnedSemanticMapLookupFinishRejection::Lookup)?;
        }
        let retained =
            self.retained
                .take()
                .ok_or(OwnedSemanticMapLookupFinishRejection::Lookup(
                    PersistentMapRejection::InvalidFragmentProjection,
                ))?;
        match retained.into_owned(lease) {
            Ok(owned) => {
                self.finished = true;
                Ok(Some(owned))
            }
            Err((source, rejection)) => {
                self.retained = Some(source);
                Err(OwnedSemanticMapLookupFinishRejection::Projection(rejection))
            }
        }
    }

    fn resume(
        &mut self,
        map_source: &PreparedSemanticSource<'_>,
        key_source: &PreparedSemanticSource<'_>,
        work_budget: usize,
    ) -> Result<OwnedSemanticMapLookupProgress, PersistentMapRejection> {
        if self.finished {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map lookup already finished",
            });
        }
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map lookup needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            if self.found.is_some() {
                return Ok(OwnedSemanticMapLookupProgress::Found {
                    work_charged: charged,
                });
            }
            if self.missing {
                return Ok(OwnedSemanticMapLookupProgress::Missing {
                    work_charged: charged,
                });
            }
            let SemanticValue::Object(map_object) =
                OwnedSemanticPairCursor::<PreparedSemanticObject>::value_at(map_source, self.map)?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            let SemanticObjectHeader::Map { pair_count, .. } =
                map_source.object_header_borrowed(map_object)?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            if self.next_pair == pair_count {
                self.missing = true;
                return Ok(OwnedSemanticMapLookupProgress::Missing {
                    work_charged: charged,
                });
            }
            let key_index = self.next_pair;
            let map_key = PreparedSemanticLocusSource {
                source: map_source,
                locus: OwnedSemanticValueLocus::Child {
                    object: map_object,
                    index: key_index,
                },
            };
            let requested_key = PreparedSemanticLocusSource {
                source: key_source,
                locus: self.key,
            };
            match self.pair.resume(&map_key, &requested_key, 1)? {
                OwnedSemanticPairProgress::Pending { work_charged } => {
                    charged += work_charged;
                }
                OwnedSemanticPairProgress::NeedCapacity {
                    work_charged,
                    required_tasks,
                    required_seen,
                } => {
                    return Ok(OwnedSemanticMapLookupProgress::NeedCapacity {
                        work_charged: charged + work_charged,
                        required_tasks,
                        required_seen,
                    });
                }
                OwnedSemanticPairProgress::Ready { ordering, .. } => {
                    if ordering == Ordering::Equal {
                        let value_index = pair_count
                            .checked_add(self.next_pair)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        map_source.object_field_value_borrowed(map_object, value_index)?;
                        self.found = Some(OwnedSemanticValueLocus::Child {
                            object: map_object,
                            index: value_index,
                        });
                        return Ok(OwnedSemanticMapLookupProgress::Found {
                            work_charged: charged + 1,
                        });
                    }
                    self.pair.reset_after_ready()?;
                    self.next_pair += 1;
                    charged += 1;
                }
            }
        }
        Ok(OwnedSemanticMapLookupProgress::Pending {
            work_charged: charged,
        })
    }
}

#[derive(Clone, Copy)]
enum OwnedSemanticPairTask<Object> {
    Values(
        OwnedSemanticValueLocus<Object>,
        OwnedSemanticValueLocus<Object>,
    ),
    Binary {
        left: OwnedSemanticValueLocus<Object>,
        right: OwnedSemanticValueLocus<Object>,
        start: u64,
    },
    BigInt {
        left: OwnedSemanticValueLocus<Object>,
        right: OwnedSemanticValueLocus<Object>,
        remaining: usize,
    },
    NativeFieldNames {
        left: Object,
        right: Object,
        next: usize,
        count: usize,
    },
    Expand {
        left: Object,
        right: Object,
        next: usize,
        count: usize,
    },
    Finish(Object, Object),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnedSemanticPairProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Ready {
        work_charged: usize,
        ordering: Ordering,
    },
}

/// A source-free comparator that retains only semantic object loci across
/// reductions. Both exact sources are borrowed afresh on every continuation;
/// no binary view, bigint limbs, or Fragment word survives a yield. This
/// remains private until all source families can supply bounded scalar and
/// nested Store schedules.
pub(super) struct OwnedSemanticPairCursor<Object> {
    tasks: Vec<OwnedSemanticPairTask<Object>>,
    seen: SemanticTable<(Object, Object), EqualityVisit>,
    started: bool,
    outcome: Option<Ordering>,
}

impl<Object: Copy + Eq + Hash> OwnedSemanticPairCursor<Object> {
    pub(super) fn new() -> Self {
        Self {
            tasks: Vec::new(),
            seen: SemanticTable::default(),
            started: false,
            outcome: None,
        }
    }

    pub(super) fn reset_after_ready(&mut self) -> Result<(), PersistentMapRejection> {
        if self.outcome.is_none() {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic pair reset before result",
            });
        }
        self.tasks.clear();
        self.seen.clear();
        self.started = false;
        self.outcome = None;
        Ok(())
    }

    pub(super) fn reserve_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required_tasks > self.tasks.len() {
            let additional = required_tasks - self.tasks.len();
            reserve_semantic_vec(
                &mut self.tasks,
                additional,
                false,
                "owned semantic pair tasks",
            )?;
        }
        if required_seen > self.seen.len() {
            let additional = required_seen - self.seen.len();
            reserve_semantic_table(&mut self.seen, additional, "owned semantic pair visits")?;
        }
        Ok(())
    }

    pub(super) fn reserve_capacity_with_limit(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
        known_payload_limit: usize,
    ) -> Result<(), PersistentMapRejection> {
        let budget = SemanticWorkspaceBudget::new(known_payload_limit);
        budget.commit_growth(
            0,
            self.tasks.capacity(),
            size_of::<OwnedSemanticPairTask<Object>>(),
        )?;
        budget.commit_growth(
            0,
            self.seen.capacity(),
            size_of::<((Object, Object), EqualityVisit)>(),
        )?;
        let mut scratch = budget.scratch();
        if required_tasks > self.tasks.len() {
            let additional = required_tasks - self.tasks.len();
            scratch.reserve_vec(
                &mut self.tasks,
                additional,
                false,
                "owned semantic pair tasks",
            )?;
        }
        if required_seen > self.seen.len() {
            let additional = required_seen - self.seen.len();
            scratch.reserve_table(&mut self.seen, additional, "owned semantic pair visits")?;
        }
        Ok(())
    }

    fn capacity_for(
        &self,
        required_tasks: usize,
        required_seen: usize,
        charged: usize,
    ) -> Option<OwnedSemanticPairProgress> {
        if self.tasks.capacity() < required_tasks || self.seen.capacity() < required_seen {
            Some(OwnedSemanticPairProgress::NeedCapacity {
                work_charged: charged,
                required_tasks,
                required_seen,
            })
        } else {
            None
        }
    }

    fn value_at<Source>(
        source: &Source,
        locus: OwnedSemanticValueLocus<Object>,
    ) -> Result<SemanticValue<'_, Object>, PersistentMapRejection>
    where
        Source: ExactMapKeySemanticSource<Object = Object>,
    {
        match locus {
            OwnedSemanticValueLocus::Root => source.root_value(),
            OwnedSemanticValueLocus::Child { object, index } => {
                source.object_field_value(object, index)
            }
        }
    }

    fn bigint_limb(
        bigint: CanonicalBigInt<'_>,
        index: usize,
    ) -> Result<u64, PersistentMapRejection> {
        match bigint {
            CanonicalBigInt::Fragment { limbs, .. } => limbs
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
            CanonicalBigInt::Borrowed { limbs, .. } => limbs
                .get(index)
                .copied()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection),
            CanonicalBigInt::NumBigInt(_) => Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic pair needs indexed NumBigInt limbs",
            }),
        }
    }

    pub(super) fn resume<Left, Right>(
        &mut self,
        left_source: &Left,
        right_source: &Right,
        work_budget: usize,
    ) -> Result<OwnedSemanticPairProgress, PersistentMapRejection>
    where
        Left: ExactMapKeySemanticSource<Object = Object>,
        Right: ExactMapKeySemanticSource<Object = Object>,
    {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic pair needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            if let Some(ordering) = self.outcome {
                return Ok(OwnedSemanticPairProgress::Ready {
                    work_charged: charged,
                    ordering,
                });
            }
            if !self.started {
                if let Some(progress) = self.capacity_for(1, 0, charged) {
                    return Ok(progress);
                }
                self.tasks.push(OwnedSemanticPairTask::Values(
                    OwnedSemanticValueLocus::Root,
                    OwnedSemanticValueLocus::Root,
                ));
                self.started = true;
                charged += 1;
                continue;
            }
            let Some(task) = self.tasks.last().copied() else {
                self.outcome = Some(Ordering::Equal);
                return Ok(OwnedSemanticPairProgress::Ready {
                    work_charged: charged,
                    ordering: Ordering::Equal,
                });
            };
            match task {
                OwnedSemanticPairTask::Values(left_locus, right_locus) => {
                    let left = Self::value_at(left_source, left_locus)?;
                    let right = Self::value_at(right_source, right_locus)?;
                    let left_header = match &left {
                        SemanticValue::Scalar(_) => None,
                        SemanticValue::Object(object) => Some(left_source.object_header(*object)?),
                    };
                    let right_header = match &right {
                        SemanticValue::Scalar(_) => None,
                        SemanticValue::Object(object) => Some(right_source.object_header(*object)?),
                    };
                    let left_rank = match (&left, left_header) {
                        (SemanticValue::Scalar(scalar), None) => scalar_rank(scalar),
                        (SemanticValue::Object(_), Some(header)) => header.rank(),
                        _ => unreachable!(),
                    };
                    let right_rank = match (&right, right_header) {
                        (SemanticValue::Scalar(scalar), None) => scalar_rank(scalar),
                        (SemanticValue::Object(_), Some(header)) => header.rank(),
                        _ => unreachable!(),
                    };
                    let rank = left_rank.cmp(&right_rank);
                    if rank != Ordering::Equal {
                        self.outcome = Some(rank);
                        charged += 1;
                        continue;
                    }
                    match (left, right) {
                        (
                            SemanticValue::Scalar(SemanticScalar::Binary(_)),
                            SemanticValue::Scalar(SemanticScalar::Binary(_)),
                        ) => {
                            *self.tasks.last_mut().expect("peeked task") =
                                OwnedSemanticPairTask::Binary {
                                    left: left_locus,
                                    right: right_locus,
                                    start: 0,
                                };
                        }
                        (
                            SemanticValue::Scalar(SemanticScalar::BigInt(left)),
                            SemanticValue::Scalar(SemanticScalar::BigInt(right)),
                        ) => {
                            let ordering = left.negative().cmp(&right.negative()).reverse();
                            let magnitude = left.limb_count().cmp(&right.limb_count());
                            let ordering = if ordering == Ordering::Equal {
                                if left.negative() {
                                    magnitude.reverse()
                                } else {
                                    magnitude
                                }
                            } else {
                                ordering
                            };
                            if ordering != Ordering::Equal {
                                self.outcome = Some(ordering);
                            } else {
                                *self.tasks.last_mut().expect("peeked task") =
                                    OwnedSemanticPairTask::BigInt {
                                        left: left_locus,
                                        right: right_locus,
                                        remaining: left.limb_count(),
                                    };
                            }
                        }
                        (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) => {
                            let ordering = compare_scalars(&left, &right);
                            if ordering != Ordering::Equal {
                                self.outcome = Some(ordering);
                            } else {
                                self.tasks.pop();
                            }
                        }
                        (SemanticValue::Object(left), SemanticValue::Object(right)) => {
                            let left_header = left_header.expect("object header");
                            let right_header = right_header.expect("object header");
                            let ordering = match (left_header, right_header) {
                                (
                                    SemanticObjectHeader::NativeRecord {
                                        module: left_module,
                                        name: left_name,
                                        is_exported: left_exported,
                                        field_count: left_count,
                                    },
                                    SemanticObjectHeader::NativeRecord {
                                        module: right_module,
                                        name: right_name,
                                        is_exported: right_exported,
                                        field_count: right_count,
                                    },
                                ) => left_module
                                    .cmp(right_module)
                                    .then_with(|| left_name.cmp(right_name))
                                    .then_with(|| left_exported.cmp(&right_exported))
                                    .then_with(|| left_count.cmp(&right_count)),
                                _ => compare_object_headers(
                                    left_source,
                                    left,
                                    left_header,
                                    right_source,
                                    right,
                                    right_header,
                                )?,
                            };
                            if ordering != Ordering::Equal {
                                self.outcome = Some(ordering);
                                charged += 1;
                                continue;
                            }
                            match self.seen.get(&(left, right)).copied() {
                                Some(EqualityVisit::Visiting) => {
                                    return Err(PersistentMapRejection::CyclicFragmentGraph);
                                }
                                Some(EqualityVisit::Done) => {
                                    self.tasks.pop();
                                }
                                None => {
                                    let required_seen = self
                                        .seen
                                        .len()
                                        .checked_add(1)
                                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                                    if let Some(progress) =
                                        self.capacity_for(self.tasks.len(), required_seen, charged)
                                    {
                                        return Ok(progress);
                                    }
                                    self.seen.insert((left, right), EqualityVisit::Visiting);
                                    *self.tasks.last_mut().expect("peeked task") = if matches!(
                                        left_header,
                                        SemanticObjectHeader::NativeRecord { .. }
                                    ) {
                                        OwnedSemanticPairTask::NativeFieldNames {
                                            left,
                                            right,
                                            next: 0,
                                            count: left_header.value_count(),
                                        }
                                    } else {
                                        OwnedSemanticPairTask::Expand {
                                            left,
                                            right,
                                            next: 0,
                                            count: left_header.value_count(),
                                        }
                                    };
                                }
                            }
                        }
                        (
                            SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                            SemanticValue::Object(_),
                        ) => {
                            let order =
                                empty_tuple_header_order(right_header.expect("object has header"))?;
                            self.tasks.pop();
                            if order != Ordering::Equal {
                                self.outcome = Some(order);
                            }
                        }
                        (
                            SemanticValue::Object(_),
                            SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                        ) => {
                            let order =
                                empty_tuple_header_order(left_header.expect("object has header"))?
                                    .reverse();
                            self.tasks.pop();
                            if order != Ordering::Equal {
                                self.outcome = Some(order);
                            }
                        }
                        _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
                    }
                    charged += 1;
                }
                OwnedSemanticPairTask::Binary { left, right, start } => {
                    let (
                        SemanticValue::Scalar(SemanticScalar::Binary(left_binary)),
                        SemanticValue::Scalar(SemanticScalar::Binary(right_binary)),
                    ) = (
                        Self::value_at(left_source, left)?,
                        Self::value_at(right_source, right)?,
                    )
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    let shared = left_binary.bit_len().min(right_binary.bit_len());
                    if start >= shared {
                        let ordering = left_binary.bit_len().cmp(&right_binary.bit_len());
                        if ordering == Ordering::Equal {
                            self.tasks.pop();
                        } else {
                            self.outcome = Some(ordering);
                        }
                    } else {
                        let (left_bits, left_width) = left_binary
                            .chunk_bits(start)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let (right_bits, right_width) = right_binary
                            .chunk_bits(start)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                        let width = left_width
                            .min(right_width)
                            .min(u8::try_from(shared - start).unwrap_or(64));
                        if width == 0 {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        }
                        let mask = u64::MAX << (64 - u32::from(width));
                        let ordering = (left_bits & mask).cmp(&(right_bits & mask));
                        if ordering != Ordering::Equal {
                            self.outcome = Some(ordering);
                        } else {
                            *self.tasks.last_mut().expect("peeked task") =
                                OwnedSemanticPairTask::Binary {
                                    left,
                                    right,
                                    start: start + u64::from(width),
                                };
                        }
                    }
                    charged += 1;
                }
                OwnedSemanticPairTask::BigInt {
                    left,
                    right,
                    remaining,
                } => {
                    if remaining == 0 {
                        self.tasks.pop();
                        charged += 1;
                        continue;
                    }
                    let (
                        SemanticValue::Scalar(SemanticScalar::BigInt(left_bigint)),
                        SemanticValue::Scalar(SemanticScalar::BigInt(right_bigint)),
                    ) = (
                        Self::value_at(left_source, left)?,
                        Self::value_at(right_source, right)?,
                    )
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    let index = remaining - 1;
                    let magnitude = Self::bigint_limb(left_bigint, index)?
                        .cmp(&Self::bigint_limb(right_bigint, index)?);
                    if magnitude != Ordering::Equal {
                        self.outcome = Some(if left_bigint.negative() {
                            magnitude.reverse()
                        } else {
                            magnitude
                        });
                    } else {
                        *self.tasks.last_mut().expect("peeked task") =
                            OwnedSemanticPairTask::BigInt {
                                left,
                                right,
                                remaining: index,
                            };
                    }
                    charged += 1;
                }
                OwnedSemanticPairTask::NativeFieldNames {
                    left,
                    right,
                    next,
                    count,
                } => {
                    if next == count {
                        *self.tasks.last_mut().expect("peeked task") =
                            OwnedSemanticPairTask::Expand {
                                left,
                                right,
                                next: 0,
                                count,
                            };
                    } else {
                        let ordering = left_source
                            .native_record_field_name(left, next)?
                            .cmp(right_source.native_record_field_name(right, next)?);
                        if ordering != Ordering::Equal {
                            self.outcome = Some(ordering);
                        } else {
                            *self.tasks.last_mut().expect("peeked task") =
                                OwnedSemanticPairTask::NativeFieldNames {
                                    left,
                                    right,
                                    next: next + 1,
                                    count,
                                };
                        }
                    }
                    charged += 1;
                }
                OwnedSemanticPairTask::Expand {
                    left,
                    right,
                    next,
                    count,
                } => {
                    if next == count {
                        *self.tasks.last_mut().expect("peeked task") =
                            OwnedSemanticPairTask::Finish(left, right);
                        charged += 1;
                        continue;
                    }
                    let required_tasks = self
                        .tasks
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    if let Some(progress) =
                        self.capacity_for(required_tasks, self.seen.len(), charged)
                    {
                        return Ok(progress);
                    }
                    *self.tasks.last_mut().expect("peeked task") = OwnedSemanticPairTask::Expand {
                        left,
                        right,
                        next: next + 1,
                        count,
                    };
                    self.tasks.push(OwnedSemanticPairTask::Values(
                        OwnedSemanticValueLocus::Child {
                            object: left,
                            index: next,
                        },
                        OwnedSemanticValueLocus::Child {
                            object: right,
                            index: next,
                        },
                    ));
                    charged += 1;
                }
                OwnedSemanticPairTask::Finish(left, right) => {
                    self.seen.insert((left, right), EqualityVisit::Done);
                    self.tasks.pop();
                    charged += 1;
                }
            }
        }
        Ok(OwnedSemanticPairProgress::Pending {
            work_charged: charged,
        })
    }
}

type SemanticTable<K, V> = HashMap<K, V, BuildHasherDefault<MapKeyHasher64>>;

// The canonical Fragment schedule retains only graph-control coordinates.
// Its owner can outlive the preparation scope, so each buffer retains the
// allocator captured at creation instead of consulting ambient context on drop.
type ScheduleVec<T> = ControlVec<T, OriginAllocator>;
type ScheduleBox<T> = ControlBox<[T], OriginAllocator>;
type ScheduleTable<K, V> =
    hashbrown::HashMap<K, V, BuildHasherDefault<MapKeyHasher64>, OriginAllocator>;

fn new_schedule_table<K, V>(allocator: &OriginAllocator) -> ScheduleTable<K, V> {
    hashbrown::HashMap::with_hasher_in(BuildHasherDefault::default(), allocator.clone())
}

/// Bound for the reusable semantic graph workspace only.
///
/// This is not a whole-operation or whole-Store allocation ceiling. Source
/// rows, kernel mutation/build allocations, and the ownerless Flat order
/// lineage remain separately fallible owners. Retained lineage payload is
/// reported by [`PersistentMapObservation`].
pub(super) const MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NestedRootSide {
    Key,
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NestedRootLocation {
    store: usize,
    checkpoint: OtpHamtCursorCheckpoint,
    side: NestedRootSide,
}

#[derive(Clone, Copy)]
struct NestedMapOrder {
    checkpoint_start: usize,
    order_start: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct NestedDependencyRange {
    start: usize,
    len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NestedVisitState {
    Unseen,
    Visiting,
    Done,
}

#[derive(Clone, Copy)]
struct NestedDfsFrame {
    store: usize,
    next_dependency: usize,
}

#[derive(Clone, Copy)]
enum PreparedPairTask {
    Roots,
    Fields {
        left: PreparedSemanticObject,
        right: PreparedSemanticObject,
        index: usize,
    },
    Objects(PreparedSemanticObject, PreparedSemanticObject),
    Finish(PreparedSemanticObject, PreparedSemanticObject),
}

fn checked_fragment_schedule_report_totals(
    totals: (u64, u64),
    report: &CanonicalFragmentMapScheduleReport,
) -> Result<(u64, u64), PersistentMapRejection> {
    Ok((
        totals
            .0
            .checked_add(report.retained_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
        totals
            .1
            .checked_add(report.retained_known_allocations)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
    ))
}

struct PersistentSemanticWorkspace {
    prepared_hash_tasks: Vec<OtpHashTask<PreparedSemanticObject>>,
    prepared_hash_visits: SemanticTable<PreparedSemanticObject, OtpHashVisit>,
    prepared_pair_tasks: Vec<PreparedPairTask>,
    prepared_pair_seen:
        SemanticTable<(PreparedSemanticObject, PreparedSemanticObject), EqualityVisit>,
    fragment_edges: Vec<PersistentFragmentSemanticEdge>,
    fragment_edge_indices: SemanticTable<UniqueFragmentIdentity, usize>,
    fragment_owner_schedule_indices: Vec<Option<usize>>,
    fragment_schedules: Vec<CanonicalFragmentMapSchedule>,
    fragment_schedule_report_totals: (u64, u64),
    fragment_schedule_indices: SemanticTable<UniqueFragmentIdentity, Option<usize>>,
    fragment_map_store_overrides:
        SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
    fragment_signature_identities: Vec<UniqueFragmentIdentity>,
    fragment_edge_clone_operations: u64,
    fragment_edge_peak: usize,
    fragment_schedule_builder_peak: u64,
    retain_fragment_schedules: bool,
    complete_literal_roots: bool,
    prepare_fragment_routes: bool,
    pending_fragment_overrides: Vec<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot, usize)>,
    prepared_fragment_store_payload_bytes: usize,
    nested_stores: Vec<PersistentNestedStoreEdge>,
    nested_store_indices: SemanticTable<PersistentNestedStoreIdentity, usize>,
    nested_plan_store_roots: Vec<usize>,
    nested_plan_store_reachable: Vec<bool>,
    nested_plan_reachability_stack: Vec<usize>,
    nested_orders: Vec<Option<NestedMapOrder>>,
    nested_dependency_ranges: Vec<NestedDependencyRange>,
    nested_dependencies: Vec<usize>,
    nested_visit_states: Vec<NestedVisitState>,
    nested_dfs_stack: Vec<NestedDfsFrame>,
    nested_postorder: Vec<usize>,
    nested_entry_checkpoints: Vec<OtpHamtCursorCheckpoint>,
    nested_order_indices: Vec<usize>,
    nested_current_order: Vec<usize>,
    nested_sort_scratch: Vec<usize>,
    nested_store_edge_clone_operations: u64,
    nested_store_edge_peak: usize,
    nested_operation_active: bool,
    accumulated: SemanticWork,
    allow_growth: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SemanticRootSignature {
    object_count: usize,
    max_object_arity: usize,
    fragment_backing_count: usize,
    fragment_identity_start: usize,
    fragment_identity_count: usize,
    nested_store_count: usize,
    nested_entry_count: usize,
    nested_dependency_count: usize,
    max_nested_map_len: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NestedSemanticBounds {
    fragment_owner_count: usize,
    store_count: usize,
    entry_count: usize,
    dependency_count: usize,
    max_map_len: usize,
}

impl Default for PersistentSemanticWorkspace {
    fn default() -> Self {
        Self {
            prepared_hash_tasks: Vec::new(),
            prepared_hash_visits: SemanticTable::default(),
            prepared_pair_tasks: Vec::new(),
            prepared_pair_seen: SemanticTable::default(),
            fragment_edges: Vec::new(),
            fragment_edge_indices: SemanticTable::default(),
            fragment_owner_schedule_indices: Vec::new(),
            fragment_schedules: Vec::new(),
            fragment_schedule_report_totals: (0, 0),
            fragment_schedule_indices: SemanticTable::default(),
            fragment_map_store_overrides: SemanticTable::default(),
            fragment_signature_identities: Vec::new(),
            fragment_edge_clone_operations: 0,
            fragment_edge_peak: 0,
            fragment_schedule_builder_peak: 0,
            retain_fragment_schedules: false,
            complete_literal_roots: false,
            prepare_fragment_routes: true,
            pending_fragment_overrides: Vec::new(),
            prepared_fragment_store_payload_bytes: 0,
            nested_stores: Vec::new(),
            nested_store_indices: SemanticTable::default(),
            nested_plan_store_roots: Vec::new(),
            nested_plan_store_reachable: Vec::new(),
            nested_plan_reachability_stack: Vec::new(),
            nested_orders: Vec::new(),
            nested_dependency_ranges: Vec::new(),
            nested_dependencies: Vec::new(),
            nested_visit_states: Vec::new(),
            nested_dfs_stack: Vec::new(),
            nested_postorder: Vec::new(),
            nested_entry_checkpoints: Vec::new(),
            nested_order_indices: Vec::new(),
            nested_current_order: Vec::new(),
            nested_sort_scratch: Vec::new(),
            nested_store_edge_clone_operations: 0,
            nested_store_edge_peak: 0,
            nested_operation_active: false,
            accumulated: SemanticWork::default(),
            allow_growth: true,
        }
    }
}

/// Original immutable selection before semantic scalarization.
/// The value borrows its forest; it owns no source or process root.
pub(super) enum PersistentLiteralProjection<'source> {
    Inline(&'source PortableImmediate),
    Immediate(FragmentStorageWord),
    Fragment {
        owner: usize,
        object: ResolvedFragmentRoot,
        /// Actual PersistentTermValue role before its source is unwrapped.
        inherited_literal: bool,
    },
    Store {
        store: usize,
    },
}

/// Immutable semantic plan retained beside activated or resident HAMT Stores.
///
/// One forest owns the exact Store cohort edges, canonical map order, and a
/// deduplicated topology census prepared before its descriptor can publish.
/// It exposes only the narrowed typed semantic source and cannot publish or
/// mutate a Store.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "evidence fields are read by tests; production consumers read only the outcome"
    )
)]
pub(super) struct PersistentSemanticForest {
    roots: Box<[PersistentRoot]>,
    cohort_census: PersistentSemanticRootCensus,
    fragment_edges: Box<[PersistentFragmentSemanticEdge]>,
    nested_stores: Box<[PersistentNestedStoreEdge]>,
    fragment_map_store_overrides:
        SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
    dense_nested_schedule: Option<PersistentDenseNestedSemanticSchedule>,
    plan: Arc<PersistentSemanticPlan>,
    retained_store_arc_edges: usize,
    retained_known_payload_bytes: usize,
}

struct PersistentDenseNestedSemanticSchedule {
    store_indices: SemanticTable<PersistentNestedStoreIdentity, usize>,
    orders: Box<[Option<NestedMapOrder>]>,
    entry_checkpoints: Box<[OtpHamtCursorCheckpoint]>,
    order_indices: Box<[usize]>,
    retained_known_payload_bytes: usize,
}

/// Payload-owner-free semantic coordinates retained across map-update yields.
///
/// Fragment and Store entries are weak allocation bindings. They prevent
/// control-block address reuse but retain no backing payload, map value,
/// manifest lease, or nested Store. This type deliberately exposes no upgrade
/// operation. The selected map-update binder must first validate its exact
/// source-role, generation, publication, route, and candidate receipt before
/// a purpose-local projection can reborrow one owner.
pub(super) struct PersistentSemanticPlan {
    fragment_bindings: Box<[PersistentFragmentSemanticWeakEdge]>,
    fragment_edge_indices: SemanticTable<UniqueFragmentIdentity, usize>,
    fragment_owner_schedule_indices: Box<[Option<usize>]>,
    fragment_schedules: Box<[CanonicalFragmentMapSchedule]>,
    nested_bindings: Box<[PersistentNestedStoreWeakEdge]>,
    nested_store_indices: SemanticTable<PersistentNestedStoreIdentity, usize>,
    nested_orders: Box<[Option<NestedMapOrder>]>,
    nested_entry_checkpoints: Box<[OtpHamtCursorCheckpoint]>,
    nested_order_indices: Box<[usize]>,
    weak_control_blocks: usize,
    retained_known_payload_bytes: usize,
}

/// Explicit accounting for the nonowning semantic-plan boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PersistentSemanticPlanObservation {
    pub(super) fragment_bindings: usize,
    pub(super) nested_store_bindings: usize,
    pub(super) nested_order_count: usize,
    pub(super) nested_entry_checkpoint_count: usize,
    pub(super) nested_order_index_count: usize,
    pub(super) weak_control_blocks: usize,
    pub(super) retained_known_payload_bytes: usize,
    pub(super) control_block_header_bytes_unavailable: bool,
    pub(super) hash_table_bucket_bytes_unavailable: bool,
    pub(super) allocator_header_bytes_unavailable: bool,
}

/// Call-local strong owners admitted from one exact current map candidate.
///
/// The vectors retain strong immutable owners for the current candidate across
/// bounded continuations. The map-update holder must clear the session before
/// changing candidates or publications and before every holder terminal. Only
/// roots reborrowed from the current immutable base route may populate the
/// session. Weak plan bindings validate allocation identity without minting
/// authority.
pub(super) struct PersistentSemanticPlanBindingSession {
    fragment_edges: Vec<(usize, PersistentFragmentSemanticEdge)>,
    fragment_indices: SemanticTable<usize, usize>,
    nested_stores: Vec<(usize, PersistentNestedStoreEdge)>,
    nested_indices: SemanticTable<usize, usize>,
}

/// The one owner family required by a blocked candidate semantic field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReachableSemanticBindingFamily {
    Fragment,
    NestedStore,
}

/// One inductively reachable child owner needed by an unchanged semantic task.
///
/// The receipt contains only plan ordinals and the exact parent Store field.
/// It retains no root, Store, Fragment, execution word, or publication owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReachableSemanticBindingNeed {
    parent_store: usize,
    parent_field: usize,
    family: ReachableSemanticBindingFamily,
    target_ordinal: usize,
}

impl ReachableSemanticBindingNeed {
    pub(super) const fn family(self) -> ReachableSemanticBindingFamily {
        self.family
    }

    pub(super) const fn matches_parent(self, object: PreparedSemanticObject, field: usize) -> bool {
        matches!(
            object,
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store))
                if store == self.parent_store && field == self.parent_field
        )
    }
}

/// Exact immutable base-Store route for one selected map-update hash.
///
/// The route owns its path-shared Store topology but exposes no key, value,
/// node, or persistent root outside this term-private module boundary.
pub(super) struct PersistentMapUpdateQueryRoute {
    route: OtpHamtQueryRoute<PersistentRoot, PersistentRoot>,
    vm: VmIdentityDomain,
    hamt_dynamic: bool,
}

pub(super) struct PersistentMapPreparedSelectedRemoval {
    prepared: OtpHamtPreparedSelectedRemoval<PersistentRoot, PersistentRoot>,
    vm: VmIdentityDomain,
}

impl PersistentMapUpdateQueryRoute {
    pub(super) fn candidate_count(&self) -> usize {
        self.route.candidate_count()
    }

    pub(super) fn route_depth(&self) -> usize {
        self.route.report().route_depth
    }

    pub(super) fn candidate_key(
        &self,
        candidate: usize,
    ) -> Result<&PersistentRoot, PersistentMapRejection> {
        self.route
            .candidate(candidate)
            .map_err(map_infallible_otp_hamt_error)?
            .map(|candidate| candidate.key())
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "map-update query candidate is absent",
            })
    }

    pub(super) fn candidate_value(
        &self,
        candidate: usize,
    ) -> Result<&PersistentRoot, PersistentMapRejection> {
        self.route
            .candidate(candidate)
            .map_err(map_infallible_otp_hamt_error)?
            .map(|candidate| candidate.value())
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "map-update query candidate is absent",
            })
    }

    /// Retain the value of this exact collision route for map selection.
    pub(super) fn candidate_value_import(
        &self,
        candidate: usize,
    ) -> Result<PersistentMapPairRoot, PersistentMapRejection> {
        Ok(self.candidate_value(candidate)?.clone_for_map_pair_import())
    }

    pub(super) fn try_prepare_selected_remove(
        self,
        candidate: usize,
    ) -> Result<PersistentMapPreparedSelectedRemoval, PersistentMapRejection> {
        if !self.hamt_dynamic {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "map-update removal requires dynamic HAMT lineage",
            });
        }
        let selected = self
            .route
            .select(candidate)
            .map_err(map_infallible_otp_hamt_error)?;
        let prepared = selected
            .try_prepare_remove()
            .map_err(|error| map_infallible_otp_hamt_error(error.into_parts().0))?;
        Ok(PersistentMapPreparedSelectedRemoval {
            prepared,
            vm: self.vm,
        })
    }
}

impl PersistentMapPreparedSelectedRemoval {
    pub(super) fn commit(self) -> PersistentMapStore {
        let removal = self.prepared.commit();
        PersistentMapStore {
            vm: self.vm,
            map: removal.map,
            order_lineage: PersistentMapOrderLineage::HamtDynamic,
        }
    }
}

fn map_infallible_otp_hamt_error(
    error: OtpHamtError<core::convert::Infallible>,
) -> PersistentMapRejection {
    match error {
        OtpHamtError::Semantic(never) => match never {},
        OtpHamtError::Storage(stage) => PersistentMapRejection::Storage { stage },
        OtpHamtError::SemanticContract(message) | OtpHamtError::Invariant(message) => {
            PersistentMapRejection::InvalidHamtInvariant { message }
        }
        OtpHamtError::DuplicateKey => PersistentMapRejection::DuplicateKey,
        OtpHamtError::MissingKey => PersistentMapRejection::MissingKey,
    }
}

impl PersistentSemanticPlanBindingSession {
    pub(super) fn new() -> Self {
        Self {
            fragment_edges: Vec::new(),
            fragment_indices: SemanticTable::default(),
            nested_stores: Vec::new(),
            nested_indices: SemanticTable::default(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.fragment_edges.clear();
        self.fragment_indices.clear();
        self.nested_stores.clear();
        self.nested_indices.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.fragment_edges.is_empty()
            && self.fragment_indices.is_empty()
            && self.nested_stores.is_empty()
            && self.nested_indices.is_empty()
    }

    #[cfg(test)]
    pub(super) fn bound_owner_count(&self) -> usize {
        self.fragment_edges.len() + self.nested_stores.len()
    }

    #[cfg(test)]
    pub(super) fn nested_family_is_capacity_full(&self) -> bool {
        self.nested_stores.len() == self.nested_stores.capacity()
            || self.nested_indices.len() == self.nested_indices.capacity()
    }

    pub(super) fn try_reserve_one_fragment(&mut self) -> Result<(), PersistentMapRejection> {
        if self.fragment_edges.len() == self.fragment_edges.capacity() {
            self.fragment_edges
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "map-update semantic Fragment bindings",
                })?;
        }
        if self.fragment_indices.len() == self.fragment_indices.capacity() {
            self.fragment_indices
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "map-update semantic Fragment binding index",
                })?;
        }
        Ok(())
    }

    pub(super) fn try_reserve_one_nested_store(&mut self) -> Result<(), PersistentMapRejection> {
        if self.nested_stores.len() == self.nested_stores.capacity() {
            self.nested_stores
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "map-update semantic Store bindings",
                })?;
        }
        if self.nested_indices.len() == self.nested_indices.capacity() {
            self.nested_indices
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "map-update semantic Store binding index",
                })?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn try_reserve_for_root(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<(), PersistentMapRejection> {
        match root.project()? {
            PersistentRootProjection::Inline(_) => Ok(()),
            PersistentRootProjection::Fragment { .. } => self.try_reserve_one_fragment(),
            PersistentRootProjection::NestedMap => self.try_reserve_one_nested_store(),
        }
    }

    pub(super) fn try_reserve_for_need(
        &mut self,
        need: ReachableSemanticBindingNeed,
    ) -> Result<(), PersistentMapRejection> {
        match need.family {
            ReachableSemanticBindingFamily::Fragment => self.try_reserve_one_fragment(),
            ReachableSemanticBindingFamily::NestedStore => self.try_reserve_one_nested_store(),
        }
    }

    pub(super) fn missing_capacity_for_root(
        &self,
        plan: &PersistentSemanticPlan,
        root: &PersistentRoot,
    ) -> Result<Option<ReachableSemanticBindingFamily>, PersistentMapRejection> {
        Ok(match root.project()? {
            PersistentRootProjection::Inline(_) => None,
            PersistentRootProjection::Fragment { .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let ordinal = plan
                    .fragment_edge_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                if self.fragment_indices.contains_key(&ordinal) {
                    None
                } else if self.fragment_edges.len() == self.fragment_edges.capacity()
                    || self.fragment_indices.len() == self.fragment_indices.capacity()
                {
                    Some(ReachableSemanticBindingFamily::Fragment)
                } else {
                    None
                }
            }
            PersistentRootProjection::NestedMap => {
                let identity = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .identity();
                let ordinal = plan
                    .nested_store_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                if self.nested_indices.contains_key(&ordinal) {
                    None
                } else if self.nested_stores.len() == self.nested_stores.capacity()
                    || self.nested_indices.len() == self.nested_indices.capacity()
                {
                    Some(ReachableSemanticBindingFamily::NestedStore)
                } else {
                    None
                }
            }
        })
    }

    pub(super) fn need_still_requires_capacity(&self, need: ReachableSemanticBindingNeed) -> bool {
        match need.family {
            ReachableSemanticBindingFamily::Fragment => {
                self.fragment_edges.len() == self.fragment_edges.capacity()
                    || self.fragment_indices.len() == self.fragment_indices.capacity()
            }
            ReachableSemanticBindingFamily::NestedStore => {
                self.nested_stores.len() == self.nested_stores.capacity()
                    || self.nested_indices.len() == self.nested_indices.capacity()
            }
        }
    }

    pub(super) fn try_reserve_family(
        &mut self,
        family: ReachableSemanticBindingFamily,
    ) -> Result<(), PersistentMapRejection> {
        match family {
            ReachableSemanticBindingFamily::Fragment => self.try_reserve_one_fragment(),
            ReachableSemanticBindingFamily::NestedStore => self.try_reserve_one_nested_store(),
        }
    }

    fn bound_nested_root<'source>(
        &'source self,
        plan: &PersistentSemanticPlan,
        store: usize,
        field: usize,
    ) -> Result<&'source PersistentRoot, PersistentMapRejection> {
        let order = plan
            .nested_orders
            .get(store)
            .copied()
            .flatten()
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        let field_count = order
            .len
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if field >= field_count {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "semantic binding parent field is outside the Store map",
            });
        }
        let (pair, side) = if field < order.len {
            (field, NestedRootSide::Key)
        } else {
            (field - order.len, NestedRootSide::Value)
        };
        let physical = *plan
            .nested_order_indices
            .get(
                order
                    .order_start
                    .checked_add(pair)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        let checkpoint = *plan
            .nested_entry_checkpoints
            .get(
                order
                    .checkpoint_start
                    .checked_add(physical)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        let edge = self
            .nested_indices
            .get(&store)
            .and_then(|index| self.nested_stores.get(*index))
            .filter(|(ordinal, _)| *ordinal == store)
            .map(|(_, edge)| edge)
            .ok_or(PersistentMapRejection::SemanticPlanBindingExpired)?;
        let entry = edge
            .store()
            .map
            .entry_from_checkpoint(checkpoint)
            .map_err(|_| PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        Ok(match side {
            NestedRootSide::Key => entry.key(),
            NestedRootSide::Value => entry.value(),
        })
    }

    pub(super) fn binding_need_for_child(
        &self,
        plan: &PersistentSemanticPlan,
        object: PreparedSemanticObject,
        field: usize,
    ) -> Result<Option<ReachableSemanticBindingNeed>, PersistentMapRejection> {
        let PreparedSemanticObject::Map(SemanticMapLocation::Store(parent_store)) = object else {
            return Ok(None);
        };
        let root = self.bound_nested_root(plan, parent_store, field)?;
        let (family, target_ordinal, already_bound) = match root.project()? {
            PersistentRootProjection::Inline(_) => return Ok(None),
            PersistentRootProjection::Fragment { .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let ordinal = plan
                    .fragment_edge_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                (
                    ReachableSemanticBindingFamily::Fragment,
                    ordinal,
                    self.fragment_indices.contains_key(&ordinal),
                )
            }
            PersistentRootProjection::NestedMap => {
                let identity = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .identity();
                let ordinal = plan
                    .nested_store_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                (
                    ReachableSemanticBindingFamily::NestedStore,
                    ordinal,
                    self.nested_indices.contains_key(&ordinal),
                )
            }
        };
        Ok((!already_bound).then_some(ReachableSemanticBindingNeed {
            parent_store,
            parent_field: field,
            family,
            target_ordinal,
        }))
    }

    pub(super) fn bind_need_no_growth(
        &mut self,
        plan: &PersistentSemanticPlan,
        need: ReachableSemanticBindingNeed,
    ) -> Result<(), PersistentMapRejection> {
        let root = self
            .bound_nested_root(plan, need.parent_store, need.parent_field)?
            .clone();
        let matches = match (need.family, root.project()?) {
            (
                ReachableSemanticBindingFamily::Fragment,
                PersistentRootProjection::Fragment { .. },
            ) => {
                root.fragment_storage_identity()
                    .and_then(|identity| plan.fragment_edge_indices.get(&identity).copied())
                    == Some(need.target_ordinal)
            }
            (ReachableSemanticBindingFamily::NestedStore, PersistentRootProjection::NestedMap) => {
                root.nested_store_edge()
                    .and_then(|edge| plan.nested_store_indices.get(&edge.identity()).copied())
                    == Some(need.target_ordinal)
            }
            _ => false,
        };
        if !matches {
            return Err(PersistentMapRejection::SemanticPlanIdentityMismatch);
        }
        self.bind_root_no_growth(plan, &root)
    }

    pub(super) fn bind_root_no_growth(
        &mut self,
        plan: &PersistentSemanticPlan,
        root: &PersistentRoot,
    ) -> Result<(), PersistentMapRejection> {
        match root.project()? {
            PersistentRootProjection::Inline(_) => Ok(()),
            PersistentRootProjection::Fragment { .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let ordinal = plan
                    .fragment_edge_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                if self.fragment_indices.contains_key(&ordinal) {
                    return Ok(());
                }
                if self.fragment_edges.len() == self.fragment_edges.capacity()
                    || self.fragment_indices.len() == self.fragment_indices.capacity()
                {
                    return Err(PersistentMapRejection::SemanticContract {
                        message: "map-update Fragment binding capacity was not reserved",
                    });
                }
                let edge = root
                    .clone_fragment_for_semantic_operation()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if plan
                    .fragment_bindings
                    .get(ordinal)
                    .is_none_or(|binding| !binding.matches_semantic_owner(&edge))
                {
                    return Err(PersistentMapRejection::SemanticPlanBindingExpired);
                }
                let index = self.fragment_edges.len();
                self.fragment_edges.push((ordinal, edge));
                if self.fragment_indices.insert(ordinal, index).is_some() {
                    return Err(PersistentMapRejection::SemanticPlanIdentityMismatch);
                }
                Ok(())
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let ordinal = plan
                    .nested_store_indices
                    .get(&edge.identity())
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                if self.nested_indices.contains_key(&ordinal) {
                    return Ok(());
                }
                if self.nested_stores.len() == self.nested_stores.capacity()
                    || self.nested_indices.len() == self.nested_indices.capacity()
                {
                    return Err(PersistentMapRejection::SemanticContract {
                        message: "map-update Store binding capacity was not reserved",
                    });
                }
                let edge = edge.clone_for_semantic_operation();
                if plan
                    .nested_bindings
                    .get(ordinal)
                    .is_none_or(|binding| !binding.matches_semantic_owner(&edge))
                {
                    return Err(PersistentMapRejection::SemanticPlanBindingExpired);
                }
                let index = self.nested_stores.len();
                self.nested_stores.push((ordinal, edge));
                if self.nested_indices.insert(ordinal, index).is_some() {
                    return Err(PersistentMapRejection::SemanticPlanIdentityMismatch);
                }
                Ok(())
            }
        }
    }

    pub(super) fn prepared_source<'source>(
        &'source self,
        plan: &'source PersistentSemanticPlan,
        root: &'source PersistentRoot,
    ) -> Result<PreparedSemanticSource<'source>, PersistentMapRejection> {
        let prepared_root = match root.project()? {
            PersistentRootProjection::Inline(immediate) => PreparedSemanticRoot::Inline(immediate),
            PersistentRootProjection::Fragment { resolved, .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let owner = plan
                    .fragment_edge_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                if !self.fragment_indices.contains_key(&owner) {
                    return Err(PersistentMapRejection::SemanticPlanBindingExpired);
                }
                PreparedSemanticRoot::Object(PreparedSemanticObject::Fragment {
                    owner: SemanticFragmentOwnerLocus(owner),
                    object: resolved,
                })
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let store = plan
                    .nested_store_indices
                    .get(&edge.identity())
                    .copied()
                    .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
                if !self.nested_indices.contains_key(&store) {
                    return Err(PersistentMapRejection::SemanticPlanBindingExpired);
                }
                PreparedSemanticRoot::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                ))
            }
        };
        Ok(PreparedSemanticSource {
            root: prepared_root,
            owners: PreparedSemanticOwners::Sparse {
                fragment_edges: &self.fragment_edges,
                fragment_indices: &self.fragment_indices,
                nested_stores: &self.nested_stores,
                nested_indices: &self.nested_indices,
            },
            fragment_edge_indices: PreparedFragmentOwnerIndices::Canonical(
                &plan.fragment_edge_indices,
            ),
            fragment_owner_schedule_indices: PreparedFragmentScheduleIndices::Canonical(
                &plan.fragment_owner_schedule_indices,
            ),
            fragment_schedules: PreparedFragmentSchedules::Canonical(&plan.fragment_schedules),
            fragment_map_store_overrides: None,
            available_stores: None,
            nested_store_indices: &plan.nested_store_indices,
            nested_orders: PreparedNestedOrders::Canonical(&plan.nested_orders),
            nested_entry_checkpoints: &plan.nested_entry_checkpoints,
            nested_order_indices: &plan.nested_order_indices,
        })
    }
}

type FinishedPersistentSemanticPlan = (
    Arc<PersistentSemanticPlan>,
    Box<[PersistentFragmentSemanticEdge]>,
    Box<[PersistentNestedStoreEdge]>,
    Option<PersistentDenseNestedSemanticSchedule>,
);

impl PersistentSemanticPlan {
    fn finish(
        workspace: &mut PersistentSemanticWorkspace,
        budget: &SemanticWorkspaceBudget,
    ) -> Result<FinishedPersistentSemanticPlan, PersistentMapRejection> {
        let mut fragment_bindings = Vec::new();
        budget.reserve_vec(
            &mut fragment_bindings,
            workspace.fragment_edges.len(),
            true,
            "semantic-plan Fragment weak bindings",
        )?;
        fragment_bindings.extend(
            workspace
                .fragment_edges
                .iter()
                .map(PersistentFragmentSemanticEdge::downgrade_for_plan),
        );
        let split_dense_nested_schedule = workspace
            .nested_plan_store_reachable
            .iter()
            .any(|reachable| !reachable);
        let plan_nested_store_count = workspace
            .nested_plan_store_reachable
            .iter()
            .filter(|reachable| **reachable)
            .count();
        let mut nested_bindings = Vec::new();
        budget.reserve_vec(
            &mut nested_bindings,
            plan_nested_store_count,
            true,
            "semantic-plan nested Store weak bindings",
        )?;
        for (store, reachable) in workspace
            .nested_stores
            .iter()
            .zip(&workspace.nested_plan_store_reachable)
        {
            if *reachable {
                nested_bindings.push(store.downgrade_for_semantic_plan());
            }
        }

        let mut plan_nested_store_indices = SemanticTable::default();
        let mut plan_nested_orders = Vec::new();
        let mut plan_nested_entry_checkpoints = Vec::new();
        let mut plan_nested_order_indices = Vec::new();
        if split_dense_nested_schedule {
            budget.reserve_table(
                &mut plan_nested_store_indices,
                plan_nested_store_count,
                "semantic-plan filtered Store identity index",
            )?;
            budget.reserve_vec(
                &mut plan_nested_orders,
                plan_nested_store_count,
                true,
                "semantic-plan filtered Store order ranges",
            )?;
            let plan_nested_entry_count = workspace
                .nested_orders
                .iter()
                .zip(&workspace.nested_plan_store_reachable)
                .try_fold(0_usize, |total, (order, reachable)| {
                    if !reachable {
                        return Ok(total);
                    }
                    total
                        .checked_add(
                            order
                                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                                    message: "reachable semantic-plan Store order is absent",
                                })?
                                .len,
                        )
                        .ok_or(PersistentMapRejection::CounterOverflow)
                })?;
            budget.reserve_vec(
                &mut plan_nested_entry_checkpoints,
                plan_nested_entry_count,
                true,
                "semantic-plan filtered Store checkpoints",
            )?;
            budget.reserve_vec(
                &mut plan_nested_order_indices,
                plan_nested_entry_count,
                true,
                "semantic-plan filtered Store order indices",
            )?;
            for (old_store, reachable) in workspace
                .nested_plan_store_reachable
                .iter()
                .copied()
                .enumerate()
            {
                if !reachable {
                    continue;
                }
                let edge = workspace.nested_stores.get(old_store).ok_or(
                    PersistentMapRejection::InvalidHamtInvariant {
                        message: "reachable semantic-plan Store owner is absent",
                    },
                )?;
                let order = workspace
                    .nested_orders
                    .get(old_store)
                    .copied()
                    .flatten()
                    .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                        message: "reachable semantic-plan Store order is absent",
                    })?;
                let checkpoint_end = order
                    .checkpoint_start
                    .checked_add(order.len)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let order_end = order
                    .order_start
                    .checked_add(order.len)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let checkpoint_start = plan_nested_entry_checkpoints.len();
                let order_start = plan_nested_order_indices.len();
                plan_nested_entry_checkpoints.extend_from_slice(
                    workspace
                        .nested_entry_checkpoints
                        .get(order.checkpoint_start..checkpoint_end)
                        .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                            message: "reachable semantic-plan Store checkpoints are absent",
                        })?,
                );
                plan_nested_order_indices.extend_from_slice(
                    workspace
                        .nested_order_indices
                        .get(order.order_start..order_end)
                        .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                            message: "reachable semantic-plan Store order indices are absent",
                        })?,
                );
                let new_store = plan_nested_orders.len();
                plan_nested_orders.push(Some(NestedMapOrder {
                    checkpoint_start,
                    order_start,
                    len: order.len,
                }));
                if plan_nested_store_indices
                    .insert(edge.identity(), new_store)
                    .is_some()
                {
                    return Err(PersistentMapRejection::InvalidHamtInvariant {
                        message: "semantic-plan Store identity was filtered twice",
                    });
                }
            }
        } else {
            plan_nested_store_indices = core::mem::take(&mut workspace.nested_store_indices);
            plan_nested_orders = core::mem::take(&mut workspace.nested_orders);
            plan_nested_entry_checkpoints =
                core::mem::take(&mut workspace.nested_entry_checkpoints);
            plan_nested_order_indices = core::mem::take(&mut workspace.nested_order_indices);
        }

        let fragment_edges = finish_semantic_exact_box(
            core::mem::take(&mut workspace.fragment_edges),
            "semantic-forest Fragment owner box",
            Some(budget),
        )?;
        let nested_stores = finish_semantic_exact_box(
            core::mem::take(&mut workspace.nested_stores),
            "semantic-forest nested Store owner box",
            Some(budget),
        )?;
        let fragment_bindings = finish_semantic_exact_box(
            fragment_bindings,
            "semantic-plan Fragment weak binding box",
            Some(budget),
        )?;
        let nested_bindings = finish_semantic_exact_box(
            nested_bindings,
            "semantic-plan nested Store weak binding box",
            Some(budget),
        )?;
        let fragment_owner_schedule_indices = finish_semantic_exact_box(
            core::mem::take(&mut workspace.fragment_owner_schedule_indices),
            "semantic-plan Fragment schedule index box",
            Some(budget),
        )?;
        let fragment_schedules = core::mem::take(&mut workspace.fragment_schedules);
        workspace.fragment_schedule_report_totals = (0, 0);
        let fragment_schedules = finish_semantic_exact_box(
            fragment_schedules,
            "semantic-plan Fragment schedule box",
            Some(budget),
        )?;
        let nested_orders = finish_semantic_exact_box(
            plan_nested_orders,
            "semantic-plan nested order box",
            Some(budget),
        )?;
        let nested_entry_checkpoints = finish_semantic_exact_box(
            plan_nested_entry_checkpoints,
            "semantic-plan nested checkpoint box",
            Some(budget),
        )?;
        let nested_order_indices = finish_semantic_exact_box(
            plan_nested_order_indices,
            "semantic-plan nested order index box",
            Some(budget),
        )?;
        let dense_nested_schedule = if split_dense_nested_schedule {
            let store_indices = core::mem::take(&mut workspace.nested_store_indices);
            let orders = finish_semantic_exact_box(
                core::mem::take(&mut workspace.nested_orders),
                "semantic-forest dense nested order box",
                Some(budget),
            )?;
            let entry_checkpoints = finish_semantic_exact_box(
                core::mem::take(&mut workspace.nested_entry_checkpoints),
                "semantic-forest dense nested checkpoint box",
                Some(budget),
            )?;
            let order_indices = finish_semantic_exact_box(
                core::mem::take(&mut workspace.nested_order_indices),
                "semantic-forest dense nested order index box",
                Some(budget),
            )?;
            let retained_known_payload_bytes = size_of::<PersistentDenseNestedSemanticSchedule>()
                .checked_add(
                    store_indices
                        .capacity()
                        .checked_mul(size_of::<(PersistentNestedStoreIdentity, usize)>())
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .and_then(|bytes| {
                    bytes.checked_add(
                        orders
                            .len()
                            .checked_mul(size_of::<Option<NestedMapOrder>>())?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(
                        entry_checkpoints
                            .len()
                            .checked_mul(size_of::<OtpHamtCursorCheckpoint>())?,
                    )
                })
                .and_then(|bytes| {
                    bytes.checked_add(order_indices.len().checked_mul(size_of::<usize>())?)
                })
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            Some(PersistentDenseNestedSemanticSchedule {
                store_indices,
                orders,
                entry_checkpoints,
                order_indices,
                retained_known_payload_bytes,
            })
        } else {
            None
        };
        let fragment_weak_control_blocks = fragment_bindings
            .iter()
            .try_fold(0_usize, |total, binding| {
                total.checked_add(binding.retained_control_blocks())
            })
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let nested_weak_control_blocks = nested_bindings
            .iter()
            .try_fold(0_usize, |total, binding| {
                total.checked_add(binding.retained_control_blocks())
            })
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let weak_control_blocks = fragment_weak_control_blocks
            .checked_add(nested_weak_control_blocks)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let fragment_schedule_inner_payload_bytes =
            fragment_schedules
                .iter()
                .try_fold(0_usize, |total, schedule| {
                    let payload = usize::try_from(schedule.report.retained_known_payload_bytes())
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?;
                    total
                        .checked_add(payload)
                        .ok_or(PersistentMapRejection::CounterOverflow)
                })?;
        let retained_known_payload_bytes = size_of::<Self>()
            .checked_add(
                fragment_bindings
                    .len()
                    .checked_mul(size_of::<PersistentFragmentSemanticWeakEdge>())
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .and_then(|bytes| {
                bytes.checked_add(
                    nested_bindings
                        .len()
                        .checked_mul(size_of::<PersistentNestedStoreWeakEdge>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    fragment_owner_schedule_indices
                        .len()
                        .checked_mul(size_of::<Option<usize>>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    fragment_schedules
                        .len()
                        .checked_mul(size_of::<CanonicalFragmentMapSchedule>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    nested_orders
                        .len()
                        .checked_mul(size_of::<Option<NestedMapOrder>>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    nested_entry_checkpoints
                        .len()
                        .checked_mul(size_of::<OtpHamtCursorCheckpoint>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(nested_order_indices.len().checked_mul(size_of::<usize>())?)
            })
            .and_then(|bytes| bytes.checked_add(fragment_schedule_inner_payload_bytes))
            .and_then(|bytes| {
                bytes.checked_add(
                    workspace
                        .fragment_edge_indices
                        .capacity()
                        .checked_mul(size_of::<(UniqueFragmentIdentity, usize)>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    plan_nested_store_indices
                        .capacity()
                        .checked_mul(size_of::<(PersistentNestedStoreIdentity, usize)>())?,
                )
            })
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let plan = Self {
            fragment_bindings,
            fragment_edge_indices: core::mem::take(&mut workspace.fragment_edge_indices),
            fragment_owner_schedule_indices,
            fragment_schedules,
            nested_bindings,
            nested_store_indices: plan_nested_store_indices,
            nested_orders,
            nested_entry_checkpoints,
            nested_order_indices,
            weak_control_blocks,
            retained_known_payload_bytes,
        };
        budget.preflight_growth(0, 1, size_of::<Self>())?;
        semantic_reserve_attempt("semantic-plan Arc payload")?;
        let plan = Arc::new(plan);
        budget.commit_growth(0, 1, size_of::<Self>())?;
        Ok((plan, fragment_edges, nested_stores, dense_nested_schedule))
    }

    /// Resolve a map pair through the immutable publication schedule while
    /// retaining the actual root's borrowed backing and manifest authority.
    pub(super) fn borrowed_fragment_map_pair(
        &self,
        root: &PersistentRoot,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<(FragmentStorageWord, FragmentStorageWord), PersistentMapRejection> {
        let identity = root
            .fragment_storage_identity()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let owner = *self
            .fragment_edge_indices
            .get(&identity)
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        if self
            .fragment_bindings
            .get(owner)
            .is_none_or(|binding| binding.identity() != identity)
        {
            return Err(PersistentMapRejection::SemanticPlanIdentityMismatch);
        }
        let schedule = self
            .fragment_owner_schedule_indices
            .get(owner)
            .copied()
            .flatten()
            .and_then(|index| self.fragment_schedules.get(index))
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if schedule.identity != identity {
            return Err(PersistentMapRejection::SemanticPlanIdentityMismatch);
        }
        let view = FragmentMapScheduleView::from_canonical(schedule);
        let map = view
            .map_index(object)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = view
            .order(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if index >= order.pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let physical = *view
            .pair_indices
            .get(
                order
                    .order_start
                    .checked_add(index)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let PersistentRootProjection::Fragment { backing, .. } = root.project()? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        backing
            .structural_map_projection(object)?
            .pair(physical)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn prepared_source<'source>(
        &'source self,
        root: &'source PersistentRoot,
        fragment_edges: &'source [PersistentFragmentSemanticEdge],
        nested_stores: &'source [PersistentNestedStoreEdge],
        fragment_map_store_overrides: Option<
            &'source SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
        >,
        dense_nested_schedule: Option<&'source PersistentDenseNestedSemanticSchedule>,
    ) -> Result<PreparedSemanticSource<'source>, PersistentMapRejection> {
        let (nested_store_indices, nested_orders, nested_entry_checkpoints, nested_order_indices) =
            dense_nested_schedule.map_or(
                (
                    &self.nested_store_indices,
                    self.nested_orders.as_ref(),
                    self.nested_entry_checkpoints.as_ref(),
                    self.nested_order_indices.as_ref(),
                ),
                |dense| {
                    (
                        &dense.store_indices,
                        dense.orders.as_ref(),
                        dense.entry_checkpoints.as_ref(),
                        dense.order_indices.as_ref(),
                    )
                },
            );
        if fragment_edges.len() != self.fragment_bindings.len()
            || dense_nested_schedule.is_none() && nested_stores.len() != self.nested_bindings.len()
        {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let prepared_root = match root.project()? {
            PersistentRootProjection::Inline(immediate) => PreparedSemanticRoot::Inline(immediate),
            PersistentRootProjection::Fragment { resolved, .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let owner = self
                    .fragment_edge_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if self
                    .fragment_bindings
                    .get(owner)
                    .is_none_or(|binding| binding.identity() != identity)
                    || fragment_edges
                        .get(owner)
                        .is_none_or(|edge| edge.identity() != identity)
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                PreparedSemanticRoot::Object(PreparedSemanticObject::Fragment {
                    owner: SemanticFragmentOwnerLocus(owner),
                    object: resolved,
                })
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let store = nested_store_indices
                    .get(&edge.identity())
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if dense_nested_schedule.is_none()
                    && self
                        .nested_bindings
                        .get(store)
                        .is_none_or(|binding| binding.identity != edge.identity())
                    || nested_stores
                        .get(store)
                        .is_none_or(|owner| owner.identity() != edge.identity())
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                PreparedSemanticRoot::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                ))
            }
        };
        Ok(PreparedSemanticSource {
            root: prepared_root,
            owners: PreparedSemanticOwners::Dense {
                fragment_edges,
                nested_stores,
            },
            fragment_edge_indices: PreparedFragmentOwnerIndices::Canonical(
                &self.fragment_edge_indices,
            ),
            fragment_owner_schedule_indices: PreparedFragmentScheduleIndices::Canonical(
                &self.fragment_owner_schedule_indices,
            ),
            fragment_schedules: PreparedFragmentSchedules::Canonical(&self.fragment_schedules),
            fragment_map_store_overrides,
            available_stores: None,
            nested_store_indices,
            nested_orders: PreparedNestedOrders::Canonical(nested_orders),
            nested_entry_checkpoints,
            nested_order_indices,
        })
    }

    pub(super) fn observation(&self) -> PersistentSemanticPlanObservation {
        PersistentSemanticPlanObservation {
            fragment_bindings: self.fragment_bindings.len(),
            nested_store_bindings: self.nested_bindings.len(),
            nested_order_count: self.nested_orders.len(),
            nested_entry_checkpoint_count: self.nested_entry_checkpoints.len(),
            nested_order_index_count: self.nested_order_indices.len(),
            weak_control_blocks: self.weak_control_blocks,
            retained_known_payload_bytes: self.retained_known_payload_bytes,
            control_block_header_bytes_unavailable: true,
            hash_table_bucket_bytes_unavailable: true,
            allocator_header_bytes_unavailable: true,
        }
    }

    fn retained_known_payload_bytes(&self) -> usize {
        self.retained_known_payload_bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PersistentSemanticRootCensus {
    pub(super) objects: usize,
    pub(super) fields: usize,
}

#[derive(Clone, Copy)]
pub(super) struct PersistentSemanticForestRoot<'forest> {
    forest: &'forest PersistentSemanticForest,
    root: usize,
}

impl PersistentSemanticForest {
    /// Retain pre-binding roots, never the source that will own this forest.
    pub(super) fn from_persistent_binding_roots(
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<Self, PersistentMapRejection> {
        let budget = SemanticWorkspaceBudget::new(usize::MAX);
        let mut preparation_scratch = budget.scratch();
        let mut roots = Vec::new();
        preparation_scratch.reserve_vec(&mut roots, 2, true, "persistent literal-area roots")?;
        roots.push(key);
        roots.push(value);
        Self::finish_roots(roots, None, true, &budget, preparation_scratch)
    }

    pub(super) fn from_module_literal_roots(
        roots: Vec<PersistentRoot>,
        stores: &[Arc<PersistentMapStore>],
    ) -> Result<Self, PersistentMapRejection> {
        let budget = SemanticWorkspaceBudget::new(usize::MAX);
        let preparation_scratch = budget.scratch();
        Self::finish_roots(roots, Some(stores), false, &budget, preparation_scratch)
    }

    #[cfg(test)]
    fn from_store_cohort(
        stores: &[Arc<PersistentMapStore>],
    ) -> Result<Self, PersistentMapRejection> {
        let mut cohort = Vec::new();
        cohort
            .try_reserve_exact(stores.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "activated semantic Store cohort",
            })?;
        for store in stores {
            cohort.push(Arc::clone(store));
        }
        let budget = SemanticWorkspaceBudget::new(usize::MAX);
        Self::from_stores(cohort, &budget)
    }

    pub(super) fn from_stores(
        stores: Vec<Arc<PersistentMapStore>>,
        budget: &SemanticWorkspaceBudget,
    ) -> Result<Self, PersistentMapRejection> {
        let mut preparation_scratch = budget.scratch();
        let mut roots = Vec::new();
        preparation_scratch.reserve_vec(
            &mut roots,
            stores.len(),
            true,
            "live semantic Store roots",
        )?;
        roots.extend(stores.into_iter().map(|store| {
            PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(store))
        }));
        Self::finish_roots(roots, None, false, budget, preparation_scratch)
    }

    pub(super) fn from_store(
        store: Arc<PersistentMapStore>,
    ) -> Result<Self, PersistentMapRejection> {
        let budget = SemanticWorkspaceBudget::new(usize::MAX);
        let mut stores = Vec::new();
        stores
            .try_reserve_exact(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "semantic Store root",
            })?;
        stores.push(store);
        Self::from_stores(stores, &budget)
    }

    fn finish_roots(
        roots: Vec<PersistentRoot>,
        module_literal_stores: Option<&[Arc<PersistentMapStore>]>,
        complete_literal_roots: bool,
        budget: &SemanticWorkspaceBudget,
        mut preparation_scratch: SemanticWorkspaceScratchBudget<'_>,
    ) -> Result<Self, PersistentMapRejection> {
        let roots =
            finish_semantic_exact_box(roots, "live semantic Store roots box", Some(budget))?;
        let mut root_refs = Vec::new();
        preparation_scratch.reserve_vec(
            &mut root_refs,
            roots.len(),
            true,
            "live semantic Store root references",
        )?;
        root_refs.extend(roots.iter());
        let mut workspace = PersistentSemanticWorkspace {
            complete_literal_roots,
            ..PersistentSemanticWorkspace::default()
        };
        if let Some(stores) = module_literal_stores {
            workspace.prepare_module_literal_fragment_schedule(&root_refs, stores, Some(budget))?;
        }
        workspace.prepare_nested_maps(&root_refs, Some(budget))?;
        let mut census_stack = Vec::new();
        preparation_scratch.reserve_vec(
            &mut census_stack,
            roots.len(),
            true,
            "live semantic cohort census roots",
        )?;
        for root in roots.iter() {
            let source = workspace.prepared_source(root)?;
            if let SemanticValue::Object(object) = source.root_value_borrowed()? {
                census_stack.push(object);
            }
        }
        let mut census_seen = HashSet::new();
        let mut cohort_census = PersistentSemanticRootCensus {
            objects: 0,
            fields: 0,
        };
        while let Some(object) = census_stack.pop() {
            preparation_scratch.reserve_set(
                &mut census_seen,
                1,
                "live semantic cohort census objects",
            )?;
            if !census_seen.insert(object) {
                continue;
            }
            cohort_census.objects = cohort_census
                .objects
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let source = workspace.prepared_source(
                roots
                    .first()
                    .ok_or(PersistentMapRejection::InvalidFragmentRoot)?,
            )?;
            let field_count = source.object_header_borrowed(object)?.value_count();
            cohort_census.fields = cohort_census
                .fields
                .checked_add(field_count)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            preparation_scratch.reserve_vec(
                &mut census_stack,
                field_count,
                false,
                "live semantic cohort census children",
            )?;
            for field in 0..field_count {
                if let SemanticValue::Object(child) =
                    source.object_field_value_borrowed(object, field)?
                {
                    census_stack.push(child);
                }
            }
        }
        let retained_store_arc_edges = roots
            .iter()
            .filter(|root| root.is_nested_map())
            .count()
            .checked_add(workspace.nested_stores.len())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let (plan, fragment_edges, nested_stores, dense_nested_schedule) =
            PersistentSemanticPlan::finish(&mut workspace, budget)?;
        let fragment_map_store_overrides =
            core::mem::take(&mut workspace.fragment_map_store_overrides);
        let retained_known_payload_bytes = roots
            .len()
            .checked_mul(size_of::<PersistentRoot>())
            .and_then(|bytes| {
                bytes.checked_add(
                    fragment_edges
                        .len()
                        .checked_mul(size_of::<PersistentFragmentSemanticEdge>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    nested_stores
                        .len()
                        .checked_mul(size_of::<PersistentNestedStoreEdge>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(fragment_map_store_overrides.capacity().checked_mul(
                    size_of::<((SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize)>(),
                )?)
            })
            .and_then(|bytes| bytes.checked_add(plan.retained_known_payload_bytes()))
            .and_then(|bytes| {
                bytes.checked_add(
                    dense_nested_schedule
                        .as_ref()
                        .map_or(0, |schedule| schedule.retained_known_payload_bytes),
                )
            })
            .and_then(|bytes| bytes.checked_add(size_of::<PersistentSemanticRootCensus>()))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        preparation_scratch.replace_with_exact_retained_payload(retained_known_payload_bytes)?;
        drop(preparation_scratch);
        Ok(Self {
            roots,
            cohort_census,
            fragment_edges,
            nested_stores,
            fragment_map_store_overrides,
            dense_nested_schedule,
            plan,
            retained_store_arc_edges,
            retained_known_payload_bytes,
        })
    }

    pub(super) fn original_copy_fragment(
        &self,
        identity: UniqueFragmentIdentity,
    ) -> Result<&PersistentFragmentSemanticEdge, PersistentMapRejection> {
        let owner = *self
            .plan
            .fragment_edge_indices
            .get(&identity)
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        self.fragment_edges
            .get(owner)
            .filter(|edge| edge.identity() == identity)
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)
    }

    pub(super) fn original_copy_fragment_identity(
        &self,
        owner: usize,
    ) -> Result<UniqueFragmentIdentity, PersistentMapRejection> {
        self.fragment_edges
            .get(owner)
            .map(PersistentFragmentSemanticEdge::identity)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn original_copy_store_identity(
        &self,
        store: usize,
    ) -> Result<PersistentNestedStoreIdentity, PersistentMapRejection> {
        self.nested_stores
            .get(store)
            .map(PersistentNestedStoreEdge::identity)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn original_copy_stores(
        &self,
    ) -> impl Iterator<Item = (PersistentNestedStoreIdentity, &PersistentMapStore)> {
        self.nested_stores
            .iter()
            .map(|edge| (edge.identity(), edge.store()))
    }

    pub(super) fn original_copy_opaque_map_identity(
        &self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    ) -> Result<Option<PersistentNestedStoreIdentity>, PersistentMapRejection> {
        let edge = self.original_copy_fragment(identity)?;
        if !edge.is_opaque_persistent_map(object)? {
            return Ok(None);
        }
        let owner = *self
            .plan
            .fragment_edge_indices
            .get(&identity)
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        let store = *self
            .fragment_map_store_overrides
            .get(&(SemanticFragmentOwnerLocus(owner), object))
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        self.original_copy_store_identity(store).map(Some)
    }

    pub(super) fn original_copy_fragment_field_count(
        &self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    ) -> Result<usize, PersistentMapRejection> {
        let edge = self.original_copy_fragment(identity)?;
        let backing = edge
            .semantic_backing()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        // A resident FlatMap Fragment already carries its physical graph:
        // the ordinary keys tuple is field zero and the values follow it.
        // Preserve those edges directly instead of expanding semantic pairs
        // into a detached row list.
        if object.shape() == FragmentObjectShape::FlatMap {
            return backing
                .object_fields(object)
                .map(|fields| fields.len())
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection);
        }
        if object.shape() == FragmentObjectShape::HamtMap {
            return Ok(backing.object_fields(object)?.len());
        }
        if object.shape() == FragmentObjectShape::NativeRecord {
            return Ok(backing
                .native_record_projection(object)?
                .physical_children
                .len());
        }
        fragment_object_field_count(edge, backing, object)
    }

    pub(super) fn original_copy_fragment_field(
        &self,
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<PersistentLiteralProjection<'_>, PersistentMapRejection> {
        let owner = *self
            .plan
            .fragment_edge_indices
            .get(&identity)
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        let edge = self.original_copy_fragment(identity)?;
        let backing = edge
            .semantic_backing()
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        if object.shape() == FragmentObjectShape::FlatMap {
            let word = *backing
                .object_fields(object)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            return self.literal_fragment_word_projection(SemanticFragmentOwnerLocus(owner), word);
        }
        if object.shape() == FragmentObjectShape::HamtMap {
            let word = *backing
                .object_fields(object)?
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            self.literal_fragment_word_projection(SemanticFragmentOwnerLocus(owner), word)
        } else {
            self.literal_fragment_word_projection(
                SemanticFragmentOwnerLocus(owner),
                if object.shape() == FragmentObjectShape::NativeRecord {
                    *backing
                        .native_record_projection(object)?
                        .physical_children
                        .get(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                } else {
                    fragment_object_field(backing, object, index)?
                },
            )
        }
    }

    pub(super) fn literal_root_projection(
        &self,
        root: usize,
    ) -> Result<PersistentLiteralProjection<'_>, PersistentMapRejection> {
        self.literal_persistent_root_projection(
            self.roots
                .get(root)
                .ok_or(PersistentMapRejection::InvalidFragmentRoot)?,
        )
    }

    pub(super) fn literal_persistent_root_projection<'source>(
        &'source self,
        root: &'source PersistentRoot,
    ) -> Result<PersistentLiteralProjection<'source>, PersistentMapRejection> {
        if let Some(immediate) = root.as_inline() {
            return Ok(PersistentLiteralProjection::Inline(immediate));
        }
        if let Some(fragment) = root.fragment_root() {
            let owner = *self
                .plan
                .fragment_edge_indices
                .get(&fragment.fragment_identity())
                .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
            let object = fragment
                .resolve()
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            return Ok(PersistentLiteralProjection::Fragment {
                owner,
                object,
                inherited_literal: root.persistent_term_source().is_some(),
            });
        }
        let edge = root
            .nested_store_edge()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let store = *self
            .source_for(0)?
            .nested_store_indices
            .get(&edge.identity())
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        Ok(PersistentLiteralProjection::Store { store })
    }

    fn literal_fragment_word_projection(
        &self,
        owner: SemanticFragmentOwnerLocus,
        word: FragmentStorageWord,
    ) -> Result<PersistentLiteralProjection<'_>, PersistentMapRejection> {
        match word
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        {
            DecodedFragmentStorageWord::Local(reference) => {
                let backing = self
                    .fragment_edges
                    .get(owner.0)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .semantic_backing()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let object = backing.resolve_reference(reference)?;
                Ok(PersistentLiteralProjection::Fragment {
                    owner: owner.0,
                    object,
                    inherited_literal: false,
                })
            }
            DecodedFragmentStorageWord::Small(_)
            | DecodedFragmentStorageWord::Atom(_)
            | DecodedFragmentStorageWord::EmptyTuple
            | DecodedFragmentStorageWord::Nil => Ok(PersistentLiteralProjection::Immediate(word)),
            DecodedFragmentStorageWord::Header(_) => {
                Err(PersistentMapRejection::InvalidFragmentWord)
            }
        }
    }

    /// Project original Entry/Fragment roles before the semantic reader can
    /// replace boxed scalars or physical map heads with their semantic values.
    #[cfg(test)]
    pub(super) fn literal_object_field_projection(
        &self,
        object: PreparedSemanticObject,
        index: usize,
    ) -> Result<PersistentLiteralProjection<'_>, PersistentMapRejection> {
        let source = self.source_for(0)?;
        match object {
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => {
                let order = source.nested_order(store)?;
                let (pair, side) = if index < order.len {
                    (index, NestedRootSide::Key)
                } else {
                    (
                        index
                            .checked_sub(order.len)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                        NestedRootSide::Value,
                    )
                };
                self.literal_persistent_root_projection(source.nested_root(store, pair, side)?)
            }
            PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) => {
                let plan = source.fragment_plan(owner)?;
                let order = plan
                    .order(map)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let (pair, value) = if index < order.pair_count {
                    (index, false)
                } else {
                    (
                        index
                            .checked_sub(order.pair_count)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                        true,
                    )
                };
                let (key, child) =
                    plan.ordered_pair(source.fragment_edge(owner)?, plan.maps[map], pair)?;
                self.literal_fragment_word_projection(owner, if value { child } else { key })
            }
            PreparedSemanticObject::Fragment { owner, object } => {
                let backing = source.fragment_edge(owner)?.fragment_backing()?;
                let word = fragment_object_field(backing, object, index)?;
                self.literal_fragment_word_projection(owner, word)
            }
        }
    }

    pub(super) fn retained_known_payload_bytes(&self) -> usize {
        self.retained_known_payload_bytes
    }

    pub(super) fn retained_store_arc_edges(&self) -> usize {
        self.retained_store_arc_edges
    }

    #[cfg(test)]
    pub(super) fn shares_store_for_test(&self, expected: &Arc<PersistentMapStore>) -> bool {
        self.nested_stores
            .iter()
            .any(|edge| Arc::ptr_eq(&edge.0, expected))
    }

    pub(super) fn root(
        &self,
        index: usize,
    ) -> Result<PersistentSemanticForestRoot<'_>, PersistentMapRejection> {
        self.roots
            .get(index)
            .ok_or(PersistentMapRejection::InvalidFragmentRoot)?;
        Ok(PersistentSemanticForestRoot {
            forest: self,
            root: index,
        })
    }

    #[cfg(test)]
    pub(super) const fn cohort_census(&self) -> PersistentSemanticRootCensus {
        self.cohort_census
    }

    pub(super) fn validate_root(&self, index: usize) -> Result<(), PersistentMapRejection> {
        self.roots
            .get(index)
            .ok_or(PersistentMapRejection::InvalidFragmentRoot)?;
        Ok(())
    }

    fn source_for(
        &self,
        index: usize,
    ) -> Result<PreparedSemanticSource<'_>, PersistentMapRejection> {
        self.plan.prepared_source(
            self.roots
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentRoot)?,
            &self.fragment_edges,
            &self.nested_stores,
            Some(&self.fragment_map_store_overrides),
            self.dense_nested_schedule.as_ref(),
        )
    }

    /// Borrow the original published HAMT for a Fragment map locus.
    pub(super) fn borrowed_fragment_map_store(
        &self,
        root: &PersistentRoot,
        locus: ResolvedFragmentRoot,
    ) -> Result<Option<&PersistentMapStore>, PersistentMapRejection> {
        let identity = root
            .fragment_storage_identity()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let owner = *self
            .plan
            .fragment_edge_indices
            .get(&identity)
            .ok_or(PersistentMapRejection::SemanticPlanIdentityMismatch)?;
        let Some(index) = self
            .fragment_map_store_overrides
            .get(&(SemanticFragmentOwnerLocus(owner), locus))
        else {
            return Ok(None);
        };
        self.nested_stores
            .get(*index)
            .map(|edge| Some(edge.store()))
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    pub(super) fn semantic_plan(&self) -> &Arc<PersistentSemanticPlan> {
        &self.plan
    }

    pub(super) fn root_value_at(
        &self,
        index: usize,
    ) -> Result<SemanticValue<'_, PreparedSemanticObject>, PersistentMapRejection> {
        self.source_for(index)?.root_value_borrowed()
    }

    pub(super) fn object_header_at(
        &self,
        index: usize,
        object: PreparedSemanticObject,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        self.source_for(index)?.object_header_borrowed(object)
    }

    pub(super) fn native_record_field_name_at(
        &self,
        index: usize,
        object: PreparedSemanticObject,
        field: usize,
    ) -> Result<&str, PersistentMapRejection> {
        self.source_for(index)?
            .native_record_field_name_borrowed(object, field)
    }

    pub(super) fn object_field_value_at(
        &self,
        index: usize,
        object: PreparedSemanticObject,
        field: usize,
    ) -> Result<SemanticValue<'_, PreparedSemanticObject>, PersistentMapRejection> {
        self.source_for(index)?
            .object_field_value_borrowed(object, field)
    }

    pub(super) fn map_hash_node_at(
        &self,
        root: usize,
        object: PreparedSemanticObject,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        let source = self.source_for(root)?;
        Ok(source
            .borrowed_map_store(object)?
            .and_then(PersistentMapStore::semantic_hash_root_node))
    }

    pub(super) fn resident_map_hash_node_at(
        &self,
        root: usize,
        object: PreparedSemanticObject,
    ) -> Result<Option<ResidentMapHashNode<PreparedSemanticObject>>, PersistentMapRejection> {
        self.source_for(root)?.resident_map_hash_node(object)
    }

    pub(super) fn resident_map_hash_child_at(
        &self,
        root: usize,
        node: ResidentMapHashNode<PreparedSemanticObject>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'_, PreparedSemanticObject>, PersistentMapRejection> {
        self.source_for(root)?
            .fragment_hash_child_borrowed(node, index)
    }

    pub(super) fn map_hash_entry_at(
        &self,
        root: usize,
        object: PreparedSemanticObject,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, PreparedSemanticObject>, PersistentMapRejection> {
        self.source_for(root)?
            .map_hash_entry_at_borrowed(object, path, index, role)
    }

    pub(super) fn object_loader_field_value_at(
        &self,
        index: usize,
        object: PreparedSemanticObject,
        field: usize,
    ) -> Result<SemanticValue<'_, PreparedSemanticObject>, PersistentMapRejection> {
        self.source_for(index)?
            .object_loader_field_value_borrowed(object, field)
    }

    /// Retain one value from one exact semantic map root for the selected
    /// GetMapElements transaction.
    pub(super) fn map_value_import_at(
        &self,
        index: usize,
        object: PreparedSemanticObject,
        pair: usize,
    ) -> Result<PersistentMapPairRoot, PersistentMapRejection> {
        self.source_for(index)?
            .map_value_import_borrowed(object, pair)
    }
}

impl ExactMapKeySemanticSource for PersistentSemanticForestRoot<'_> {
    type Object = PreparedSemanticObject;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.forest.source_for(self.root)?.root_value_borrowed()
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        self.forest
            .source_for(self.root)?
            .object_header_borrowed(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        self.forest
            .source_for(self.root)?
            .native_record_field_name_borrowed(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.forest
            .source_for(self.root)?
            .object_field_value_borrowed(object, index)
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>, PersistentMapRejection>
    {
        Ok(self
            .borrowed_map_store(object)?
            .and_then(PersistentMapStore::semantic_hash_root_node))
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.forest
            .source_for(self.root)?
            .map_hash_entry_at_borrowed(map, path, index, role)
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        self.forest.resident_map_hash_node_at(self.root, object)
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        self.forest
            .resident_map_hash_child_at(self.root, node, index)
    }
}

impl PersistentSemanticForestRoot<'_> {
    pub(super) fn borrowed_map_store(
        &self,
        object: PreparedSemanticObject,
    ) -> Result<Option<&PersistentMapStore>, PersistentMapRejection> {
        self.forest
            .source_for(self.root)?
            .borrowed_map_store(object)
    }

    pub(super) fn borrowed_plan(&self) -> &PersistentSemanticPlan {
        &self.forest.plan
    }

    pub(super) fn object_loader_field_value(
        &self,
        object: PreparedSemanticObject,
        field: usize,
    ) -> Result<SemanticValue<'_, PreparedSemanticObject>, PersistentMapRejection> {
        self.forest
            .object_loader_field_value_at(self.root, object, field)
    }

    pub(super) fn map_value_import(
        self,
        object: PreparedSemanticObject,
        pair: usize,
    ) -> Result<PersistentMapPairRoot, PersistentMapRejection> {
        self.forest.map_value_import_at(self.root, object, pair)
    }
}

impl PersistentSemanticWorkspace {
    fn exact_hash_operation(
        &mut self,
        routing: &FixedMapKeyState,
        root: &PersistentRoot,
        configured_known_payload_bytes: usize,
    ) -> Result<u64, PersistentMapRejection> {
        let mut operation = PreparedSemanticOperation::with_limit(
            PersistentSemanticWorkspace::default(),
            configured_known_payload_bytes,
        );
        let (hash, operation_work) = {
            let PreparedSemanticOperation { prepared, budget } = &mut operation;
            prepared.prepare_nested_maps(&[root], Some(budget))?;
            let source = prepared.prepared_source(root)?;
            let (hash, work) = exact_semantic_hash_using_budget(routing, &source, budget)?;
            prepared.record(work)?;
            prepared.finish_nested_operation()?;
            (hash, prepared.work())
        };
        self.record(operation_work)?;
        Ok(hash)
    }

    fn validate_point_value(
        &mut self,
        root: &PersistentRoot,
        configured_known_payload_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        let mut operation = PreparedSemanticOperation::with_limit(
            PersistentSemanticWorkspace::default(),
            configured_known_payload_bytes,
        );
        let operation_work = {
            let PreparedSemanticOperation { prepared, budget } = &mut operation;
            prepared.prepare_nested_maps(&[root], Some(budget))?;
            let source = prepared.prepared_source(root)?;
            let value = source.root_value()?;
            // The joined Binary view already qualifies the immutable owner,
            // manifest and visible window. Other values need a bounded graph
            // validation, not a routing digest that repeats shared DAG arms.
            let work = match value {
                SemanticValue::Scalar(SemanticScalar::Binary(_)) => SemanticWork::default(),
                value => {
                    validate_semantic_values(&source, core::iter::once(Ok(value)), Some(budget))?
                }
            };
            prepared.record(work)?;
            prepared.finish_nested_operation()?;
            prepared.work()
        };
        self.record(operation_work)
    }

    fn exact_equal_operation(
        &mut self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        configured_known_payload_bytes: usize,
    ) -> Result<bool, PersistentMapRejection> {
        let mut operation = PreparedSemanticOperation::with_limit(
            PersistentSemanticWorkspace::default(),
            configured_known_payload_bytes,
        );
        let (equal, operation_work) = {
            let PreparedSemanticOperation { prepared, budget } = &mut operation;
            prepared.prepare_nested_maps(&[left, right], Some(budget))?;
            let left_source = prepared.prepared_source(left)?;
            let right_source = prepared.prepared_source(right)?;
            let (equal, work) = semantic_kernel::semantic_equal_using_budget(
                &left_source,
                &right_source,
                SemanticEquality::Exact,
                budget,
            )?;
            prepared.record(work)?;
            prepared.finish_nested_operation()?;
            (equal, prepared.work())
        };
        self.record(operation_work)?;
        Ok(equal)
    }

    fn begin_bulk_operation(&mut self) {
        debug_assert!(!self.retain_fragment_schedules);
        debug_assert!(self.fragment_signature_identities.is_empty());
        self.retain_fragment_schedules = true;
    }

    fn clear_fragment_schedules(&mut self) {
        self.fragment_schedules.clear();
        self.fragment_schedule_report_totals = (0, 0);
        self.fragment_schedule_indices.clear();
    }

    fn finish_bulk_operation(&mut self) {
        self.clear_nested_operation();
        self.clear_fragment_schedules();
        self.fragment_signature_identities.clear();
        self.retain_fragment_schedules = false;
    }

    fn reserve_vec<T>(
        values: &mut Vec<T>,
        additional: usize,
        allow_growth: bool,
        stage: &'static str,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        let required = values
            .len()
            .checked_add(additional)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required <= values.capacity() {
            return Ok(());
        }
        if !allow_growth {
            return Err(PersistentMapRejection::SemanticContract { message: stage });
        }
        reserve_semantic_vec_with_budget(values, additional, true, stage, budget)
    }

    fn reserve_table<K: Eq + Hash, V>(
        table: &mut SemanticTable<K, V>,
        additional: usize,
        allow_growth: bool,
        stage: &'static str,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        let required = table
            .len()
            .checked_add(additional)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if required <= table.capacity() {
            return Ok(());
        }
        if !allow_growth {
            return Err(PersistentMapRejection::SemanticContract { message: stage });
        }
        reserve_semantic_table_with_budget(table, additional, stage, budget)
    }

    fn record(&mut self, work: SemanticWork) -> Result<(), PersistentMapRejection> {
        self.accumulated = self.accumulated.checked_add(work)?;
        Ok(())
    }

    fn register_fragment_root(
        &mut self,
        root: &PersistentRoot,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<Option<(usize, ResolvedFragmentRoot)>, PersistentMapRejection> {
        if self.complete_literal_roots {
            let Some(fragment) = root.fragment_root() else {
                return Ok(None);
            };
            if let Some(identity) = root.fragment_storage_identity()
                && self.fragment_edge_indices.contains_key(&identity)
            {
                return self.register_fragment_root_with_schedule_roots(root, None, budget);
            }
            let mut resolved = Vec::new();
            Self::reserve_vec(
                &mut resolved,
                fragment.literal_area_roots().len(),
                true,
                "persistent literal-area complete backing roots",
                budget,
            )?;
            for root in fragment.literal_area_roots() {
                resolved.push(root.map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?);
            }
            self.register_fragment_root_with_schedule_roots(root, Some(&resolved), budget)
        } else {
            self.register_fragment_root_with_schedule_roots(root, None, budget)
        }
    }

    fn register_fragment_root_with_schedule_roots(
        &mut self,
        root: &PersistentRoot,
        schedule_roots: Option<&[ResolvedFragmentRoot]>,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<Option<(usize, ResolvedFragmentRoot)>, PersistentMapRejection> {
        let Some(identity) = root.fragment_storage_identity() else {
            return Ok(None);
        };
        self.nested_operation_active = true;
        let resolved = root
            .resolve_fragment()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        if let Some(owner) = self.fragment_edge_indices.get(&identity).copied() {
            return Ok(Some((owner, resolved)));
        }
        Self::reserve_vec(
            &mut self.fragment_edges,
            1,
            self.allow_growth,
            "persistent Fragment semantic owner edges",
            budget,
        )?;
        Self::reserve_table(
            &mut self.fragment_edge_indices,
            1,
            self.allow_growth,
            "persistent Fragment semantic owner index",
            budget,
        )?;
        Self::reserve_vec(
            &mut self.fragment_owner_schedule_indices,
            1,
            self.allow_growth,
            "persistent Fragment semantic owner schedules",
            budget,
        )?;
        let schedule = if let Some(schedule) =
            self.fragment_schedule_indices.get(&identity).copied()
        {
            if let Some(schedule) = schedule
                && self
                    .fragment_schedules
                    .get(schedule)
                    .is_none_or(|plan| plan.identity != identity)
            {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "Fragment semantic schedule identity differs from owner",
                });
            }
            schedule
        } else {
            if !self.allow_growth {
                return Err(PersistentMapRejection::SemanticContract {
                    message: "persistent Fragment semantic schedule was absent after latch",
                });
            }
            let edge = root
                .clone_fragment_for_semantic_operation()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let live_workspace_before_plan = usize_u64(self.bulk_latched_known_payload_bytes()?)?;
            let one_root = [resolved];
            let unreported = prepare_unreported_canonical_fragment_map_schedule(
                &edge,
                schedule_roots.unwrap_or(&one_root),
                FragmentMapValidationPolicy::CompleteRoots,
                budget,
                true,
            )?;
            let UnreportedCanonicalFragmentMapSchedule {
                mut plan,
                opaque_maps,
                report,
            } = unreported;
            plan.report = fragment_map_schedule_report(&plan, report)?;
            let report = plan.report;
            self.fragment_schedule_builder_peak = self.fragment_schedule_builder_peak.max(
                live_workspace_before_plan
                    .checked_add(report.simultaneous_peak_known_payload_bytes)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            );
            let mut planner_work = report.semantic_work;
            planner_work.scratch_peak_known_payload_bytes = 0;
            self.accumulated = self.accumulated.checked_add(planner_work)?;
            Self::reserve_table(
                &mut self.fragment_schedule_indices,
                1,
                true,
                "persistent Fragment semantic schedule index",
                budget,
            )?;
            let schedule = if plan.report.map_count == 0 {
                // The planner retained this payload for its returned plan,
                // but no map schedule is kept for this Fragment owner.
                drop(plan);
                if let Some(budget) = budget {
                    budget.release_known_payload_bytes(
                        usize::try_from(report.retained_known_payload_bytes)
                            .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                    )?;
                }
                None
            } else {
                Self::reserve_vec(
                    &mut self.fragment_schedules,
                    1,
                    true,
                    "persistent Fragment semantic schedules",
                    budget,
                )?;
                let report_totals = checked_fragment_schedule_report_totals(
                    self.fragment_schedule_report_totals,
                    &plan.report,
                )?;
                let schedule = self.fragment_schedules.len();
                self.fragment_schedules.push(plan);
                self.fragment_schedule_report_totals = report_totals;
                self.fragment_schedule_indices
                    .insert(identity, Some(schedule));
                Some(schedule)
            };
            if schedule.is_none() {
                self.fragment_schedule_indices.insert(identity, None);
            }
            let local_plan_payload = if schedule.is_some() {
                0
            } else {
                report.retained_known_payload_bytes
            };
            let post_reserve_peak = usize_u64(self.bulk_latched_known_payload_bytes()?)?
                .checked_add(local_plan_payload)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_schedule_builder_peak =
                self.fragment_schedule_builder_peak.max(post_reserve_peak);
            self.fragment_edge_clone_operations = self
                .fragment_edge_clone_operations
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_edges.push(edge);
            let owner = self.fragment_edges.len() - 1;
            self.fragment_edge_indices.insert(identity, owner);
            self.fragment_owner_schedule_indices.push(schedule);
            self.fragment_edge_peak = self.fragment_edge_peak.max(self.fragment_edges.len());
            Self::reserve_table(
                &mut self.fragment_map_store_overrides,
                opaque_maps.len(),
                self.allow_growth,
                "persistent Fragment map Store overrides",
                budget,
            )?;
            for opaque in opaque_maps {
                let edge = PersistentNestedStoreEdge::from_shared(opaque.store);
                let simultaneous = self
                    .nested_stores
                    .len()
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.record_nested_edge_clone(simultaneous)?;
                let store = self.register_nested_edge(edge, budget)?;
                if self
                    .fragment_map_store_overrides
                    .insert((SemanticFragmentOwnerLocus(owner), opaque.locus), store)
                    .is_some()
                {
                    return Err(PersistentMapRejection::InvalidHamtInvariant {
                        message: "persistent Fragment map Store override was registered twice",
                    });
                }
            }
            if self.prepare_fragment_routes {
                self.prepare_canonical_fragment_stores(root, owner, budget)?;
            }
            return Ok(Some((owner, resolved)));
        };
        let edge = root
            .clone_fragment_for_semantic_operation()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        self.fragment_edge_clone_operations = self
            .fragment_edge_clone_operations
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let owner = self.fragment_edges.len();
        self.fragment_edges.push(edge);
        self.fragment_edge_indices.insert(identity, owner);
        self.fragment_owner_schedule_indices.push(schedule);
        self.fragment_edge_peak = self.fragment_edge_peak.max(self.fragment_edges.len());
        Ok(Some((owner, resolved)))
    }

    fn prepare_canonical_fragment_stores(
        &mut self,
        root: &PersistentRoot,
        owner: usize,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        let Some(schedule) = self.fragment_owner_schedule_indices[owner] else {
            return Ok(());
        };
        let fragment = root
            .fragment_root()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        // The schedule is postorder. A parent key can therefore contain a
        // previously constructed child map, including one nested in a tuple.
        // The temporary overrides serve only this preparation pass; ordinary
        // nested ordering below still reads the original Fragment fields.
        let mut compare_workspace = PersistentSemanticWorkspace {
            prepare_fragment_routes: false,
            ..PersistentSemanticWorkspace::default()
        };
        for position in 0..self.fragment_schedules[schedule].postorder.len() {
            let map = self.fragment_schedules[schedule].postorder[position];
            let locus = self.fragment_schedules[schedule].maps[map];
            let order = self.fragment_schedules[schedule]
                .order(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT
                || locus.shape() == FragmentObjectShape::HamtMap
                || self
                    .fragment_map_store_overrides
                    .contains_key(&(SemanticFragmentOwnerLocus(owner), locus))
            {
                continue;
            }
            let mut pairs = Vec::new();
            Self::reserve_vec(
                &mut pairs,
                order.pair_count,
                true,
                "prepared Fragment map pairs",
                budget,
            )?;
            for pair in 0..order.pair_count {
                let (key, value) = self.fragment_schedules[schedule].ordered_pair(
                    &self.fragment_edges[owner],
                    locus,
                    pair,
                )?;
                pairs.push((
                    literal_fragment_child_root(fragment, key)?,
                    literal_fragment_child_root(fragment, value)?,
                ));
            }
            let store = self.build_prepared_fragment_hamt_store(
                fragment.vm().clone(),
                fragment.fragment_identity(),
                pairs,
                &mut compare_workspace,
                budget,
            )?;
            let edge = PersistentNestedStoreEdge::from_shared(store);
            let store = self.register_nested_edge(edge, budget)?;
            Self::reserve_table(
                &mut self.fragment_map_store_overrides,
                1,
                true,
                "prepared Fragment child map routes",
                budget,
            )?;
            if self
                .fragment_map_store_overrides
                .insert((SemanticFragmentOwnerLocus(owner), locus), store)
                .is_some()
            {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            Self::reserve_vec(
                &mut self.pending_fragment_overrides,
                1,
                true,
                "pending prepared Fragment map routes",
                budget,
            )?;
            self.pending_fragment_overrides
                .push((SemanticFragmentOwnerLocus(owner), locus, store));
        }
        for &(prepared_owner, locus, _) in &self.pending_fragment_overrides {
            if prepared_owner == SemanticFragmentOwnerLocus(owner) {
                self.fragment_map_store_overrides
                    .remove(&(prepared_owner, locus));
            }
        }
        if let Some(budget) = budget {
            // The comparison workspace is local to this postorder pass. Its
            // retained vector capacities cease to be live after the pass.
            budget.release_known_payload_bytes(
                compare_workspace.bulk_latched_known_payload_bytes()?,
            )?;
        }
        Ok(())
    }

    fn build_prepared_fragment_hamt_store(
        &mut self,
        vm: VmIdentityDomain,
        identity: UniqueFragmentIdentity,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
        compare_workspace: &mut PersistentSemanticWorkspace,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<Arc<PersistentMapStore>, PersistentMapRejection> {
        let pair_payload = pairs
            .capacity()
            .checked_mul(size_of::<(PersistentRoot, PersistentRoot)>())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut rows = Vec::new();
        Self::reserve_vec(
            &mut rows,
            pairs.len(),
            true,
            "prepared Fragment HAMT rows",
            budget,
        )?;
        for (key, value) in pairs {
            if !key.belongs_to_vm(&vm) || !value.belongs_to_vm(&vm) {
                return Err(PersistentMapRejection::ForeignRoot);
            }
            for root in [&key, &value] {
                if root
                    .fragment_storage_identity()
                    .is_some_and(|found| found != identity)
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
            }
            let mut tasks = std::mem::take(&mut self.prepared_hash_tasks);
            let mut visits = std::mem::take(&mut self.prepared_hash_visits);
            let result = (|| {
                let source = self.prepared_source(&key)?;
                Self::run_prepared_hash(&source, &mut tasks, &mut visits, true, budget)
            })();
            tasks.clear();
            visits.clear();
            self.prepared_hash_tasks = tasks;
            self.prepared_hash_visits = visits;
            let (hash, work) = result?;
            self.record(work)?;
            rows.push(PreplannedRow::new(MapKeyHash64::from_raw(hash), key, value));
        }
        let row_payload = rows
            .capacity()
            .checked_mul(size_of::<PreplannedRow<PersistentRoot, PersistentRoot>>())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let build_bound =
            OtpHamtMap::<PersistentRoot, PersistentRoot>::preplanned_build_payload_bound(
                rows.len(),
            )
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if let Some(budget) = budget {
            // Hold the construction bound while semantic comparisons grow
            // their own scratch inside the bulk builder.
            budget.retain_owned_payload(build_bound)?;
            self.fragment_schedule_builder_peak = self
                .fragment_schedule_builder_peak
                .max(usize_u64(budget.peak_known_payload_bytes.get())?);
        }
        let semantics = PreparedFragmentStoreSemantics { budget };
        let map = OtpHamtMap::build_preplanned(rows, &semantics, compare_workspace)
            .map_err(|error| map_hamt_error(error.into_parts().0))?;
        let owned_payload = prepared_hamt_store_payload(&map)?;
        if owned_payload > build_bound {
            return Err(PersistentMapRejection::SemanticContract {
                message: "prepared Fragment HAMT exceeded its admitted build payload",
            });
        }
        if let Some(budget) = budget {
            self.fragment_schedule_builder_peak = self
                .fragment_schedule_builder_peak
                .max(usize_u64(budget.peak_known_payload_bytes.get())?);
            budget.release_known_payload_bytes(build_bound - owned_payload)?;
            budget.release_known_payload_bytes(
                pair_payload
                    .checked_add(row_payload)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )?;
        }
        self.prepared_fragment_store_payload_bytes = self
            .prepared_fragment_store_payload_bytes
            .checked_add(owned_payload)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        Ok(Arc::new(PersistentMapStore {
            vm,
            map,
            order_lineage: PersistentMapOrderLineage::HamtDynamic,
        }))
    }

    fn publish_prepared_fragment_stores(
        &mut self,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        for &(_, _, store) in &self.pending_fragment_overrides {
            if self.nested_dependency_ranges.get(store).is_none()
                || self.nested_orders.get(store).is_none_or(Option::is_none)
            {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "prepared Fragment Store publishes only after nested preparation",
                });
            }
        }
        Self::reserve_table(
            &mut self.fragment_map_store_overrides,
            self.pending_fragment_overrides.len(),
            true,
            "prepared Fragment map Store overrides",
            budget,
        )?;
        for (owner, locus, store) in self.pending_fragment_overrides.drain(..) {
            if self
                .fragment_map_store_overrides
                .insert((owner, locus), store)
                .is_some()
            {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        }
        Ok(())
    }

    fn prepare_module_literal_fragment_schedule(
        &mut self,
        roots: &[&PersistentRoot],
        stores: &[Arc<PersistentMapStore>],
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        let mut first = None;
        let mut identity = None;
        let mut resolved = Vec::new();
        for &root in roots {
            let Some(root_identity) = root.fragment_storage_identity() else {
                continue;
            };
            if identity.is_some_and(|identity| identity != root_identity) {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "activated module semantic roots must share one Fragment backing",
                });
            }
            first.get_or_insert(root);
            identity = Some(root_identity);
            Self::reserve_vec(
                &mut resolved,
                1,
                true,
                "activated semantic Fragment cohort roots",
                budget,
            )?;
            resolved.push(
                root.resolve_fragment()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
            );
        }
        if let Some(root) = first {
            self.register_fragment_root_with_schedule_roots(root, Some(&resolved), budget)?;
        }
        if !stores.is_empty() && self.fragment_edges.len() != 1 {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "activated module semantic roots must share one Fragment backing",
            });
        }
        if !stores.is_empty() {
            let mut loci = Vec::new();
            Self::reserve_vec(
                &mut loci,
                stores.len(),
                true,
                "activated semantic HAMT lineage loci",
                budget,
            )?;
            let lineage = self.fragment_edges[0]
                .module_literal_map_lineage()
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                    message: "activated module HAMT stores require retained map lineage",
                })?;
            if lineage.large_postorder().len() != stores.len() {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "activated module HAMT Store cohort differs from lineage",
                });
            }
            for state_index in 0..stores.len() {
                loci.push(
                    lineage
                        .large_map(state_index)
                        .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                            message: "activated module HAMT state has no lineage locus",
                        })?
                        .0,
                );
            }
            let owner = SemanticFragmentOwnerLocus(0);
            Self::reserve_table(
                &mut self.fragment_map_store_overrides,
                stores.len(),
                self.allow_growth,
                "activated semantic Fragment map Store overrides",
                budget,
            )?;
            for (locus, store) in loci.into_iter().zip(stores) {
                let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(store));
                let simultaneous = self
                    .nested_stores
                    .len()
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.record_nested_edge_clone(simultaneous)?;
                let store = self.register_nested_edge(edge, budget)?;
                if self
                    .fragment_map_store_overrides
                    .insert((owner, locus), store)
                    .is_some()
                {
                    return Err(PersistentMapRejection::InvalidHamtInvariant {
                        message: "activated module HAMT locus was registered twice",
                    });
                }
            }
        }
        Ok(())
    }

    fn prepared_source<'source>(
        &'source self,
        root: &'source PersistentRoot,
    ) -> Result<PreparedSemanticSource<'source>, PersistentMapRejection> {
        let prepared_root = match root.project()? {
            PersistentRootProjection::Inline(immediate) => PreparedSemanticRoot::Inline(immediate),
            PersistentRootProjection::Fragment { resolved, .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let owner = self
                    .fragment_edge_indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                PreparedSemanticRoot::Object(PreparedSemanticObject::Fragment {
                    owner: SemanticFragmentOwnerLocus(owner),
                    object: resolved,
                })
            }
            PersistentRootProjection::NestedMap => {
                let edge = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let store = self
                    .nested_store_indices
                    .get(&edge.identity())
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                PreparedSemanticRoot::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                ))
            }
        };
        Ok(PreparedSemanticSource {
            root: prepared_root,
            owners: PreparedSemanticOwners::Dense {
                fragment_edges: &self.fragment_edges,
                nested_stores: &self.nested_stores,
            },
            fragment_edge_indices: PreparedFragmentOwnerIndices::Canonical(
                &self.fragment_edge_indices,
            ),
            fragment_owner_schedule_indices: PreparedFragmentScheduleIndices::Canonical(
                &self.fragment_owner_schedule_indices,
            ),
            fragment_schedules: PreparedFragmentSchedules::Canonical(&self.fragment_schedules),
            fragment_map_store_overrides: Some(&self.fragment_map_store_overrides),
            available_stores: None,
            nested_store_indices: &self.nested_store_indices,
            nested_orders: PreparedNestedOrders::Canonical(&self.nested_orders),
            nested_entry_checkpoints: &self.nested_entry_checkpoints,
            nested_order_indices: &self.nested_order_indices,
        })
    }

    fn work(&self) -> SemanticWork {
        self.accumulated
    }

    fn fragment_schedule_retained_totals(&self) -> Result<(u64, u64), PersistentMapRejection> {
        let mut payload = payload_bytes(
            self.fragment_schedules.capacity(),
            size_of::<CanonicalFragmentMapSchedule>(),
        )?
        .checked_add(payload_bytes(
            self.fragment_schedule_indices.capacity(),
            size_of::<(UniqueFragmentIdentity, Option<usize>)>(),
        )?)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut allocations = u64::from(self.fragment_schedules.capacity() != 0)
            .checked_add(u64::from(self.fragment_schedule_indices.capacity() != 0))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        payload = payload
            .checked_add(self.fragment_schedule_report_totals.0)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        allocations = allocations
            .checked_add(self.fragment_schedule_report_totals.1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        Ok((payload, allocations))
    }

    fn bulk_latched_known_payload_bytes(&self) -> Result<usize, PersistentMapRejection> {
        let mut bytes = 0_usize;
        for (capacity, element_bytes) in [
            (
                self.prepared_hash_tasks.capacity(),
                size_of::<OtpHashTask<PreparedSemanticObject>>(),
            ),
            (
                self.prepared_hash_visits.capacity(),
                size_of::<(PreparedSemanticObject, OtpHashVisit)>(),
            ),
            (
                self.prepared_pair_tasks.capacity(),
                size_of::<PreparedPairTask>(),
            ),
            (
                self.prepared_pair_seen.capacity(),
                size_of::<(
                    (PreparedSemanticObject, PreparedSemanticObject),
                    EqualityVisit,
                )>(),
            ),
            (
                self.fragment_edges.capacity(),
                size_of::<PersistentFragmentSemanticEdge>(),
            ),
            (
                self.fragment_edge_indices.capacity(),
                size_of::<(UniqueFragmentIdentity, usize)>(),
            ),
            (
                self.fragment_owner_schedule_indices.capacity(),
                size_of::<Option<usize>>(),
            ),
            (
                self.fragment_map_store_overrides.capacity(),
                size_of::<((SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize)>(),
            ),
            (
                self.fragment_signature_identities.capacity(),
                size_of::<UniqueFragmentIdentity>(),
            ),
            (
                self.nested_stores.capacity(),
                size_of::<PersistentNestedStoreEdge>(),
            ),
            (
                self.nested_store_indices.capacity(),
                size_of::<(PersistentNestedStoreIdentity, usize)>(),
            ),
            (self.nested_plan_store_roots.capacity(), size_of::<usize>()),
            (
                self.nested_plan_store_reachable.capacity(),
                size_of::<bool>(),
            ),
            (
                self.nested_plan_reachability_stack.capacity(),
                size_of::<usize>(),
            ),
            (
                self.nested_orders.capacity(),
                size_of::<Option<NestedMapOrder>>(),
            ),
            (
                self.nested_dependency_ranges.capacity(),
                size_of::<NestedDependencyRange>(),
            ),
            (self.nested_dependencies.capacity(), size_of::<usize>()),
            (
                self.nested_visit_states.capacity(),
                size_of::<NestedVisitState>(),
            ),
            (
                self.nested_dfs_stack.capacity(),
                size_of::<NestedDfsFrame>(),
            ),
            (self.nested_postorder.capacity(), size_of::<usize>()),
            (
                self.nested_entry_checkpoints.capacity(),
                size_of::<OtpHamtCursorCheckpoint>(),
            ),
            (self.nested_order_indices.capacity(), size_of::<usize>()),
            (self.nested_current_order.capacity(), size_of::<usize>()),
            (self.nested_sort_scratch.capacity(), size_of::<usize>()),
        ] {
            bytes = bytes
                .checked_add(
                    capacity
                        .checked_mul(element_bytes)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        bytes = bytes
            .checked_add(
                usize::try_from(self.fragment_schedule_retained_totals()?.0)
                    .map_err(|_| PersistentMapRejection::CounterOverflow)?,
            )
            .and_then(|bytes| bytes.checked_add(self.prepared_fragment_store_payload_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        Ok(bytes)
    }

    fn prune_fragment_schedules_to_selected(
        &mut self,
        selected: &[(usize, usize)],
        signatures: &[SemanticRootSignature],
    ) -> Result<(), PersistentMapRejection> {
        let mut keep = SemanticTable::<UniqueFragmentIdentity, ()>::default();
        let required = selected.iter().try_fold(0_usize, |count, (key, _)| {
            count
                .checked_add(
                    signatures
                        .get(*key)
                        .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                            message: "selected key has no semantic signature",
                        })?
                        .fragment_identity_count,
                )
                .ok_or(PersistentMapRejection::CounterOverflow)
        })?;
        Self::reserve_table(
            &mut keep,
            required,
            true,
            "persistent bulk selected Fragment identities",
            None,
        )?;
        for (key, _) in selected {
            let signature =
                signatures
                    .get(*key)
                    .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                        message: "selected key has no semantic signature",
                    })?;
            let end = signature
                .fragment_identity_start
                .checked_add(signature.fragment_identity_count)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let identities = self
                .fragment_signature_identities
                .get(signature.fragment_identity_start..end)
                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                    message: "selected key Fragment identity range is invalid",
                })?;
            for identity in identities {
                keep.insert(*identity, ());
            }
        }
        for identity in keep.keys() {
            if !self.fragment_schedule_indices.contains_key(identity) {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "selected Fragment identity has no semantic validation",
                });
            }
        }
        let report_totals = self
            .fragment_schedules
            .iter()
            .filter(|schedule| keep.contains_key(&schedule.identity))
            .try_fold((0, 0), |totals, schedule| {
                checked_fragment_schedule_report_totals(totals, &schedule.report)
            })?;
        let retained_schedule_count = self
            .fragment_schedules
            .iter()
            .filter(|schedule| keep.contains_key(&schedule.identity))
            .count();
        let mut schedules = Vec::new();
        Self::reserve_vec(
            &mut schedules,
            retained_schedule_count,
            true,
            "persistent bulk compact Fragment schedules",
            None,
        )?;
        let mut indices = SemanticTable::<UniqueFragmentIdentity, Option<usize>>::default();
        Self::reserve_table(
            &mut indices,
            keep.len(),
            true,
            "persistent bulk compact Fragment schedule index",
            None,
        )?;
        let live = usize_u64(self.bulk_latched_known_payload_bytes()?)?;
        let compact_payload = payload_bytes(
            schedules.capacity(),
            size_of::<CanonicalFragmentMapSchedule>(),
        )?
        .checked_add(payload_bytes(
            indices.capacity(),
            size_of::<(UniqueFragmentIdentity, Option<usize>)>(),
        )?)
        .and_then(|bytes| {
            bytes.checked_add(
                payload_bytes(keep.capacity(), size_of::<(UniqueFragmentIdentity, ())>()).ok()?,
            )
        })
        .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.fragment_schedule_builder_peak = self.fragment_schedule_builder_peak.max(
            live.checked_add(compact_payload)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        for schedule in self.fragment_schedules.drain(..) {
            if keep.contains_key(&schedule.identity) {
                let index = schedules.len();
                indices.insert(schedule.identity, Some(index));
                schedules.push(schedule);
            }
        }
        for identity in keep.keys() {
            if !indices.contains_key(identity) {
                indices.insert(*identity, None);
            }
        }
        self.fragment_schedules = schedules;
        self.fragment_schedule_report_totals = report_totals;
        self.fragment_schedule_indices = indices;
        self.fragment_signature_identities = Vec::new();
        let prune_peak = self.fragment_schedule_builder_peak;
        self.accumulated = self.accumulated.checked_add(SemanticWork {
            scratch_peak_known_payload_bytes: prune_peak,
            hash_table_bucket_layout_unavailable: true,
            allocator_header_bytes_unavailable: true,
            ..SemanticWork::default()
        })?;
        self.fragment_schedule_builder_peak = 0;
        Ok(())
    }

    fn finish_bulk_preparation(
        &mut self,
        pair_seen_bound: usize,
        pair_task_bound: usize,
        nested: NestedSemanticBounds,
        configured_known_payload_bytes: usize,
    ) -> Result<(), PersistentMapRejection> {
        if !self.prepared_hash_tasks.is_empty()
            || !self.prepared_hash_visits.is_empty()
            || !self.prepared_pair_tasks.is_empty()
            || !self.prepared_pair_seen.is_empty()
            || !self.fragment_edges.is_empty()
            || !self.fragment_edge_indices.is_empty()
            || !self.fragment_owner_schedule_indices.is_empty()
            || !self.nested_stores.is_empty()
            || !self.nested_store_indices.is_empty()
            || !self.nested_orders.is_empty()
            || !self.nested_dependency_ranges.is_empty()
            || !self.nested_dependencies.is_empty()
            || !self.nested_visit_states.is_empty()
            || !self.nested_dfs_stack.is_empty()
            || !self.nested_postorder.is_empty()
            || !self.nested_entry_checkpoints.is_empty()
            || !self.nested_order_indices.is_empty()
            || !self.nested_current_order.is_empty()
            || !self.nested_sort_scratch.is_empty()
        {
            return Err(PersistentMapRejection::SemanticContract {
                message: "bulk semantic workspace was not reset before latching",
            });
        }
        self.clear_nested_operation();

        let retained_pair_seen_slots = pair_seen_bound.max(self.prepared_pair_seen.capacity());
        let retained_pair_task_slots = pair_task_bound.max(self.prepared_pair_tasks.capacity());
        let retained_fragment_owner_slots = nested
            .fragment_owner_count
            .max(self.fragment_edges.capacity())
            .max(self.fragment_edge_indices.capacity())
            .max(self.fragment_owner_schedule_indices.capacity());
        let (retained_fragment_schedule_payload_bytes, _) =
            self.fragment_schedule_retained_totals()?;
        let retained_nested_store_slots = nested.store_count.max(
            self.nested_stores
                .capacity()
                .max(self.nested_store_indices.capacity())
                .max(self.nested_orders.capacity())
                .max(self.nested_dependency_ranges.capacity())
                .max(self.nested_visit_states.capacity())
                .max(self.nested_dfs_stack.capacity())
                .max(self.nested_postorder.capacity()),
        );
        let retained_nested_entry_slots = nested.entry_count.max(
            self.nested_entry_checkpoints
                .capacity()
                .max(self.nested_order_indices.capacity()),
        );
        let retained_nested_dependency_slots = nested
            .dependency_count
            .max(self.nested_dependencies.capacity());
        let mut required_known_payload_bytes = retained_pair_seen_slots
            .checked_mul(size_of::<(
                (PreparedSemanticObject, PreparedSemanticObject),
                EqualityVisit,
            )>())
            .and_then(|bytes| {
                retained_pair_task_slots
                    .checked_mul(size_of::<PreparedPairTask>())
                    .and_then(|tasks| bytes.checked_add(tasks))
            })
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        required_known_payload_bytes = required_known_payload_bytes
            .checked_add(
                nested
                    .fragment_owner_count
                    .max(self.fragment_edges.capacity())
                    .checked_mul(size_of::<PersistentFragmentSemanticEdge>())
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .and_then(|bytes| {
                bytes.checked_add(
                    nested
                        .fragment_owner_count
                        .max(self.fragment_edge_indices.capacity())
                        .checked_mul(size_of::<(UniqueFragmentIdentity, usize)>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    nested
                        .fragment_owner_count
                        .max(self.fragment_owner_schedule_indices.capacity())
                        .checked_mul(size_of::<Option<usize>>())?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(usize::try_from(retained_fragment_schedule_payload_bytes).ok()?)
            })
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for (count, element_bytes) in [
            (
                nested.store_count.max(self.nested_stores.capacity()),
                size_of::<PersistentNestedStoreEdge>(),
            ),
            (
                nested.store_count.max(self.nested_store_indices.capacity()),
                size_of::<(PersistentNestedStoreIdentity, usize)>(),
            ),
            (
                nested.store_count.max(self.nested_orders.capacity()),
                size_of::<Option<NestedMapOrder>>(),
            ),
            (
                nested
                    .store_count
                    .max(self.nested_dependency_ranges.capacity()),
                size_of::<NestedDependencyRange>(),
            ),
            (
                nested
                    .dependency_count
                    .max(self.nested_dependencies.capacity()),
                size_of::<usize>(),
            ),
            (
                nested.store_count.max(self.nested_visit_states.capacity()),
                size_of::<NestedVisitState>(),
            ),
            (
                nested.store_count.max(self.nested_dfs_stack.capacity()),
                size_of::<NestedDfsFrame>(),
            ),
            (
                nested.store_count.max(self.nested_postorder.capacity()),
                size_of::<usize>(),
            ),
            (
                nested
                    .entry_count
                    .max(self.nested_entry_checkpoints.capacity()),
                size_of::<OtpHamtCursorCheckpoint>(),
            ),
            (
                nested.entry_count.max(self.nested_order_indices.capacity()),
                size_of::<usize>(),
            ),
            (
                nested.max_map_len.max(self.nested_current_order.capacity()),
                size_of::<usize>(),
            ),
            (
                nested.max_map_len.max(self.nested_sort_scratch.capacity()),
                size_of::<usize>(),
            ),
        ] {
            required_known_payload_bytes = required_known_payload_bytes
                .checked_add(
                    count
                        .checked_mul(element_bytes)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        if required_known_payload_bytes > configured_known_payload_bytes {
            return Err(PersistentMapRejection::SemanticWorkspaceLimit {
                required_pair_visits: retained_pair_seen_slots,
                required_task_slots: retained_pair_task_slots,
                required_fragment_owner_slots: retained_fragment_owner_slots,
                retained_fragment_schedule_count: self.fragment_schedules.len(),
                retained_fragment_schedule_payload_bytes,
                required_nested_store_slots: retained_nested_store_slots,
                required_nested_entry_slots: retained_nested_entry_slots,
                required_nested_dependency_slots: retained_nested_dependency_slots,
                required_known_payload_bytes,
                configured_known_payload_bytes,
            });
        }
        #[cfg(test)]
        if pair_task_bound > self.prepared_pair_tasks.capacity() {
            record_pair_latch_reserve_attempt();
        }
        Self::reserve_vec(
            &mut self.prepared_pair_tasks,
            pair_task_bound,
            true,
            "persistent bulk semantic pair tasks",
            None,
        )?;
        #[cfg(test)]
        if pair_seen_bound > self.prepared_pair_seen.capacity() {
            record_pair_latch_reserve_attempt();
        }
        Self::reserve_table(
            &mut self.prepared_pair_seen,
            pair_seen_bound,
            true,
            "persistent bulk semantic pair visits",
            None,
        )?;
        Self::reserve_vec(
            &mut self.fragment_edges,
            nested.fragment_owner_count,
            true,
            "persistent Fragment semantic owner edges",
            None,
        )?;
        Self::reserve_table(
            &mut self.fragment_edge_indices,
            nested.fragment_owner_count,
            true,
            "persistent Fragment semantic owner index",
            None,
        )?;
        Self::reserve_vec(
            &mut self.fragment_owner_schedule_indices,
            nested.fragment_owner_count,
            true,
            "persistent Fragment semantic owner schedules",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_stores,
            nested.store_count,
            true,
            "persistent nested semantic Store edges",
            None,
        )?;
        Self::reserve_table(
            &mut self.nested_store_indices,
            nested.store_count,
            true,
            "persistent nested semantic Store identity index",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_plan_store_roots,
            nested.store_count,
            true,
            "persistent semantic plan Store roots",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_plan_store_reachable,
            nested.store_count,
            true,
            "persistent semantic plan Store reachability",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_plan_reachability_stack,
            nested.dependency_count,
            true,
            "persistent semantic plan Store reachability stack",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_orders,
            nested.store_count,
            true,
            "persistent nested semantic map plans",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_dependency_ranges,
            nested.store_count,
            true,
            "persistent nested semantic dependency ranges",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_dependencies,
            nested.dependency_count,
            true,
            "persistent nested semantic dependencies",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_visit_states,
            nested.store_count,
            true,
            "persistent nested semantic visit states",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_dfs_stack,
            nested.store_count,
            true,
            "persistent nested semantic DFS stack",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_postorder,
            nested.store_count,
            true,
            "persistent nested semantic postorder",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_entry_checkpoints,
            nested.entry_count,
            true,
            "persistent nested semantic entry checkpoints",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_order_indices,
            nested.entry_count,
            true,
            "persistent nested semantic ordered indices",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_current_order,
            nested.max_map_len,
            true,
            "persistent nested semantic current order",
            None,
        )?;
        Self::reserve_vec(
            &mut self.nested_sort_scratch,
            nested.max_map_len,
            true,
            "persistent nested semantic sort scratch",
            None,
        )?;
        let actual_known_payload_bytes = self.bulk_latched_known_payload_bytes()?;
        if actual_known_payload_bytes > configured_known_payload_bytes {
            return Err(PersistentMapRejection::SemanticWorkspaceLimit {
                required_pair_visits: self.prepared_pair_seen.capacity(),
                required_task_slots: self.prepared_pair_tasks.capacity(),
                required_fragment_owner_slots: self
                    .fragment_edges
                    .capacity()
                    .max(self.fragment_edge_indices.capacity())
                    .max(self.fragment_owner_schedule_indices.capacity()),
                retained_fragment_schedule_count: self.fragment_schedules.len(),
                retained_fragment_schedule_payload_bytes,
                required_nested_store_slots: self
                    .nested_stores
                    .capacity()
                    .max(self.nested_store_indices.capacity())
                    .max(self.nested_orders.capacity())
                    .max(self.nested_dependency_ranges.capacity())
                    .max(self.nested_visit_states.capacity())
                    .max(self.nested_dfs_stack.capacity())
                    .max(self.nested_postorder.capacity()),
                required_nested_entry_slots: self
                    .nested_entry_checkpoints
                    .capacity()
                    .max(self.nested_order_indices.capacity()),
                required_nested_dependency_slots: self.nested_dependencies.capacity(),
                required_known_payload_bytes: actual_known_payload_bytes,
                configured_known_payload_bytes,
            });
        }
        self.allow_growth = false;
        Ok(())
    }

    fn clear_nested_operation(&mut self) {
        self.fragment_edges.clear();
        self.fragment_edge_indices.clear();
        self.fragment_owner_schedule_indices.clear();
        self.fragment_map_store_overrides.clear();
        self.pending_fragment_overrides.clear();
        self.prepared_fragment_store_payload_bytes = 0;
        self.fragment_edge_clone_operations = 0;
        self.fragment_edge_peak = 0;
        self.fragment_schedule_builder_peak = 0;
        self.nested_stores.clear();
        self.nested_store_indices.clear();
        self.nested_plan_store_roots.clear();
        self.nested_plan_store_reachable.clear();
        self.nested_plan_reachability_stack.clear();
        self.nested_orders.clear();
        self.nested_dependency_ranges.clear();
        self.nested_dependencies.clear();
        self.nested_visit_states.clear();
        self.nested_dfs_stack.clear();
        self.nested_postorder.clear();
        self.nested_entry_checkpoints.clear();
        self.nested_order_indices.clear();
        self.nested_current_order.clear();
        self.nested_sort_scratch.clear();
        self.nested_store_edge_clone_operations = 0;
        self.nested_store_edge_peak = 0;
        self.nested_operation_active = false;
    }

    fn record_nested_edge_clone(
        &mut self,
        simultaneous_edges: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.nested_store_edge_clone_operations = self
            .nested_store_edge_clone_operations
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.nested_store_edge_peak = self.nested_store_edge_peak.max(simultaneous_edges);
        Ok(())
    }

    fn clone_registered_edge(
        &mut self,
        index: usize,
        already_live_operation_edges: usize,
    ) -> Result<PersistentNestedStoreEdge, PersistentMapRejection> {
        let edge = self
            .nested_stores
            .get(index)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "nested semantic Store index is outside the registry",
            })?
            .clone_for_semantic_operation();
        let simultaneous = self
            .nested_stores
            .len()
            .checked_add(already_live_operation_edges)
            .and_then(|count| count.checked_add(1))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.record_nested_edge_clone(simultaneous)?;
        Ok(edge)
    }

    fn register_nested_edge(
        &mut self,
        edge: PersistentNestedStoreEdge,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<usize, PersistentMapRejection> {
        let identity = edge.identity();
        if let Some(index) = self.nested_store_indices.get(&identity).copied() {
            return Ok(index);
        }
        Self::reserve_vec(
            &mut self.nested_stores,
            1,
            self.allow_growth,
            "persistent nested semantic Store edges",
            budget,
        )?;
        Self::reserve_vec(
            &mut self.nested_orders,
            1,
            self.allow_growth,
            "persistent nested semantic map plans",
            budget,
        )?;
        Self::reserve_vec(
            &mut self.nested_visit_states,
            1,
            self.allow_growth,
            "persistent nested semantic visit states",
            budget,
        )?;
        Self::reserve_table(
            &mut self.nested_store_indices,
            1,
            self.allow_growth,
            "persistent nested semantic Store identity index",
            budget,
        )?;
        let index = self.nested_stores.len();
        self.nested_stores.push(edge);
        self.nested_orders.push(None);
        self.nested_visit_states.push(NestedVisitState::Unseen);
        self.nested_store_indices.insert(identity, index);
        self.nested_store_edge_peak = self.nested_store_edge_peak.max(self.nested_stores.len());
        Ok(index)
    }

    fn register_nested_root(
        &mut self,
        root: &PersistentRoot,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<Option<usize>, PersistentMapRejection> {
        let Some(source) = root.nested_store_edge() else {
            return Ok(None);
        };
        self.nested_operation_active = true;
        let edge = source.clone_for_semantic_operation();
        let simultaneous = self
            .nested_stores
            .len()
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.record_nested_edge_clone(simultaneous)?;
        let index = self.register_nested_edge(edge, budget)?;
        Self::reserve_vec(
            &mut self.nested_plan_store_roots,
            1,
            self.allow_growth,
            "persistent semantic plan Store roots",
            budget,
        )?;
        self.nested_plan_store_roots.push(index);
        Ok(Some(index))
    }

    fn entry_at_nested_location(
        edge: &PersistentNestedStoreEdge,
        location: NestedRootLocation,
    ) -> Result<&OtpHamtEntry<PersistentRoot, PersistentRoot>, PersistentMapRejection> {
        edge.store()
            .map
            .entry_from_checkpoint(location.checkpoint)
            .map_err(|_| PersistentMapRejection::InvalidHamtInvariant {
                message: "nested semantic entry checkpoint is invalid",
            })
    }

    fn prepare_nested_maps(
        &mut self,
        roots: &[&PersistentRoot],
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        for root in roots {
            if !self.complete_literal_roots
                && let [left, right] = roots
                && let Some(identity) = left.fragment_storage_identity()
                && right.fragment_storage_identity() == Some(identity)
                && !self.fragment_edge_indices.contains_key(&identity)
            {
                // Comparisons can select distinct roots in one shared
                // backing. Prepare both operands before caching by identity;
                // unrelated module literals remain outside this operation.
                let resolve = |root: &PersistentRoot| {
                    root.resolve_fragment()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                };
                let resolved = [resolve(left)?, resolve(right)?];
                self.register_fragment_root_with_schedule_roots(root, Some(&resolved), budget)?;
            } else {
                self.register_fragment_root(root, budget)?;
            }
            self.register_nested_root(root, budget)?;
        }
        let mut scan = 0_usize;
        while scan < self.nested_stores.len() {
            let edge = self.clone_registered_edge(scan, 0)?;
            Self::reserve_vec(
                &mut self.nested_dependency_ranges,
                1,
                self.allow_growth,
                "persistent nested semantic dependency ranges",
                budget,
            )?;
            let start = self.nested_dependencies.len();
            for entry in edge.store().map.iter() {
                for root in [entry.key(), entry.value()] {
                    self.register_fragment_root(root, budget)?;
                    if let Some(source) = root.nested_store_edge() {
                        Self::reserve_vec(
                            &mut self.nested_dependencies,
                            1,
                            self.allow_growth,
                            "persistent nested semantic dependencies",
                            budget,
                        )?;
                        let child = source.clone_for_semantic_operation();
                        let simultaneous = self
                            .nested_stores
                            .len()
                            .checked_add(2)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.record_nested_edge_clone(simultaneous)?;
                        let child = self.register_nested_edge(child, budget)?;
                        self.nested_dependencies.push(child);
                    }
                }
            }
            drop(edge);
            self.nested_dependency_ranges.push(NestedDependencyRange {
                start,
                len: self.nested_dependencies.len() - start,
            });
            scan += 1;
        }

        Self::reserve_vec(
            &mut self.nested_plan_store_reachable,
            self.nested_stores.len(),
            self.allow_growth,
            "persistent semantic plan Store reachability",
            budget,
        )?;
        self.nested_plan_store_reachable
            .resize(self.nested_stores.len(), false);
        self.nested_plan_store_roots.sort_unstable();
        self.nested_plan_store_roots.dedup();
        Self::reserve_vec(
            &mut self.nested_plan_reachability_stack,
            self.nested_dependencies.len(),
            self.allow_growth,
            "persistent semantic plan Store reachability stack",
            budget,
        )?;
        for source in self.nested_plan_store_roots.iter().copied() {
            let range = *self.nested_dependency_ranges.get(source).ok_or(
                PersistentMapRejection::InvalidHamtInvariant {
                    message: "semantic plan source Store dependency range is absent",
                },
            )?;
            let end = range
                .start
                .checked_add(range.len)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.nested_plan_reachability_stack.extend(
                self.nested_dependencies
                    .get(range.start..end)
                    .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                        message: "semantic plan source Store dependencies are absent",
                    })?
                    .iter()
                    .copied(),
            );
        }
        while let Some(store) = self.nested_plan_reachability_stack.pop() {
            let reachable = self.nested_plan_store_reachable.get_mut(store).ok_or(
                PersistentMapRejection::InvalidHamtInvariant {
                    message: "semantic plan Store root is outside the dense registry",
                },
            )?;
            if *reachable {
                continue;
            }
            *reachable = true;
            if self.nested_plan_store_roots.binary_search(&store).is_ok() {
                continue;
            }
            let range = *self.nested_dependency_ranges.get(store).ok_or(
                PersistentMapRejection::InvalidHamtInvariant {
                    message: "semantic plan Store dependency range is absent",
                },
            )?;
            self.nested_plan_reachability_stack.extend(
                self.nested_dependencies[range.start..range.start + range.len]
                    .iter()
                    .copied(),
            );
        }

        let store_count = self.nested_stores.len();
        Self::reserve_vec(
            &mut self.nested_dfs_stack,
            store_count,
            self.allow_growth,
            "persistent nested semantic DFS stack",
            budget,
        )?;
        Self::reserve_vec(
            &mut self.nested_postorder,
            store_count,
            self.allow_growth,
            "persistent nested semantic postorder",
            budget,
        )?;
        for start in 0..store_count {
            if self.nested_visit_states[start] != NestedVisitState::Unseen {
                continue;
            }
            self.nested_visit_states[start] = NestedVisitState::Visiting;
            self.nested_dfs_stack.push(NestedDfsFrame {
                store: start,
                next_dependency: 0,
            });
            while let Some(frame_index) = self.nested_dfs_stack.len().checked_sub(1) {
                let frame = self.nested_dfs_stack[frame_index];
                let range = self.nested_dependency_ranges[frame.store];
                if frame.next_dependency < range.len {
                    self.nested_dfs_stack[frame_index].next_dependency += 1;
                    let child = self.nested_dependencies[range.start + frame.next_dependency];
                    match self.nested_visit_states[child] {
                        NestedVisitState::Unseen => {
                            self.nested_visit_states[child] = NestedVisitState::Visiting;
                            self.nested_dfs_stack.push(NestedDfsFrame {
                                store: child,
                                next_dependency: 0,
                            });
                        }
                        NestedVisitState::Visiting => {
                            return Err(PersistentMapRejection::CyclicNestedMapGraph);
                        }
                        NestedVisitState::Done => {}
                    }
                    continue;
                }
                self.nested_dfs_stack.pop();
                self.nested_visit_states[frame.store] = NestedVisitState::Done;
                self.nested_postorder.push(frame.store);
            }
        }

        for postorder_index in 0..self.nested_postorder.len() {
            let store_index = self.nested_postorder[postorder_index];
            let edge = self.clone_registered_edge(store_index, 0)?;
            let len = edge.store().len();
            Self::reserve_vec(
                &mut self.nested_entry_checkpoints,
                len,
                self.allow_growth,
                "persistent nested semantic entry checkpoints",
                budget,
            )?;
            let checkpoint_start = self.nested_entry_checkpoints.len();
            let mut cursor = edge.store().map.cursor().map_err(map_cursor_error)?;
            while cursor.current().is_some() {
                let checkpoint =
                    cursor
                        .checkpoint()
                        .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                            message: "nested semantic cursor lost its current checkpoint",
                        })?;
                self.nested_entry_checkpoints.push(checkpoint);
                cursor.advance().map_err(map_cursor_error)?;
            }
            let checkpoint_end = checkpoint_start
                .checked_add(len)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if self.nested_entry_checkpoints.len() != checkpoint_end {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "nested semantic checkpoint count differs from Store length",
                });
            }
            self.nested_current_order.clear();
            Self::reserve_vec(
                &mut self.nested_current_order,
                len,
                self.allow_growth,
                "persistent nested semantic current order",
                budget,
            )?;
            edge.store()
                .order_lineage
                .fill_indices(len, &mut self.nested_current_order)?;
            if edge.store().order_lineage.is_dynamic() {
                let mut current_order = core::mem::take(&mut self.nested_current_order);
                let mut scratch = core::mem::take(&mut self.nested_sort_scratch);
                let reserve = Self::reserve_vec(
                    &mut scratch,
                    len,
                    self.allow_growth,
                    "persistent nested semantic sort scratch",
                    budget,
                );
                if let Err(error) = reserve {
                    self.nested_current_order = current_order;
                    self.nested_sort_scratch = scratch;
                    return Err(error);
                }
                scratch.resize(len, 0);
                let sort = stable_sort_indices(
                    &mut current_order[..len],
                    &mut scratch[..len],
                    |left, right| {
                        let checkpoints =
                            &self.nested_entry_checkpoints[checkpoint_start..checkpoint_end];
                        let left_checkpoint = checkpoints[left];
                        let right_checkpoint = checkpoints[right];
                        self.compare_nested_locations(
                            NestedRootLocation {
                                store: store_index,
                                checkpoint: left_checkpoint,
                                side: NestedRootSide::Key,
                            },
                            NestedRootLocation {
                                store: store_index,
                                checkpoint: right_checkpoint,
                                side: NestedRootSide::Key,
                            },
                            budget,
                        )
                    },
                );
                self.nested_current_order = current_order;
                self.nested_sort_scratch = scratch;
                sort?;
            }
            Self::reserve_vec(
                &mut self.nested_order_indices,
                len,
                self.allow_growth,
                "persistent nested semantic ordered indices",
                budget,
            )?;
            let order_start = self.nested_order_indices.len();
            self.nested_order_indices
                .extend(self.nested_current_order.iter().copied());
            self.nested_orders[store_index] = Some(NestedMapOrder {
                checkpoint_start,
                order_start,
                len,
            });
        }
        self.publish_prepared_fragment_stores(budget)
    }

    fn compare_nested_locations(
        &mut self,
        left: NestedRootLocation,
        right: NestedRootLocation,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<Ordering, PersistentMapRejection> {
        let left_edge = self.clone_registered_edge(left.store, 0)?;
        let right_edge = self.clone_registered_edge(right.store, 1)?;
        let left_entry = Self::entry_at_nested_location(&left_edge, left)?;
        let right_entry = Self::entry_at_nested_location(&right_edge, right)?;
        let left_root = match left.side {
            NestedRootSide::Key => left_entry.key(),
            NestedRootSide::Value => left_entry.value(),
        };
        let right_root = match right.side {
            NestedRootSide::Key => right_entry.key(),
            NestedRootSide::Value => right_entry.value(),
        };
        self.compare_prepared_roots(left_root, right_root, budget)
    }

    fn compare_prepared_roots(
        &mut self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<Ordering, PersistentMapRejection> {
        let (ordering, work) = if let Some(budget) = budget {
            let left_source = self.prepared_source(left)?;
            let right_source = self.prepared_source(right)?;
            exact_semantic_compare_using_budget(&left_source, &right_source, Some(budget))?
        } else {
            let mut tasks = std::mem::take(&mut self.prepared_pair_tasks);
            let mut seen = std::mem::take(&mut self.prepared_pair_seen);
            let result = (|| {
                let left_source = self.prepared_source(left)?;
                let right_source = self.prepared_source(right)?;
                Self::run_prepared_compare(
                    &left_source,
                    &right_source,
                    &mut tasks,
                    &mut seen,
                    self.allow_growth,
                )
            })();
            tasks.clear();
            seen.clear();
            self.prepared_pair_tasks = tasks;
            self.prepared_pair_seen = seen;
            result?
        };
        self.record(work)?;
        Ok(ordering)
    }

    fn finish_nested_operation(&mut self) -> Result<(), PersistentMapRejection> {
        if !self.nested_operation_active {
            self.clear_nested_operation();
            if !self.retain_fragment_schedules {
                self.clear_fragment_schedules();
            }
            return Ok(());
        }
        let result = (|| {
            let (fragment_schedule_payload, fragment_schedule_allocations) =
                self.fragment_schedule_retained_totals()?;
            let live_workspace_payload = usize_u64(self.bulk_latched_known_payload_bytes()?)?;
            let mut work = SemanticWork {
                fragment_edge_clone_operations: self.fragment_edge_clone_operations,
                fragment_edge_peak: usize_u64(self.fragment_edge_peak)?,
                fragment_edge_capacity: usize_u64(self.fragment_edges.capacity())?,
                fragment_edge_index_capacity: usize_u64(self.fragment_edge_indices.capacity())?,
                fragment_owner_schedule_capacity: usize_u64(
                    self.fragment_owner_schedule_indices.capacity(),
                )?,
                fragment_schedule_count: usize_u64(self.fragment_schedules.len())?,
                fragment_schedule_known_payload_bytes: fragment_schedule_payload,
                fragment_schedule_known_allocations: fragment_schedule_allocations,
                nested_store_edge_clone_operations: self.nested_store_edge_clone_operations,
                nested_store_edge_peak: usize_u64(self.nested_store_edge_peak)?,
                nested_store_edge_capacity: usize_u64(self.nested_stores.capacity())?,
                nested_store_index_capacity: usize_u64(self.nested_store_indices.capacity())?,
                nested_order_capacity: usize_u64(self.nested_orders.capacity())?,
                nested_dependency_range_capacity: usize_u64(
                    self.nested_dependency_ranges.capacity(),
                )?,
                nested_dependency_capacity: usize_u64(self.nested_dependencies.capacity())?,
                nested_visit_state_capacity: usize_u64(self.nested_visit_states.capacity())?,
                nested_dfs_stack_capacity: usize_u64(self.nested_dfs_stack.capacity())?,
                nested_postorder_capacity: usize_u64(self.nested_postorder.capacity())?,
                nested_entry_checkpoint_capacity: usize_u64(
                    self.nested_entry_checkpoints.capacity(),
                )?,
                nested_order_index_capacity: usize_u64(self.nested_order_indices.capacity())?,
                nested_current_order_capacity: usize_u64(self.nested_current_order.capacity())?,
                nested_sort_scratch_capacity: usize_u64(self.nested_sort_scratch.capacity())?,
                hash_table_bucket_layout_unavailable: true,
                allocator_header_bytes_unavailable: true,
                ..SemanticWork::default()
            };
            work.scratch_peak_known_payload_bytes =
                live_workspace_payload.max(self.fragment_schedule_builder_peak);
            Ok::<_, PersistentMapRejection>(work)
        })();
        self.clear_nested_operation();
        if !self.retain_fragment_schedules {
            self.clear_fragment_schedules();
        }
        self.accumulated = self.accumulated.checked_add(result?)?;
        Ok(())
    }

    fn run_prepared_hash(
        source: &PreparedSemanticSource<'_>,
        tasks: &mut Vec<OtpHashTask<PreparedSemanticObject>>,
        visited: &mut SemanticTable<PreparedSemanticObject, OtpHashVisit>,
        allow_growth: bool,
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(u64, SemanticWork), PersistentMapRejection> {
        let (hash, report) = otp_internal_hash_with_workspace(
            source,
            source.root_value()?,
            tasks,
            visited,
            allow_growth,
            budget,
        )?;
        Ok((hash, otp_hash_work(report)?))
    }

    fn run_prepared_compare(
        left_source: &PreparedSemanticSource<'_>,
        right_source: &PreparedSemanticSource<'_>,
        tasks: &mut Vec<PreparedPairTask>,
        seen: &mut SemanticTable<(PreparedSemanticObject, PreparedSemanticObject), EqualityVisit>,
        allow_growth: bool,
    ) -> Result<(Ordering, SemanticWork), PersistentMapRejection> {
        tasks.clear();
        seen.clear();
        Self::reserve_vec(
            tasks,
            1,
            allow_growth,
            "prepared semantic compare tasks",
            None,
        )?;
        tasks.push(PreparedPairTask::Roots);
        let mut work = SemanticWork::default();
        let mut task_peak = 1_usize;
        let mut seen_peak = 0_usize;
        let mut outcome = Ordering::Equal;
        while let Some(task) = tasks.pop() {
            let values = match task {
                PreparedPairTask::Roots => {
                    Some((left_source.root_value()?, right_source.root_value()?))
                }
                PreparedPairTask::Fields { left, right, index } => Some((
                    left_source.object_field_value(left, index)?,
                    right_source.object_field_value(right, index)?,
                )),
                PreparedPairTask::Objects(left, right) => {
                    let left_header = left_source.object_header(left)?;
                    let right_header = right_source.object_header(right)?;
                    let header = compare_object_headers(
                        left_source,
                        left,
                        left_header,
                        right_source,
                        right,
                        right_header,
                    )?;
                    if header != Ordering::Equal {
                        outcome = header;
                        break;
                    }
                    match seen.get(&(left, right)).copied() {
                        Some(EqualityVisit::Visiting) => {
                            return Err(match (left, right) {
                                (PreparedSemanticObject::Map(SemanticMapLocation::Store(_)), _)
                                | (_, PreparedSemanticObject::Map(SemanticMapLocation::Store(_))) => {
                                    PersistentMapRejection::CyclicNestedMapGraph
                                }
                                _ => PersistentMapRejection::CyclicFragmentGraph,
                            });
                        }
                        Some(EqualityVisit::Done) => continue,
                        None => {
                            Self::reserve_table(
                                seen,
                                1,
                                allow_growth,
                                "prepared semantic compare visits",
                                None,
                            )?;
                            seen.insert((left, right), EqualityVisit::Visiting);
                        }
                    }
                    let field_count = left_header.value_count();
                    debug_assert_eq!(field_count, right_header.value_count());
                    Self::reserve_vec(
                        tasks,
                        field_count
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                        allow_growth,
                        "prepared semantic compare tasks",
                        None,
                    )?;
                    tasks.push(PreparedPairTask::Finish(left, right));
                    for index in (0..field_count).rev() {
                        tasks.push(PreparedPairTask::Fields { left, right, index });
                    }
                    work.object_visits = work
                        .object_visits
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    work.field_visits = work
                        .field_visits
                        .checked_add(
                            usize_u64(field_count)?
                                .checked_mul(2)
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        )
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    None
                }
                PreparedPairTask::Finish(left, right) => {
                    seen.insert((left, right), EqualityVisit::Done);
                    None
                }
            };
            if let Some((left, right)) = values {
                work.exact_comparisons = work
                    .exact_comparisons
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let left_rank = match &left {
                    SemanticValue::Scalar(scalar) => scalar_rank(scalar),
                    SemanticValue::Object(object) => left_source.object_header(*object)?.rank(),
                };
                let right_rank = match &right {
                    SemanticValue::Scalar(scalar) => scalar_rank(scalar),
                    SemanticValue::Object(object) => right_source.object_header(*object)?.rank(),
                };
                let rank = left_rank.cmp(&right_rank);
                if rank != Ordering::Equal {
                    outcome = rank;
                    break;
                }
                match (left, right) {
                    (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) => {
                        let order = compare_scalars(&left, &right);
                        if order != Ordering::Equal {
                            outcome = order;
                            break;
                        }
                    }
                    (SemanticValue::Object(left), SemanticValue::Object(right)) => {
                        Self::reserve_vec(
                            tasks,
                            1,
                            allow_growth,
                            "prepared semantic compare tasks",
                            None,
                        )?;
                        tasks.push(PreparedPairTask::Objects(left, right));
                    }
                    (
                        SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                        SemanticValue::Object(object),
                    ) => {
                        outcome = empty_tuple_header_order(right_source.object_header(object)?)?;
                        if outcome != Ordering::Equal {
                            break;
                        }
                    }
                    (
                        SemanticValue::Object(object),
                        SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                    ) => {
                        outcome =
                            empty_tuple_header_order(left_source.object_header(object)?)?.reverse();
                        if outcome != Ordering::Equal {
                            break;
                        }
                    }
                    _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
                }
            }
            task_peak = task_peak.max(tasks.len());
            seen_peak = seen_peak.max(seen.len());
        }
        work.equality_stack_peak_len = usize_u64(task_peak)?;
        work.equality_stack_capacity = usize_u64(tasks.capacity())?;
        work.equality_seen_peak_len = usize_u64(seen_peak)?;
        work.equality_seen_capacity = usize_u64(seen.capacity())?;
        work.scratch_peak_known_payload_bytes =
            payload_bytes(tasks.capacity(), size_of::<PreparedPairTask>())?
                .checked_add(payload_bytes(
                    seen.capacity(),
                    size_of::<(
                        (PreparedSemanticObject, PreparedSemanticObject),
                        EqualityVisit,
                    )>(),
                )?)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        work.hash_table_bucket_layout_unavailable = true;
        work.allocator_header_bytes_unavailable = true;
        Ok((outcome, work))
    }

    fn hash_root_inner(
        &mut self,
        _routing: &FixedMapKeyState,
        root: &PersistentRoot,
    ) -> Result<(u64, SemanticRootSignature), PersistentMapRejection> {
        self.prepare_nested_maps(&[root], None)?;
        let mut tasks = std::mem::take(&mut self.prepared_hash_tasks);
        let mut visited = std::mem::take(&mut self.prepared_hash_visits);
        let result = (|| {
            let source = self.prepared_source(root)?;
            Self::run_prepared_hash(&source, &mut tasks, &mut visited, self.allow_growth, None)
        })();
        tasks.clear();
        visited.clear();
        self.prepared_hash_tasks = tasks;
        self.prepared_hash_visits = visited;
        let (hash, work) = result?;
        let signature = SemanticRootSignature {
            object_count: usize::try_from(work.memo_peak_len)
                .map_err(|_| PersistentMapRejection::CounterOverflow)?,
            max_object_arity: usize::try_from(work.maximum_object_arity)
                .map_err(|_| PersistentMapRejection::CounterOverflow)?,
            fragment_backing_count: self.fragment_edges.len(),
            fragment_identity_start: 0,
            fragment_identity_count: 0,
            nested_store_count: self.nested_stores.len(),
            nested_entry_count: self.nested_entry_checkpoints.len(),
            nested_dependency_count: self.nested_dependencies.len(),
            max_nested_map_len: self
                .nested_orders
                .iter()
                .filter_map(|order| order.map(|order| order.len))
                .max()
                .unwrap_or(0),
        };
        self.record(work)?;
        Ok((hash, signature))
    }

    fn compare_roots_inner(
        &mut self,
        left: &PersistentRoot,
        right: &PersistentRoot,
    ) -> Result<Ordering, PersistentMapRejection> {
        self.prepare_nested_maps(&[left, right], None)?;
        let mut tasks = std::mem::take(&mut self.prepared_pair_tasks);
        let mut seen = std::mem::take(&mut self.prepared_pair_seen);
        let result = (|| {
            let left_source = self.prepared_source(left)?;
            let right_source = self.prepared_source(right)?;
            Self::run_prepared_compare(
                &left_source,
                &right_source,
                &mut tasks,
                &mut seen,
                self.allow_growth,
            )
        })();
        tasks.clear();
        seen.clear();
        self.prepared_pair_tasks = tasks;
        self.prepared_pair_seen = seen;
        let (ordering, work) = result?;
        self.record(work)?;
        Ok(ordering)
    }

    fn hash_root(
        &mut self,
        routing: &FixedMapKeyState,
        root: &PersistentRoot,
    ) -> Result<u64, PersistentMapRejection> {
        self.exact_hash_operation(routing, root, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
    }

    fn hash_root_bulk_preparation(
        &mut self,
        routing: &FixedMapKeyState,
        root: &PersistentRoot,
    ) -> Result<u64, PersistentMapRejection> {
        let result = self.hash_root_inner(routing, root).map(|(hash, _)| hash);
        let nested_finish = self.finish_nested_operation();
        match result {
            Err(error) => Err(error),
            Ok(hash) => nested_finish.map(|()| hash),
        }
    }

    #[cfg(test)]
    fn hash_root_with_operation_limit(
        &mut self,
        routing: &FixedMapKeyState,
        root: &PersistentRoot,
        configured_known_payload_bytes: usize,
    ) -> Result<u64, PersistentMapRejection> {
        self.exact_hash_operation(routing, root, configured_known_payload_bytes)
    }

    #[cfg(test)]
    fn exact_equal_with_operation_limit(
        &mut self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        configured_known_payload_bytes: usize,
    ) -> Result<bool, PersistentMapRejection> {
        self.exact_equal_operation(left, right, configured_known_payload_bytes)
    }

    fn hash_root_with_signature(
        &mut self,
        routing: &FixedMapKeyState,
        root: &PersistentRoot,
    ) -> Result<(u64, SemanticRootSignature), PersistentMapRejection> {
        let result = self
            .hash_root_inner(routing, root)
            .and_then(|(hash, mut signature)| {
                if self.retain_fragment_schedules {
                    let start = self.fragment_signature_identities.len();
                    Self::reserve_vec(
                        &mut self.fragment_signature_identities,
                        self.fragment_edges.len(),
                        true,
                        "persistent bulk Fragment identity ledger",
                        None,
                    )?;
                    self.fragment_signature_identities.extend(
                        self.fragment_edges
                            .iter()
                            .map(|edge| edge.fragment_identity()),
                    );
                    signature.fragment_identity_start = start;
                    signature.fragment_identity_count = self.fragment_edges.len();
                    self.fragment_schedule_builder_peak = self
                        .fragment_schedule_builder_peak
                        .max(usize_u64(self.bulk_latched_known_payload_bytes()?)?);
                }
                Ok((hash, signature))
            });
        let nested_finish = self.finish_nested_operation();
        match result {
            Err(error) => Err(error),
            Ok(result) => nested_finish.map(|()| result),
        }
    }

    fn compare_roots(
        &mut self,
        left: &PersistentRoot,
        right: &PersistentRoot,
    ) -> Result<Ordering, PersistentMapRejection> {
        let result = self.compare_roots_inner(left, right);
        let nested_finish = self.finish_nested_operation();
        match result {
            Err(error) => Err(error),
            Ok(result) => nested_finish.map(|()| result),
        }
    }
}

#[derive(Clone, Copy)]
struct PersistentSemantics;

/// Bulk comparisons for an operation-owned Fragment Store share the same
/// source and payload budget as its key hashes and physical construction.
struct PreparedFragmentStoreSemantics<'a> {
    budget: Option<&'a SemanticWorkspaceBudget>,
}

impl KeySemantics<PersistentRoot> for PreparedFragmentStoreSemantics<'_> {
    type Error = PersistentMapRejection;
    type Workspace = PersistentSemanticWorkspace;

    fn strict_eq(
        &self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        workspace: &mut Self::Workspace,
    ) -> Result<bool, Self::Error> {
        let result = (|| {
            workspace.prepare_nested_maps(&[left, right], self.budget)?;
            let left_source = workspace.prepared_source(left)?;
            let right_source = workspace.prepared_source(right)?;
            let fallback_budget =
                SemanticWorkspaceBudget::new(MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
            let budget = self.budget.unwrap_or(&fallback_budget);
            let (equal, work) = semantic_kernel::semantic_equal_using_budget(
                &left_source,
                &right_source,
                SemanticEquality::Exact,
                budget,
            )?;
            workspace.record(work)?;
            Ok(equal)
        })();
        let finish = self.finish_comparison(workspace);
        match result {
            Err(error) => Err(error),
            Ok(equal) => finish.map(|()| equal),
        }
    }

    fn compare(
        &self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        let result = workspace
            .prepare_nested_maps(&[left, right], self.budget)
            .and_then(|()| workspace.compare_prepared_roots(left, right, self.budget));
        let finish = self.finish_comparison(workspace);
        match result {
            Err(error) => Err(error),
            Ok(ordering) => finish.map(|()| ordering),
        }
    }
}

impl PreparedFragmentStoreSemantics<'_> {
    fn finish_comparison(
        &self,
        workspace: &mut PersistentSemanticWorkspace,
    ) -> Result<(), PersistentMapRejection> {
        // Each comparison keeps its vectors for reuse, but clears the plans
        // and their boxed payload. Release only those discarded plan bytes.
        let released = workspace.fragment_schedule_report_totals.0;
        let finish = workspace.finish_nested_operation();
        if let Some(budget) = self.budget {
            budget.release_known_payload_bytes(
                usize::try_from(released).map_err(|_| PersistentMapRejection::CounterOverflow)?,
            )?;
        }
        finish
    }
}

impl BulkKeySemantics<PersistentRoot> for PreparedFragmentStoreSemantics<'_> {
    fn strict_total_compare(
        &self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        self.compare(left, right, workspace)
    }
}

impl KeySemantics<PersistentRoot> for PersistentSemantics {
    type Error = PersistentMapRejection;
    type Workspace = PersistentSemanticWorkspace;

    fn strict_eq(
        &self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        workspace: &mut Self::Workspace,
    ) -> Result<bool, Self::Error> {
        #[cfg(test)]
        FORCE_BULK_SEMANTIC_CONTRACT.with(|armed| {
            armed.set(false);
        });
        workspace.exact_equal_operation(left, right, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
    }

    fn compare(
        &self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        workspace.compare_roots(left, right)
    }
}

impl BulkKeySemantics<PersistentRoot> for PersistentSemantics {
    fn strict_total_compare(
        &self,
        left: &PersistentRoot,
        right: &PersistentRoot,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error> {
        #[cfg(test)]
        if FORCE_BULK_SEMANTIC_CONTRACT.with(Cell::get) {
            return Ok(Ordering::Equal);
        }
        self.compare(left, right, workspace)
    }
}

struct PersistentValueIdentity;

impl ValueIdentity<PersistentRoot> for PersistentValueIdentity {
    fn identical(&self, stored: &PersistentRoot, incoming: &PersistentRoot) -> bool {
        stored.same_storage(incoming)
    }
}

fn map_hamt_error(error: OtpHamtError<PersistentMapRejection>) -> PersistentMapRejection {
    match error {
        OtpHamtError::Semantic(error) => error,
        OtpHamtError::SemanticContract(message) => {
            PersistentMapRejection::SemanticContract { message }
        }
        OtpHamtError::Storage(stage) => PersistentMapRejection::Storage { stage },
        OtpHamtError::DuplicateKey => PersistentMapRejection::DuplicateKey,
        OtpHamtError::MissingKey => PersistentMapRejection::MissingKey,
        OtpHamtError::Invariant(message) => {
            PersistentMapRejection::InvalidHamtInvariant { message }
        }
    }
}

fn map_cursor_error(error: OtpHamtError<Infallible>) -> PersistentMapRejection {
    match error {
        OtpHamtError::Semantic(never) => match never {},
        OtpHamtError::SemanticContract(message) => {
            PersistentMapRejection::SemanticContract { message }
        }
        OtpHamtError::Storage(stage) => PersistentMapRejection::Storage { stage },
        OtpHamtError::DuplicateKey => PersistentMapRejection::DuplicateKey,
        OtpHamtError::MissingKey => PersistentMapRejection::MissingKey,
        OtpHamtError::Invariant(message) => {
            PersistentMapRejection::InvalidHamtInvariant { message }
        }
    }
}

fn map_snapshot_resume_error(error: OtpHamtResumeError) -> PersistentMapRejection {
    let message = match error {
        OtpHamtResumeError::InvalidCheckpoint(message) | OtpHamtResumeError::Invariant(message) => {
            message
        }
    };
    PersistentMapRejection::InvalidHamtInvariant { message }
}

fn ensure_vm_and_exclusive(
    vm: &VmIdentityDomain,
    root: &PersistentRoot,
) -> Result<(), PersistentMapRejection> {
    if !root.belongs_to_vm(vm) {
        return Err(PersistentMapRejection::ForeignRoot);
    }
    if !root.has_exclusive_table_value_source() {
        return Err(PersistentMapRejection::AliasedIndependentCohorts);
    }
    if !root.has_exclusive_fragment_backing() {
        return Err(PersistentMapRejection::SharedFragmentCohort {
            strong_count: root.fragment_backing_strong_count().unwrap_or(0),
        });
    }
    Ok(())
}

fn ensure_exclusive(root: &PersistentRoot) -> Result<(), PersistentMapRejection> {
    if !root.has_exclusive_table_value_source() {
        return Err(PersistentMapRejection::AliasedIndependentCohorts);
    }
    if !root.has_exclusive_fragment_backing() {
        return Err(PersistentMapRejection::SharedFragmentCohort {
            strong_count: root.fragment_backing_strong_count().unwrap_or(0),
        });
    }
    Ok(())
}

fn reserve_ordered_materialization<T>(
    values: &mut Vec<T>,
    additional: usize,
    stage: &'static str,
    ordinal: usize,
) -> Result<(), PersistentMapRejection> {
    if additional == 0 {
        return Ok(());
    }
    #[cfg(test)]
    inject_fault(PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal })?;
    #[cfg(not(test))]
    let _ = ordinal;
    values
        .try_reserve_exact(additional)
        .map_err(|_| PersistentMapRejection::Storage { stage })
}

fn reserve_exact_compare<T>(
    values: &mut Vec<T>,
    additional: usize,
    stage: &'static str,
    ordinal: usize,
) -> Result<(), PersistentMapRejection> {
    if additional == 0 {
        return Ok(());
    }
    #[cfg(test)]
    inject_fault(PersistentMapFault::BeforeExactCompareReserve { ordinal })?;
    #[cfg(not(test))]
    let _ = ordinal;
    values
        .try_reserve_exact(additional)
        .map_err(|_| PersistentMapRejection::Storage { stage })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PutPolicy {
    LastWins,
    RejectDuplicate,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "constructed only by test-gated constructors")
    )]
    UpdateExisting,
}

#[derive(Clone, Copy)]
enum PersistentMapPointOwnership<'publication> {
    Independent,
    PersistentTermIndependent {
        publication: &'publication crate::FragmentVmDomain,
    },
    PersistentTermCohort {
        publication: &'publication crate::FragmentVmDomain,
        identity: Option<UniqueFragmentIdentity>,
        fragment_root_count: usize,
    },
}

impl PersistentMapPointOwnership<'_> {
    fn ensure_independent_input(self, root: &PersistentRoot) -> Result<(), PersistentMapRejection> {
        if matches!(self, Self::PersistentTermIndependent { .. })
            && root.persistent_term_source().is_some()
        {
            // A validated immutable binding is copied before any new Entry.
            return Ok(());
        }
        ensure_exclusive(root)
    }
}

fn persistent_term_cohort_policy<'publication>(
    key: &PersistentRoot,
    value: &PersistentRoot,
    publication: &'publication crate::FragmentVmDomain,
) -> Result<PersistentMapPointOwnership<'publication>, PersistentMapRejection> {
    let mut identity = None;
    let mut fragment_root_count = 0usize;
    for root in [key, value] {
        if root.persistent_term_source().is_some() {
            continue;
        }
        let Some(root_identity) = root.fragment_storage_identity() else {
            continue;
        };
        if identity.is_some_and(|identity| identity != root_identity) {
            return Err(PersistentMapRejection::AliasedIndependentCohorts);
        }
        identity = Some(root_identity);
        fragment_root_count = fragment_root_count
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    Ok(PersistentMapPointOwnership::PersistentTermCohort {
        publication,
        identity,
        fragment_root_count,
    })
}

fn ensure_persistent_term_cohort_retention(
    key: &PersistentRoot,
    value: &PersistentRoot,
    identity: Option<UniqueFragmentIdentity>,
    fragment_root_count: usize,
) -> Result<(), PersistentMapRejection> {
    for root in [key, value] {
        if root.persistent_term_source().is_some() {
            continue;
        }
        if !root.has_exclusive_table_value_source() {
            return Err(PersistentMapRejection::AliasedIndependentCohorts);
        }
        let Some(root_identity) = root.fragment_storage_identity() else {
            continue;
        };
        let strong_count = root.fragment_backing_strong_count().unwrap_or(0);
        if Some(root_identity) != identity || strong_count != fragment_root_count {
            return Err(PersistentMapRejection::SharedFragmentCohort { strong_count });
        }
    }
    Ok(())
}

/// Semantic work and kernel path shape for one point operation.
///
/// This is deliberately not an allocation-peak report. A successful Flat
/// version can retain a separately fallible order-lineage allocation, which
/// is owned by that immutable Store and reported through
/// [`PersistentMapObservation`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PersistentMapOperationReport {
    semantic_work: SemanticWork,
    path_depth: usize,
    inserted: bool,
    replaced: bool,
    removed: bool,
}

/// Detached accounting for one caller-owned BEAM-key materialization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PersistentMapMaterializationReport {
    len: usize,
    row_capacity: usize,
    materialization_inline_bytes: usize,
    retained_root_slots: usize,
    retained_fragment_root_edges: usize,
    retained_nested_store_root_edges: usize,
    retained_portable_atom_edges: usize,
    retained_fragment_requested_bytes: u64,
    retained_fragment_requested_allocations: u64,
    retained_known_payload_bytes: u64,
    key_comparisons: u64,
    semantic_work: SemanticWork,
    transient_entry_ref_capacity: usize,
    transient_order_capacity: usize,
    transient_sort_scratch_capacity: usize,
    transient_known_payload_bytes: u64,
    root_clone_operations: u64,
    key_root_clone_operations: u64,
    value_root_clone_operations: u64,
    fragment_root_clone_operations: u64,
    nested_store_root_clone_operations: u64,
    portable_atom_clone_operations: u64,
    inert_immediate_clone_operations: u64,
    transitive_nested_store_count: usize,
    transitive_nested_entry_count: usize,
    transitive_nested_hamt_arc_edges: usize,
    transitive_nested_store_arc_edges: usize,
    transitive_nested_unique_fragment_backings: usize,
    transitive_nested_fragment_requested_bytes: u64,
    transitive_nested_fragment_requested_allocations: u64,
    transitive_nested_known_payload_bytes: u64,
    transitive_nested_physical_walker_inline_bytes: usize,
    transitive_nested_census_control_inline_bytes: usize,
    transitive_nested_store_identity_capacity: usize,
    transitive_nested_fragment_identity_capacity: usize,
    transitive_nested_hamt_identity_capacity: usize,
    transitive_nested_store_worklist_capacity: usize,
    known_simultaneous_peak_payload_bytes: u64,
    allocator_header_bytes: Option<u64>,
    hash_table_bucket_bytes: Option<u64>,
    rss_bytes: Option<u64>,
}

impl PersistentMapMaterializationReport {
    fn record_root(&mut self, root: &PersistentRoot) -> Result<(), PersistentMapRejection> {
        self.retained_root_slots = self
            .retained_root_slots
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if let Some(immediate) = root.as_inline() {
            if immediate.as_atom().is_some() {
                self.retained_portable_atom_edges = self
                    .retained_portable_atom_edges
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.portable_atom_clone_operations = self
                    .portable_atom_clone_operations
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            } else {
                self.inert_immediate_clone_operations = self
                    .inert_immediate_clone_operations
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        } else if root.is_nested_map() {
            self.retained_nested_store_root_edges = self
                .retained_nested_store_root_edges
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.nested_store_root_clone_operations = self
                .nested_store_root_clone_operations
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        } else {
            self.retained_fragment_root_edges = self
                .retained_fragment_root_edges
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_root_clone_operations = self
                .fragment_root_clone_operations
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.retained_fragment_requested_bytes = self
                .retained_fragment_requested_bytes
                .checked_add(root.retained_fragment_requested_bytes())
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.retained_fragment_requested_allocations = self
                .retained_fragment_requested_allocations
                .checked_add(root.retained_fragment_requested_allocations())
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        Ok(())
    }
}

#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "evidence fields are read by tests; production consumers read only the outcome"
    )
)]
#[doc(hidden)]
pub struct PersistentMapMutation {
    pub(super) store: PersistentMapStore,
    report: PersistentMapOperationReport,
    previous: Option<Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>>,
    removed: Option<Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>>,
    pub(super) unused: Option<(PersistentRoot, PersistentRoot)>,
    pub(super) unused_key: Option<PersistentRoot>,
    pub(super) superseded_inputs: Option<(PersistentRoot, PersistentRoot)>,
    candidate_literal_area: Option<super::fragment_lifecycle::ResidentLiteralArea>,
}

impl PersistentMapMutation {
    pub(super) fn take_candidate_literal_area(
        &mut self,
    ) -> Option<super::fragment_lifecycle::ResidentLiteralArea> {
        self.candidate_literal_area.take()
    }

    pub(super) fn take_persistent_release(
        &mut self,
    ) -> Option<super::persistent_term_store::ResidentPersistentTermRelease> {
        self.previous
            .take()
            .and_then(super::persistent_term_store::ResidentPersistentTermRelease::from_entry)
    }

    /// Withdraw the prepared successor and unused candidate roles.
    /// The publication owner retires previous storage and unused roles only
    /// after releasing its mutation lock.
    ///
    /// # Panics
    ///
    /// Panics if a generic candidate carries a persistent binding handoff,
    /// which is an internal ownership-policy invariant.
    #[must_use]
    pub fn into_point_parts(
        self,
    ) -> (
        PersistentMapStore,
        Option<(PersistentRoot, PersistentRoot)>,
        Option<PersistentRoot>,
    ) {
        assert!(
            self.superseded_inputs.is_none(),
            "generic preparation carries no pterm source handoff"
        );
        (self.store, self.unused, self.unused_key)
    }
}

#[derive(Debug)]
pub(super) struct PersistentMapMutationError {
    cause: PersistentMapRejection,
    key: PersistentRoot,
    value: PersistentRoot,
}

#[derive(Debug)]
pub(super) struct PersistentMapBulkError {
    cause: PersistentMapRejection,
    pairs: Vec<(PersistentRoot, PersistentRoot)>,
}

impl PersistentMapBulkError {
    #[cfg(test)]
    fn cause(&self) -> &PersistentMapRejection {
        &self.cause
    }

    fn into_parts(
        self,
    ) -> (
        PersistentMapRejection,
        Vec<(PersistentRoot, PersistentRoot)>,
    ) {
        (self.cause, self.pairs)
    }
}

struct SourceBackedRows<'source> {
    source: &'source [(PersistentRoot, PersistentRoot)],
    rows: PersistentPreplannedRows,
    loci: PersistentCandidateLoci,
}

type PersistentPreplannedRows = Vec<PreplannedRow<PersistentRoot, PersistentRoot>>;
type PersistentCandidateLoci = Vec<(usize, usize)>;

struct SourceBackedRowParts {
    rows: PersistentPreplannedRows,
    loci: PersistentCandidateLoci,
}

impl<'source> SourceBackedRows<'source> {
    fn new(
        source: &'source [(PersistentRoot, PersistentRoot)],
        row_count: usize,
    ) -> Result<Self, PersistentMapRejection> {
        let mut rows = Vec::new();
        rows.try_reserve_exact(row_count)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent bulk HAMT rows",
            })?;
        if rows.capacity() < row_count {
            return Err(PersistentMapRejection::Storage {
                stage: "persistent bulk HAMT row capacity",
            });
        }
        let mut loci = Vec::new();
        loci.try_reserve_exact(row_count)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent bulk candidate loci",
            })?;
        if loci.capacity() < row_count {
            return Err(PersistentMapRejection::Storage {
                stage: "persistent bulk candidate locus capacity",
            });
        }
        Ok(Self { source, rows, loci })
    }

    fn plan(&mut self, key_locus: usize, value_locus: usize) -> Result<(), PersistentMapRejection> {
        self.source
            .get(key_locus)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "bulk key candidate locus is outside source",
            })?;
        self.source
            .get(value_locus)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "bulk value candidate locus is outside source",
            })?;
        self.loci.push((key_locus, value_locus));
        Ok(())
    }

    fn commit(mut self, hashes: &[u64]) -> Self {
        assert!(self.rows.is_empty(), "candidate rows start empty");
        assert!(
            self.rows.capacity() >= self.loci.len(),
            "candidate row capacity covers the complete plan"
        );
        assert!(
            self.loci.capacity() >= self.loci.len(),
            "candidate locus capacity covers the complete plan"
        );
        for &(key_locus, value_locus) in &self.loci {
            let (key, _) = &self.source[key_locus];
            let (_, value) = &self.source[value_locus];
            let row = PreplannedRow::new(
                MapKeyHash64::from_raw(hashes[key_locus]),
                key.clone(),
                value.clone(),
            );
            debug_assert!(row.key().same_storage(key));
            debug_assert!(row.value().same_storage(value));
            self.rows.push(row);
        }
        self
    }

    fn into_parts(self) -> SourceBackedRowParts {
        SourceBackedRowParts {
            rows: self.rows,
            loci: self.loci,
        }
    }

    fn retire_returned(
        source: &'source [(PersistentRoot, PersistentRoot)],
        rows: Vec<PreplannedRow<PersistentRoot, PersistentRoot>>,
        loci: Vec<(usize, usize)>,
    ) -> Result<(), PersistentMapRejection> {
        if rows.len() != loci.len() {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "bulk candidate rows and loci differ in length",
            });
        }
        for (row, (key_locus, value_locus)) in rows.iter().zip(&loci) {
            let (key, _) =
                source
                    .get(*key_locus)
                    .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                        message: "returned bulk key locus is outside source",
                    })?;
            let (_, value) =
                source
                    .get(*value_locus)
                    .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                        message: "returned bulk value locus is outside source",
                    })?;
            if !row.key().same_storage(key) || !row.value().same_storage(value) {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "returned bulk candidate lost source storage identity",
                });
            }
        }
        drop(rows);
        drop(loci);
        Ok(())
    }
}

impl PartialEq<PersistentMapRejection> for PersistentMapBulkError {
    fn eq(&self, other: &PersistentMapRejection) -> bool {
        self.cause == *other
    }
}

fn stable_sort_indices(
    indices: &mut [usize],
    scratch: &mut [usize],
    mut compare: impl FnMut(usize, usize) -> Result<Ordering, PersistentMapRejection>,
) -> Result<(), PersistentMapRejection> {
    let mut width = 1_usize;
    while width < indices.len() {
        let stride = width
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut start = 0;
        while start < indices.len() {
            let middle = start.saturating_add(width).min(indices.len());
            let end = start.saturating_add(stride).min(indices.len());
            let mut left = start;
            let mut right = middle;
            let mut output = start;
            while left < middle && right < end {
                let take_left = compare(indices[left], indices[right])? != Ordering::Greater;
                scratch[output] = if take_left {
                    let value = indices[left];
                    left += 1;
                    value
                } else {
                    let value = indices[right];
                    right += 1;
                    value
                };
                output += 1;
            }
            while left < middle {
                scratch[output] = indices[left];
                left += 1;
                output += 1;
            }
            while right < end {
                scratch[output] = indices[right];
                right += 1;
                output += 1;
            }
            start = end;
        }
        indices.copy_from_slice(scratch);
        width = stride;
    }
    Ok(())
}

fn register_fragment_map(
    maps: &mut ScheduleVec<ResolvedFragmentRoot>,
    indices: &mut ScheduleTable<ResolvedFragmentRoot, usize>,
    object: ResolvedFragmentRoot,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<usize, PersistentMapRejection> {
    if !matches!(
        object.shape(),
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
    ) {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    if let Some(index) = indices.get(&object).copied() {
        return Ok(index);
    }
    reserve_schedule_vec_with_budget(maps, 1, false, "Fragment map semantic loci", budget)?;
    reserve_schedule_table_with_budget(indices, 1, "Fragment map semantic locus index", budget)?;
    let index = maps.len();
    maps.push(object);
    indices.insert(object, index);
    Ok(index)
}

#[derive(Clone, Copy)]
struct FragmentCopyScheduleFrame {
    object: ResolvedFragmentRoot,
    next_field: usize,
    field_count: usize,
    map_cursor: Option<FragmentStructuralMapCursor>,
    pending_map_pair: Option<(FragmentStorageWord, FragmentStorageWord)>,
}

fn fragment_copy_schedule_frame(
    owner: &impl FragmentSemanticOwner,
    backing: &FragmentBackingV1,
    object: ResolvedFragmentRoot,
) -> Result<FragmentCopyScheduleFrame, PersistentMapRejection> {
    let map_shape = matches!(
        object.shape(),
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
    );
    let private_map = backing.is_private_map_allocation(object)?;
    let opaque_map = !private_map && owner.is_opaque_persistent_map(object)?;
    let map_cursor = if map_shape && !private_map && !opaque_map {
        Some(backing.structural_map_projection(object)?.cursor()?)
    } else {
        None
    };
    let field_count = if map_cursor.is_some() {
        backing
            .structural_map_projection(object)?
            .pair_count()
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?
    } else if opaque_map {
        0
    } else {
        fragment_object_field_count(owner, backing, object)?
    };
    Ok(FragmentCopyScheduleFrame {
        object,
        next_field: 0,
        field_count,
        map_cursor,
        pending_map_pair: None,
    })
}

fn next_fragment_copy_schedule_field(
    backing: &FragmentBackingV1,
    frame: &mut FragmentCopyScheduleFrame,
) -> Result<FragmentStorageWord, PersistentMapRejection> {
    let Some(cursor) = frame.map_cursor.as_mut() else {
        return fragment_object_field(backing, frame.object, frame.next_field);
    };
    if frame.next_field.is_multiple_of(2) {
        if frame.pending_map_pair.is_some() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        frame.pending_map_pair = Some(
            cursor
                .next_pair(backing)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
        );
    }
    let pair = if frame.next_field.is_multiple_of(2) {
        frame
            .pending_map_pair
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
    } else {
        frame
            .pending_map_pair
            .take()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
    };
    Ok(if frame.next_field.is_multiple_of(2) {
        pair.0
    } else {
        pair.1
    })
}

fn fill_fragment_copy_map_keys(
    backing: &FragmentBackingV1,
    map: ResolvedFragmentRoot,
    expected: usize,
    keys: &mut ScheduleVec<FragmentStorageWord>,
) -> Result<(), PersistentMapRejection> {
    keys.clear();
    let projection = backing.structural_map_projection(map)?;
    if projection.pair_count() != expected || keys.capacity() < expected {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut cursor = projection.cursor()?;
    while let Some((key, _)) = cursor.next_pair(backing)? {
        keys.push(key);
    }
    if keys.len() != expected || cursor.next_pair(backing)?.is_some() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    Ok(())
}

/// Capacity requested before a detached semantic source advances one graph
/// edge. The caller may reserve it and retry the same edge after refusal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OwnedSemanticMapDiscoveryCapacity {
    roots: usize,
    root_indices: usize,
    visits: usize,
    frames: usize,
    maps: usize,
    map_indices: usize,
    opaque_maps: usize,
    postorder: usize,
}

/// Reduction-sized progress over one immutable detached source.
pub(super) enum OwnedSemanticMapDiscoveryProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

struct OwnedSemanticOpaqueMap {
    locus: ResolvedFragmentRoot,
    store: Arc<PersistentMapStore>,
}

enum OwnedSemanticMapKind {
    None,
    Structural,
    Opaque(Arc<PersistentMapStore>),
}

struct OwnedSemanticDiscoveryObject {
    frame: FragmentCopyScheduleFrame,
    kind: OwnedSemanticMapKind,
}

/// Source-retaining first stage of an owned semantic pair. It discovers every
/// reachable structural map in bounded graph steps, retaining canonical map
/// loci for the later order and pair stages. It never publishes a partial
/// schedule. An allocation refusal leaves the current source edge unconsumed.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "evidence fields are read by tests; production consumers read only the outcome"
    )
)]
pub(super) struct OwnedSemanticMapDiscovery {
    source: OwnedTerm,
    root: PersistentRoot,
    edge: Option<PersistentFragmentSemanticEdge>,
    additional_roots: Vec<ResolvedFragmentRoot>,
    additional_root_indices: SemanticTable<ResolvedFragmentRoot, ()>,
    next_additional_root: usize,
    started: bool,
    complete: bool,
    visits: SemanticTable<ResolvedFragmentRoot, NestedVisitState>,
    frames: Vec<FragmentCopyScheduleFrame>,
    maps: Vec<ResolvedFragmentRoot>,
    map_indices: SemanticTable<ResolvedFragmentRoot, usize>,
    opaque_maps: Vec<OwnedSemanticOpaqueMap>,
    postorder: Vec<usize>,
}

impl OwnedSemanticMapDiscovery {
    pub(super) fn new(source: OwnedTerm) -> Self {
        let root = source.clone_persistent_root_for_semantics();
        // One fixed source slot needs no backing deduplication or Vec reserve.
        let edge = root.clone_fragment_for_semantic_operation();
        Self {
            source,
            root,
            edge,
            additional_roots: Vec::new(),
            additional_root_indices: SemanticTable::default(),
            next_additional_root: 0,
            started: false,
            complete: false,
            visits: SemanticTable::default(),
            frames: Vec::new(),
            maps: Vec::new(),
            map_indices: SemanticTable::default(),
            opaque_maps: Vec::new(),
            postorder: Vec::new(),
        }
    }

    /// Return the unchanged detached owner after cancellation or completion.
    #[cfg(test)]
    pub(super) fn into_source(self) -> OwnedTerm {
        self.source
    }

    /// Register another retained root in the same Fragment backing. One
    /// backing may be reached through multiple Store entries, so its map
    /// schedule must cover the union of all independently rooted subgraphs.
    /// Reserve failures leave the new root unregistered and retryable.
    pub(super) fn register_same_backing_root(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<(), PersistentMapRejection> {
        let edge = self
            .edge
            .as_ref()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if root.fragment_storage_identity() != Some(edge.identity()) {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let resolved = root
            .resolve_fragment()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        if self.visits.contains_key(&resolved)
            || self.additional_root_indices.contains_key(&resolved)
            || self
                .root
                .resolve_fragment()
                .is_some_and(|result| result.ok() == Some(resolved))
        {
            return Ok(());
        }
        reserve_semantic_vec(
            &mut self.additional_roots,
            1,
            false,
            "owned semantic additional Fragment roots",
        )?;
        reserve_semantic_table(
            &mut self.additional_root_indices,
            1,
            "owned semantic additional Fragment root indices",
        )?;
        self.additional_roots.push(resolved);
        self.additional_root_indices.insert(resolved, ());
        self.complete = false;
        Ok(())
    }

    /// Grow only host scratch. The source, current edge, and discovery state
    /// remain retained if any individual reserve is refused.
    pub(super) fn reserve_capacity(
        &mut self,
        required: OwnedSemanticMapDiscoveryCapacity,
    ) -> Result<(), PersistentMapRejection> {
        if required.roots > self.additional_roots.len() {
            let additional = required.roots - self.additional_roots.len();
            reserve_semantic_vec(
                &mut self.additional_roots,
                additional,
                false,
                "owned semantic additional Fragment roots",
            )?;
        }
        if required.root_indices > self.additional_root_indices.len() {
            let additional = required.root_indices - self.additional_root_indices.len();
            reserve_semantic_table(
                &mut self.additional_root_indices,
                additional,
                "owned semantic additional Fragment root indices",
            )?;
        }
        if required.visits > self.visits.len() {
            let additional = required.visits - self.visits.len();
            reserve_semantic_table(&mut self.visits, additional, "owned semantic map visits")?;
        }
        if required.frames > self.frames.len() {
            let additional = required.frames - self.frames.len();
            reserve_semantic_vec(
                &mut self.frames,
                additional,
                false,
                "owned semantic map frames",
            )?;
        }
        if required.maps > self.maps.len() {
            let additional = required.maps - self.maps.len();
            reserve_semantic_vec(&mut self.maps, additional, false, "owned semantic map loci")?;
        }
        if required.map_indices > self.map_indices.len() {
            let additional = required.map_indices - self.map_indices.len();
            reserve_semantic_table(
                &mut self.map_indices,
                additional,
                "owned semantic map indices",
            )?;
        }
        if required.opaque_maps > self.opaque_maps.len() {
            let additional = required.opaque_maps - self.opaque_maps.len();
            reserve_semantic_vec(
                &mut self.opaque_maps,
                additional,
                false,
                "owned semantic opaque maps",
            )?;
        }
        if required.postorder > self.postorder.len() {
            let additional = required.postorder - self.postorder.len();
            reserve_semantic_vec(
                &mut self.postorder,
                additional,
                false,
                "owned semantic map postorder",
            )?;
        }
        Ok(())
    }

    fn prepare_object(
        edge: &PersistentFragmentSemanticEdge,
        object: ResolvedFragmentRoot,
    ) -> Result<OwnedSemanticDiscoveryObject, PersistentMapRejection> {
        let kind = if matches!(
            object.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) && !edge.fragment_backing()?.is_private_map_allocation(object)?
        {
            if edge.is_opaque_persistent_map(object)? {
                OwnedSemanticMapKind::Opaque(
                    edge.clone_opaque_persistent_map(object)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                )
            } else {
                OwnedSemanticMapKind::Structural
            }
        } else {
            OwnedSemanticMapKind::None
        };
        let frame = fragment_copy_schedule_frame(edge, edge.fragment_backing()?, object)?;
        Ok(OwnedSemanticDiscoveryObject { frame, kind })
    }

    fn required_for_object(
        &self,
        object: &OwnedSemanticDiscoveryObject,
    ) -> Result<OwnedSemanticMapDiscoveryCapacity, PersistentMapRejection> {
        let add = |value: usize, amount: usize| {
            value
                .checked_add(amount)
                .ok_or(PersistentMapRejection::CounterOverflow)
        };
        let structural = usize::from(matches!(&object.kind, OwnedSemanticMapKind::Structural));
        let opaque = usize::from(matches!(&object.kind, OwnedSemanticMapKind::Opaque(_)));
        Ok(OwnedSemanticMapDiscoveryCapacity {
            roots: self.additional_roots.len(),
            root_indices: self.additional_root_indices.len(),
            visits: add(self.visits.len(), 1)?,
            frames: add(self.frames.len(), 1)?,
            maps: add(self.maps.len(), structural)?,
            map_indices: add(self.map_indices.len(), structural)?,
            opaque_maps: add(self.opaque_maps.len(), opaque)?,
            postorder: self.postorder.len(),
        })
    }

    fn has_capacity(&self, required: OwnedSemanticMapDiscoveryCapacity) -> bool {
        self.additional_roots.capacity() >= required.roots
            && self.additional_root_indices.capacity() >= required.root_indices
            && self.visits.capacity() >= required.visits
            && self.frames.capacity() >= required.frames
            && self.maps.capacity() >= required.maps
            && self.map_indices.capacity() >= required.map_indices
            && self.opaque_maps.capacity() >= required.opaque_maps
            && self.postorder.capacity() >= required.postorder
    }

    fn publish_object(&mut self, object: OwnedSemanticDiscoveryObject) {
        self.visits
            .insert(object.frame.object, NestedVisitState::Visiting);
        match object.kind {
            OwnedSemanticMapKind::None => {}
            OwnedSemanticMapKind::Structural => {
                let index = self.maps.len();
                self.maps.push(object.frame.object);
                self.map_indices.insert(object.frame.object, index);
            }
            OwnedSemanticMapKind::Opaque(store) => self.opaque_maps.push(OwnedSemanticOpaqueMap {
                locus: object.frame.object,
                store,
            }),
        }
        self.frames.push(object.frame);
    }

    /// Advance at most `work_budget` graph edges or completed nodes.
    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticMapDiscoveryProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map discovery needs work budget",
            });
        }
        if self.complete {
            return Ok(OwnedSemanticMapDiscoveryProgress::Ready { work_charged: 0 });
        }
        let Some(edge) = self.edge.take() else {
            self.complete = true;
            return Ok(OwnedSemanticMapDiscoveryProgress::Ready { work_charged: 1 });
        };
        let result = self.resume_with_edge(&edge, work_budget);
        self.edge = Some(edge);
        result
    }

    fn resume_with_edge(
        &mut self,
        edge: &PersistentFragmentSemanticEdge,
        work_budget: usize,
    ) -> Result<OwnedSemanticMapDiscoveryProgress, PersistentMapRejection> {
        let backing = edge.fragment_backing()?;
        let mut charged = 0;
        while charged < work_budget {
            if !self.started {
                let root = self
                    .root
                    .resolve_fragment()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let prepared = Self::prepare_object(edge, root)?;
                let required = self.required_for_object(&prepared)?;
                if !self.has_capacity(required) {
                    return Ok(OwnedSemanticMapDiscoveryProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                self.publish_object(prepared);
                self.started = true;
                charged += 1;
                continue;
            }
            let Some(frame_index) = self.frames.len().checked_sub(1) else {
                if let Some(root) = self
                    .additional_roots
                    .get(self.next_additional_root)
                    .copied()
                {
                    if self.visits.contains_key(&root) {
                        self.next_additional_root += 1;
                        charged += 1;
                        continue;
                    }
                    let prepared = Self::prepare_object(edge, root)?;
                    let required = self.required_for_object(&prepared)?;
                    if !self.has_capacity(required) {
                        return Ok(OwnedSemanticMapDiscoveryProgress::NeedCapacity {
                            work_charged: charged,
                            required,
                        });
                    }
                    self.publish_object(prepared);
                    self.next_additional_root += 1;
                    charged += 1;
                    continue;
                }
                self.complete = true;
                return Ok(OwnedSemanticMapDiscoveryProgress::Ready {
                    work_charged: charged.max(1),
                });
            };
            let mut frame = self.frames[frame_index];
            if frame.next_field < frame.field_count {
                let word = next_fragment_copy_schedule_field(backing, &mut frame)?;
                if let DecodedFragmentStorageWord::Local(reference) = word.decode()? {
                    let child = backing.resolve_reference(reference)?;
                    match self.visits.get(&child).copied() {
                        None | Some(NestedVisitState::Unseen) => {
                            let prepared = Self::prepare_object(edge, child)?;
                            let required = self.required_for_object(&prepared)?;
                            if !self.has_capacity(required) {
                                return Ok(OwnedSemanticMapDiscoveryProgress::NeedCapacity {
                                    work_charged: charged,
                                    required,
                                });
                            }
                            self.publish_object(prepared);
                        }
                        Some(NestedVisitState::Visiting) => {
                            return Err(PersistentMapRejection::CyclicFragmentGraph);
                        }
                        Some(NestedVisitState::Done) => {}
                    }
                } else if matches!(word.decode()?, DecodedFragmentStorageWord::Header(_)) {
                    return Err(PersistentMapRejection::InvalidFragmentWord);
                }
                // The cursor advances only with the admitted child. A scratch
                // refusal above retries this same source pair and field.
                frame.next_field += 1;
                self.frames[frame_index] = frame;
                charged += 1;
                continue;
            }
            if let Some(map) = self.map_indices.get(&frame.object).copied() {
                let required = OwnedSemanticMapDiscoveryCapacity {
                    postorder: self
                        .postorder
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    ..OwnedSemanticMapDiscoveryCapacity::default()
                };
                if !self.has_capacity(required) {
                    return Ok(OwnedSemanticMapDiscoveryProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                self.postorder.push(map);
            }
            self.frames.pop();
            self.visits.insert(frame.object, NestedVisitState::Done);
            charged += 1;
        }
        Ok(OwnedSemanticMapDiscoveryProgress::Pending {
            work_charged: charged,
        })
    }
}

/// Requested scratch for the physical pair-index pass. The pass records an
/// immutable map's pairs one at a time, including a separate loader order
/// that later sorting can change without altering ordinary exact semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OwnedSemanticMapOrderCapacity {
    orders: usize,
    pair_indices: usize,
    loader_pair_indices: usize,
}

pub(super) enum OwnedSemanticMapOrderProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: OwnedSemanticMapOrderCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

/// Retains the detached source while building source-relative pair loci.
/// An arbitrarily large map costs one charged step per pair, and allocation
/// refusal cannot consume the pair whose scratch capacity was denied.
pub(super) struct OwnedSemanticMapOrderBuilder {
    discovery: OwnedSemanticMapDiscovery,
    orders: Vec<CanonicalFragmentMapOrder>,
    pair_indices: Vec<usize>,
    loader_pair_indices: Vec<usize>,
    map: usize,
    pair: usize,
    maximum_pair_count: usize,
    complete: bool,
}

impl OwnedSemanticMapOrderBuilder {
    pub(super) fn new(
        discovery: OwnedSemanticMapDiscovery,
    ) -> Result<Self, PersistentMapRejection> {
        if !discovery.complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map discovery is incomplete",
            });
        }
        Ok(Self {
            discovery,
            orders: Vec::new(),
            pair_indices: Vec::new(),
            loader_pair_indices: Vec::new(),
            map: 0,
            pair: 0,
            maximum_pair_count: 0,
            complete: false,
        })
    }

    #[cfg(test)]
    pub(super) fn into_source(self) -> OwnedTerm {
        self.discovery.into_source()
    }

    fn plan_view(&self) -> Result<FragmentMapScheduleView<'_>, PersistentMapRejection> {
        let edge = self
            .discovery
            .edge
            .as_ref()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        Ok(FragmentMapScheduleView {
            identity: edge.identity(),
            maps: &self.discovery.maps,
            map_indices: FragmentMapIndexView::Incremental(&self.discovery.map_indices),
            orders: &self.orders,
            pair_indices: &self.pair_indices,
            loader_pair_indices: &self.loader_pair_indices,
            route_layouts: None,
        })
    }

    pub(super) fn reserve_capacity(
        &mut self,
        required: OwnedSemanticMapOrderCapacity,
    ) -> Result<(), PersistentMapRejection> {
        if required.orders > self.orders.len() {
            let additional = required.orders - self.orders.len();
            reserve_semantic_vec(
                &mut self.orders,
                additional,
                false,
                "owned semantic map order ranges",
            )?;
        }
        if required.pair_indices > self.pair_indices.len() {
            let additional = required.pair_indices - self.pair_indices.len();
            reserve_semantic_vec(
                &mut self.pair_indices,
                additional,
                false,
                "owned semantic map pair indices",
            )?;
        }
        if required.loader_pair_indices > self.loader_pair_indices.len() {
            let additional = required.loader_pair_indices - self.loader_pair_indices.len();
            reserve_semantic_vec(
                &mut self.loader_pair_indices,
                additional,
                false,
                "owned semantic loader pair indices",
            )?;
        }
        Ok(())
    }

    fn has_capacity(&self, required: OwnedSemanticMapOrderCapacity) -> bool {
        self.orders.capacity() >= required.orders
            && self.pair_indices.capacity() >= required.pair_indices
            && self.loader_pair_indices.capacity() >= required.loader_pair_indices
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticMapOrderProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map order needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            let Some(&object) = self.discovery.maps.get(self.map) else {
                self.complete = true;
                return Ok(OwnedSemanticMapOrderProgress::Ready {
                    work_charged: charged,
                });
            };
            let edge = self
                .discovery
                .edge
                .as_ref()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let pair_count = edge
                .fragment_backing()?
                .structural_map_projection(object)?
                .pair_count();
            if self.orders.len() == self.map {
                let required = OwnedSemanticMapOrderCapacity {
                    orders: self
                        .orders
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    ..OwnedSemanticMapOrderCapacity::default()
                };
                if !self.has_capacity(required) {
                    return Ok(OwnedSemanticMapOrderProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                let field_count = pair_count
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.orders.push(CanonicalFragmentMapOrder {
                    order_start: self.pair_indices.len(),
                    pair_count,
                    field_count,
                });
                self.maximum_pair_count = self.maximum_pair_count.max(pair_count);
                charged += 1;
                continue;
            }
            if self.pair < pair_count {
                let required = OwnedSemanticMapOrderCapacity {
                    pair_indices: self
                        .pair_indices
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    loader_pair_indices: self
                        .loader_pair_indices
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    ..OwnedSemanticMapOrderCapacity::default()
                };
                if !self.has_capacity(required) {
                    return Ok(OwnedSemanticMapOrderProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                self.pair_indices.push(self.pair);
                self.loader_pair_indices.push(self.pair);
                self.pair += 1;
                charged += 1;
                continue;
            }
            self.map += 1;
            self.pair = 0;
            charged += 1;
        }
        Ok(OwnedSemanticMapOrderProgress::Pending {
            work_charged: charged,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OwnedSemanticMapSortCompare {
    map: usize,
    left_pair: usize,
    right_pair: usize,
    loader_order: bool,
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticMapSortProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_scratch: usize,
    },
    Compare {
        work_charged: usize,
        request: OwnedSemanticMapSortCompare,
    },
    Ready {
        work_charged: usize,
    },
}

#[derive(Clone, Copy)]
enum OwnedSemanticMapSortPhase {
    Canonical,
    Loader,
}

#[derive(Clone, Copy)]
enum OwnedSemanticMapSortStep {
    Prepare,
    Merge {
        width: usize,
        start: usize,
        left: usize,
        right: usize,
        output: usize,
    },
    CopyBack {
        width: usize,
        index: usize,
    },
    Validate {
        index: usize,
    },
    CopyLoader {
        index: usize,
    },
    CompleteMap,
}

/// Reduction-bounded stable merge schedule over the source-relative pair
/// indices. A comparator request retains only map/pair ordinals, never a
/// borrowed Fragment word or semantic scalar. The comparator may itself yield
/// or need capacity before supplying one completed ordering.
pub(super) struct OwnedSemanticMapSorter {
    builder: OwnedSemanticMapOrderBuilder,
    scratch: Vec<usize>,
    postorder_index: usize,
    phase: OwnedSemanticMapSortPhase,
    step: OwnedSemanticMapSortStep,
    awaiting: Option<OwnedSemanticMapSortCompare>,
}

impl OwnedSemanticMapSorter {
    pub(super) fn new(
        builder: OwnedSemanticMapOrderBuilder,
    ) -> Result<Self, PersistentMapRejection> {
        if !builder.complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map order is incomplete",
            });
        }
        Ok(Self {
            builder,
            scratch: Vec::new(),
            postorder_index: 0,
            phase: OwnedSemanticMapSortPhase::Canonical,
            step: OwnedSemanticMapSortStep::Prepare,
            awaiting: None,
        })
    }

    #[cfg(test)]
    pub(super) fn into_source(self) -> OwnedTerm {
        self.builder.into_source()
    }

    pub(super) fn reserve_scratch(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required > self.scratch.len() {
            let additional = required - self.scratch.len();
            reserve_semantic_vec(
                &mut self.scratch,
                additional,
                false,
                "owned semantic map merge scratch",
            )?;
        }
        Ok(())
    }

    fn current_map(&self) -> Option<usize> {
        self.builder
            .discovery
            .postorder
            .get(self.postorder_index)
            .copied()
    }

    fn current_order(&self) -> Result<CanonicalFragmentMapOrder, PersistentMapRejection> {
        self.builder
            .orders
            .get(
                self.current_map()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            )
            .copied()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn indices(&self) -> Result<&[usize], PersistentMapRejection> {
        let order = self.current_order()?;
        let end = order
            .order_start
            .checked_add(order.pair_count)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let all = match self.phase {
            OwnedSemanticMapSortPhase::Canonical => &self.builder.pair_indices,
            OwnedSemanticMapSortPhase::Loader => &self.builder.loader_pair_indices,
        };
        all.get(order.order_start..end)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn indices_mut(&mut self) -> Result<&mut [usize], PersistentMapRejection> {
        let order = self.current_order()?;
        let end = order
            .order_start
            .checked_add(order.pair_count)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let all = match self.phase {
            OwnedSemanticMapSortPhase::Canonical => &mut self.builder.pair_indices,
            OwnedSemanticMapSortPhase::Loader => &mut self.builder.loader_pair_indices,
        };
        all.get_mut(order.order_start..end)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn merge_start(width: usize, start: usize, len: usize) -> OwnedSemanticMapSortStep {
        OwnedSemanticMapSortStep::Merge {
            width,
            start,
            left: start,
            right: start.saturating_add(width).min(len),
            output: start,
        }
    }

    /// Commit exactly one completed semantic comparison. The pending request
    /// remains installed until this call, so an allocation refusal in the
    /// comparison cursor leaves both sort and detached source unchanged.
    pub(super) fn supply_comparison(
        &mut self,
        ordering: Ordering,
    ) -> Result<(), PersistentMapRejection> {
        let request = self
            .awaiting
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic map sort has no comparison request",
            })?;
        let Some(map) = self.current_map() else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        if request.map != map
            || request.loader_order != matches!(self.phase, OwnedSemanticMapSortPhase::Loader)
        {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        match self.step {
            OwnedSemanticMapSortStep::Merge {
                width,
                start,
                mut left,
                mut right,
                output,
            } => {
                let physical = if ordering == Ordering::Greater {
                    right += 1;
                    request.right_pair
                } else {
                    left += 1;
                    request.left_pair
                };
                *self
                    .scratch
                    .get_mut(output)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)? = physical;
                self.step = OwnedSemanticMapSortStep::Merge {
                    width,
                    start,
                    left,
                    right,
                    output: output + 1,
                };
            }
            OwnedSemanticMapSortStep::Validate { index } => {
                if ordering == Ordering::Equal {
                    return Err(PersistentMapRejection::DuplicateKey);
                }
                self.step = OwnedSemanticMapSortStep::Validate { index: index + 1 };
            }
            _ => {
                return Err(PersistentMapRejection::SemanticContract {
                    message: "owned semantic map sort comparison phase changed",
                });
            }
        }
        self.awaiting = None;
        Ok(())
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticMapSortProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map sort needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            let Some(map) = self.current_map() else {
                return Ok(OwnedSemanticMapSortProgress::Ready {
                    work_charged: charged,
                });
            };
            if let Some(request) = self.awaiting {
                return Ok(OwnedSemanticMapSortProgress::Compare {
                    work_charged: charged,
                    request,
                });
            }
            let len = self.current_order()?.pair_count;
            match self.step {
                OwnedSemanticMapSortStep::Prepare => {
                    if self.scratch.len() < len {
                        let required = self.scratch.len() + 1;
                        if self.scratch.capacity() < required {
                            return Ok(OwnedSemanticMapSortProgress::NeedCapacity {
                                work_charged: charged,
                                required_scratch: required,
                            });
                        }
                        self.scratch.push(0);
                        charged += 1;
                        continue;
                    }
                    self.step = if len < 2 {
                        OwnedSemanticMapSortStep::Validate { index: 1 }
                    } else {
                        Self::merge_start(1, 0, len)
                    };
                }
                OwnedSemanticMapSortStep::Merge {
                    width,
                    start,
                    mut left,
                    mut right,
                    output,
                } => {
                    let mid = start.saturating_add(width).min(len);
                    let end = mid.saturating_add(width).min(len);
                    if output == end {
                        self.step = if end == len {
                            OwnedSemanticMapSortStep::CopyBack { width, index: 0 }
                        } else {
                            Self::merge_start(width, end, len)
                        };
                        charged += 1;
                        continue;
                    }
                    let indices = self.indices()?;
                    if left < mid && right < end {
                        let request = OwnedSemanticMapSortCompare {
                            map,
                            left_pair: indices[left],
                            right_pair: indices[right],
                            loader_order: matches!(self.phase, OwnedSemanticMapSortPhase::Loader),
                        };
                        self.awaiting = Some(request);
                        return Ok(OwnedSemanticMapSortProgress::Compare {
                            work_charged: charged,
                            request,
                        });
                    }
                    let physical = if left < mid {
                        let pair = indices[left];
                        left += 1;
                        pair
                    } else {
                        let pair = indices[right];
                        right += 1;
                        pair
                    };
                    self.scratch[output] = physical;
                    self.step = OwnedSemanticMapSortStep::Merge {
                        width,
                        start,
                        left,
                        right,
                        output: output + 1,
                    };
                    charged += 1;
                }
                OwnedSemanticMapSortStep::CopyBack { width, index } => {
                    if index < len {
                        let physical = self.scratch[index];
                        self.indices_mut()?[index] = physical;
                        self.step = OwnedSemanticMapSortStep::CopyBack {
                            width,
                            index: index + 1,
                        };
                        charged += 1;
                        continue;
                    }
                    let next_width = width.checked_mul(2).unwrap_or(len);
                    self.step = if next_width >= len {
                        match self.phase {
                            OwnedSemanticMapSortPhase::Canonical => {
                                OwnedSemanticMapSortStep::Validate { index: 1 }
                            }
                            OwnedSemanticMapSortPhase::Loader => {
                                OwnedSemanticMapSortStep::CompleteMap
                            }
                        }
                    } else {
                        Self::merge_start(next_width, 0, len)
                    };
                    charged += 1;
                }
                OwnedSemanticMapSortStep::Validate { index } => {
                    if index < len {
                        let indices = self.indices()?;
                        let request = OwnedSemanticMapSortCompare {
                            map,
                            left_pair: indices[index - 1],
                            right_pair: indices[index],
                            loader_order: false,
                        };
                        self.awaiting = Some(request);
                        return Ok(OwnedSemanticMapSortProgress::Compare {
                            work_charged: charged,
                            request,
                        });
                    }
                    let edge = self
                        .builder
                        .discovery
                        .edge
                        .as_ref()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let object = self.builder.discovery.maps[map];
                    if edge.uses_loader_flat_map_order(object)? {
                        self.phase = OwnedSemanticMapSortPhase::Loader;
                        self.step = if len < 2 {
                            OwnedSemanticMapSortStep::CompleteMap
                        } else {
                            Self::merge_start(1, 0, len)
                        };
                    } else {
                        self.step = OwnedSemanticMapSortStep::CopyLoader { index: 0 };
                    }
                    charged += 1;
                }
                OwnedSemanticMapSortStep::CopyLoader { index } => {
                    if index < len {
                        let order = self.current_order()?;
                        let offset = order
                            .order_start
                            .checked_add(index)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.builder.loader_pair_indices[offset] =
                            self.builder.pair_indices[offset];
                        let next_index = index
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.step = OwnedSemanticMapSortStep::CopyLoader { index: next_index };
                    } else {
                        self.step = OwnedSemanticMapSortStep::CompleteMap;
                    }
                    charged += 1;
                }
                OwnedSemanticMapSortStep::CompleteMap => {
                    self.postorder_index += 1;
                    self.phase = OwnedSemanticMapSortPhase::Canonical;
                    self.step = OwnedSemanticMapSortStep::Prepare;
                    charged += 1;
                }
            }
        }
        Ok(OwnedSemanticMapSortProgress::Pending {
            work_charged: charged,
        })
    }
}

pub(super) enum OwnedSemanticMapCompareProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Ready {
        work_charged: usize,
    },
}

/// Call-local adapter from one pending map sort request to the retained
/// semantic pair cursor. Opaque Store values may coexist with structural map
/// keys, but an opaque map reached by a comparison has no structural locus and
/// fails closed until the cross-backing Store schedule is bound.
pub(super) struct OwnedSemanticMapSortComparator {
    active: Option<OwnedSemanticMapSortCompare>,
    pair: OwnedSemanticPairCursor<FragmentPlanObject>,
}

impl OwnedSemanticMapSortComparator {
    pub(super) fn new() -> Self {
        Self {
            active: None,
            pair: OwnedSemanticPairCursor::new(),
        }
    }

    pub(super) fn reserve_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.pair.reserve_capacity(required_tasks, required_seen)
    }

    pub(super) fn resume(
        &mut self,
        sorter: &mut OwnedSemanticMapSorter,
        work_budget: usize,
    ) -> Result<OwnedSemanticMapCompareProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map comparator needs work budget",
            });
        }
        let request = sorter
            .awaiting
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic map sorter has no comparison request",
            })?;
        if self.active.is_some_and(|active| active != request) {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map comparison request changed",
            });
        }
        let result = {
            let builder = &sorter.builder;
            let edge = builder
                .discovery
                .edge
                .as_ref()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let object = *builder
                .discovery
                .maps
                .get(request.map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let projection = edge.fragment_backing()?.structural_map_projection(object)?;
            let left = projection
                .pair(request.left_pair)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .0;
            let right = projection
                .pair(request.right_pair)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .0;
            if request.loader_order && self.active.is_none() {
                if let (
                    DecodedFragmentStorageWord::Atom(left),
                    DecodedFragmentStorageWord::Atom(right),
                ) = (left.decode()?, right.decode()?)
                {
                    Some(OwnedSemanticPairProgress::Ready {
                        work_charged: 1,
                        ordering: left.cmp(&right),
                    })
                } else {
                    None
                }
            } else {
                None
            }
            .map(Ok)
            .unwrap_or_else(|| {
                let view = builder.plan_view()?;
                if request.loader_order {
                    let left_source = FragmentLoaderMapSemanticSource::new_view(
                        edge,
                        view,
                        &[],
                        FragmentPlanRoot::Word(left),
                    )?;
                    let right_source = FragmentLoaderMapSemanticSource::new_view(
                        edge,
                        view,
                        &[],
                        FragmentPlanRoot::Word(right),
                    )?;
                    self.pair.resume(&left_source, &right_source, work_budget)
                } else {
                    let left_source = FragmentMapSemanticSource::new_view(
                        edge,
                        view,
                        &[],
                        FragmentPlanRoot::Word(left),
                    )?;
                    let right_source = FragmentMapSemanticSource::new_view(
                        edge,
                        view,
                        &[],
                        FragmentPlanRoot::Word(right),
                    )?;
                    self.pair.resume(&left_source, &right_source, work_budget)
                }
            })?
        };
        self.active = Some(request);
        match result {
            OwnedSemanticPairProgress::Pending { work_charged } => {
                Ok(OwnedSemanticMapCompareProgress::Pending { work_charged })
            }
            OwnedSemanticPairProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            } => Ok(OwnedSemanticMapCompareProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            }),
            OwnedSemanticPairProgress::Ready {
                work_charged,
                ordering,
            } => {
                sorter.supply_comparison(ordering)?;
                if self.pair.outcome.is_some() {
                    self.pair.reset_after_ready()?;
                }
                self.active = None;
                Ok(OwnedSemanticMapCompareProgress::Ready { work_charged })
            }
        }
    }
}

pub(super) enum OwnedSemanticFragmentScheduleProgress {
    Pending {
        work_charged: usize,
    },
    NeedOrderCapacity {
        work_charged: usize,
        required: OwnedSemanticMapOrderCapacity,
    },
    NeedScratch {
        work_charged: usize,
        required: usize,
    },
    NeedPairCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Ready {
        work_charged: usize,
    },
}

enum OwnedSemanticFragmentScheduleState {
    Order(OwnedSemanticMapOrderBuilder),
    Sort {
        sorter: OwnedSemanticMapSorter,
        comparator: OwnedSemanticMapSortComparator,
    },
    Ready(OwnedSemanticMapSorter),
}

/// One fully retained Fragment backing schedule. Transitions from pair-index
/// order through source-relative sort without a borrowed word surviving a
/// yield. A map key that reaches an opaque Store still fails closed until the
/// cross-backing semantic source is available.
pub(super) struct OwnedSemanticFragmentScheduleSlot {
    state: Option<OwnedSemanticFragmentScheduleState>,
}

impl OwnedSemanticFragmentScheduleSlot {
    pub(super) fn new(
        discovery: OwnedSemanticMapDiscovery,
    ) -> Result<Self, PersistentMapRejection> {
        Ok(Self {
            state: Some(OwnedSemanticFragmentScheduleState::Order(
                OwnedSemanticMapOrderBuilder::new(discovery)?,
            )),
        })
    }

    pub(super) fn reserve_order_capacity(
        &mut self,
        required: OwnedSemanticMapOrderCapacity,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticFragmentScheduleState::Order(builder)) = self.state.as_mut() else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment order is not active",
            });
        };
        builder.reserve_capacity(required)
    }

    pub(super) fn reserve_scratch(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticFragmentScheduleState::Sort { sorter, .. }) = self.state.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment sort is not active",
            });
        };
        sorter.reserve_scratch(required)
    }

    pub(super) fn reserve_pair_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticFragmentScheduleState::Sort { comparator, .. }) = self.state.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment comparison is not active",
            });
        };
        comparator.reserve_capacity(required_tasks, required_seen)
    }

    #[cfg(test)]
    pub(super) fn sorter(&self) -> Option<&OwnedSemanticMapSorter> {
        match self.state.as_ref()? {
            OwnedSemanticFragmentScheduleState::Ready(sorter) => Some(sorter),
            _ => None,
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unchanged move-only schedule slot without allocation"
    )]
    pub(super) fn into_sorter(mut self) -> Result<OwnedSemanticMapSorter, Self> {
        match self.state.take() {
            Some(OwnedSemanticFragmentScheduleState::Ready(sorter)) => Ok(sorter),
            state => {
                self.state = state;
                Err(self)
            }
        }
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticFragmentScheduleProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment schedule needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            match self.state.as_mut() {
                Some(OwnedSemanticFragmentScheduleState::Order(builder)) => {
                    match builder.resume(1)? {
                        OwnedSemanticMapOrderProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticMapOrderProgress::NeedCapacity {
                            work_charged,
                            required,
                        } => {
                            return Ok(OwnedSemanticFragmentScheduleProgress::NeedOrderCapacity {
                                work_charged: charged + work_charged,
                                required,
                            });
                        }
                        OwnedSemanticMapOrderProgress::Ready { work_charged } => {
                            charged += work_charged;
                            let Some(OwnedSemanticFragmentScheduleState::Order(builder)) =
                                self.state.take()
                            else {
                                unreachable!("checked Fragment order state");
                            };
                            self.state = Some(OwnedSemanticFragmentScheduleState::Sort {
                                sorter: OwnedSemanticMapSorter::new(builder)?,
                                comparator: OwnedSemanticMapSortComparator::new(),
                            });
                        }
                    }
                }
                Some(OwnedSemanticFragmentScheduleState::Sort { sorter, comparator }) => {
                    match sorter.resume(1)? {
                        OwnedSemanticMapSortProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticMapSortProgress::NeedCapacity {
                            work_charged,
                            required_scratch,
                        } => {
                            return Ok(OwnedSemanticFragmentScheduleProgress::NeedScratch {
                                work_charged: charged + work_charged,
                                required: required_scratch,
                            });
                        }
                        OwnedSemanticMapSortProgress::Compare { work_charged, .. } => {
                            charged += work_charged;
                            if charged >= work_budget {
                                break;
                            }
                            match comparator.resume(sorter, 1)? {
                                OwnedSemanticMapCompareProgress::Pending { work_charged } => {
                                    charged += work_charged;
                                }
                                OwnedSemanticMapCompareProgress::Ready { work_charged } => {
                                    charged += work_charged.max(1);
                                }
                                OwnedSemanticMapCompareProgress::NeedCapacity {
                                    work_charged,
                                    required_tasks,
                                    required_seen,
                                } => {
                                    return Ok(
                                        OwnedSemanticFragmentScheduleProgress::NeedPairCapacity {
                                            work_charged: charged + work_charged,
                                            required_tasks,
                                            required_seen,
                                        },
                                    );
                                }
                            }
                        }
                        OwnedSemanticMapSortProgress::Ready { work_charged } => {
                            charged += work_charged;
                            let Some(OwnedSemanticFragmentScheduleState::Sort { sorter, .. }) =
                                self.state.take()
                            else {
                                unreachable!("checked Fragment sort state");
                            };
                            self.state = Some(OwnedSemanticFragmentScheduleState::Ready(sorter));
                        }
                    }
                }
                Some(OwnedSemanticFragmentScheduleState::Ready(_)) => {
                    return Ok(OwnedSemanticFragmentScheduleProgress::Ready {
                        work_charged: charged,
                    });
                }
                None => {
                    return Err(PersistentMapRejection::SemanticContract {
                        message: "owned semantic Fragment schedule was consumed",
                    });
                }
            }
        }
        Ok(OwnedSemanticFragmentScheduleProgress::Pending {
            work_charged: charged,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OwnedSemanticNestedStoreCapacity {
    stores: usize,
    indices: usize,
    fragment_roots: usize,
    fragment_indices: usize,
    store_starts: usize,
    entry_checkpoints: usize,
}

pub(super) enum OwnedSemanticNestedStoreProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: OwnedSemanticNestedStoreCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

/// First nested-Store preparation stage for detached Fragment maps. It
/// records immutable physical checkpoints and nested Store dependencies one
/// key or value at a time. The exact source remains in `discovery`, which is
/// passed back on every continuation; this cursor holds only cloned Store
/// edges, Fragment roots, and scalar checkpoints. Retained Fragment roots
/// require their own bounded map schedules before comparison can publish.
pub(super) struct OwnedSemanticNestedStoreDiscovery {
    source_identity: Option<UniqueFragmentIdentity>,
    initial_index: usize,
    stores: Vec<Arc<PersistentMapStore>>,
    indices: SemanticTable<PersistentNestedStoreIdentity, usize>,
    fragment_roots: Vec<PersistentRoot>,
    fragment_indices: SemanticTable<(UniqueFragmentIdentity, ResolvedFragmentRoot), usize>,
    store_starts: Vec<usize>,
    entry_checkpoints: Vec<OtpHamtCursorCheckpoint>,
    current_store: usize,
    current_checkpoint: Option<OtpHamtCursorCheckpoint>,
    scan_started: bool,
    side: u8,
    complete: bool,
}

impl OwnedSemanticNestedStoreDiscovery {
    pub(super) fn new(
        discovery: &OwnedSemanticMapDiscovery,
    ) -> Result<Self, PersistentMapRejection> {
        if !discovery.complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic map discovery is incomplete",
            });
        }
        Ok(Self {
            source_identity: discovery.edge.as_ref().map(|edge| edge.identity()),
            initial_index: 0,
            stores: Vec::new(),
            indices: SemanticTable::default(),
            fragment_roots: Vec::new(),
            fragment_indices: SemanticTable::default(),
            store_starts: Vec::new(),
            entry_checkpoints: Vec::new(),
            current_store: 0,
            current_checkpoint: None,
            scan_started: false,
            side: 0,
            complete: false,
        })
    }

    pub(super) fn reserve_capacity(
        &mut self,
        required: OwnedSemanticNestedStoreCapacity,
    ) -> Result<(), PersistentMapRejection> {
        if required.stores > self.stores.len() {
            let additional = required.stores - self.stores.len();
            reserve_semantic_vec(
                &mut self.stores,
                additional,
                false,
                "owned semantic nested Stores",
            )?;
        }
        if required.indices > self.indices.len() {
            let additional = required.indices - self.indices.len();
            reserve_semantic_table(
                &mut self.indices,
                additional,
                "owned semantic nested Store indices",
            )?;
        }
        if required.fragment_roots > self.fragment_roots.len() {
            let additional = required.fragment_roots - self.fragment_roots.len();
            reserve_semantic_vec(
                &mut self.fragment_roots,
                additional,
                false,
                "owned semantic cross-backing Fragment roots",
            )?;
        }
        if required.fragment_indices > self.fragment_indices.len() {
            let additional = required.fragment_indices - self.fragment_indices.len();
            reserve_semantic_table(
                &mut self.fragment_indices,
                additional,
                "owned semantic cross-backing Fragment indices",
            )?;
        }
        if required.store_starts > self.store_starts.len() {
            let additional = required.store_starts - self.store_starts.len();
            reserve_semantic_vec(
                &mut self.store_starts,
                additional,
                false,
                "owned semantic nested Store ranges",
            )?;
        }
        if required.entry_checkpoints > self.entry_checkpoints.len() {
            let additional = required.entry_checkpoints - self.entry_checkpoints.len();
            reserve_semantic_vec(
                &mut self.entry_checkpoints,
                additional,
                false,
                "owned semantic nested Store checkpoints",
            )?;
        }
        Ok(())
    }

    fn has_capacity(&self, required: OwnedSemanticNestedStoreCapacity) -> bool {
        self.stores.capacity() >= required.stores
            && self.indices.capacity() >= required.indices
            && self.fragment_roots.capacity() >= required.fragment_roots
            && self.fragment_indices.capacity() >= required.fragment_indices
            && self.store_starts.capacity() >= required.store_starts
            && self.entry_checkpoints.capacity() >= required.entry_checkpoints
    }

    fn required_for_store(
        &self,
    ) -> Result<OwnedSemanticNestedStoreCapacity, PersistentMapRejection> {
        Ok(OwnedSemanticNestedStoreCapacity {
            stores: self
                .stores
                .len()
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            indices: self
                .indices
                .len()
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            ..OwnedSemanticNestedStoreCapacity::default()
        })
    }

    /// Add one Store exposed by a cross-backing Fragment map. Its exact Arc
    /// remains with the caller on allocation refusal, and a newly admitted
    /// Store reopens the bounded census without replacing any prior index.
    pub(super) fn register_opaque_store(
        &mut self,
        store: &Arc<PersistentMapStore>,
    ) -> Result<bool, PersistentMapRejection> {
        let identity = PersistentNestedStoreIdentity::from_store(store);
        if self.indices.contains_key(&identity) {
            return Ok(false);
        }
        let required = self.required_for_store()?;
        self.reserve_capacity(required)?;
        let index = self.stores.len();
        self.stores.push(Arc::clone(store));
        self.indices.insert(identity, index);
        self.complete = false;
        Ok(true)
    }

    fn register_pair_fragment_root(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<(), PersistentMapRejection> {
        let identity = root
            .fragment_storage_identity()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let resolved = root
            .resolve_fragment()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        let locus = (identity, resolved);
        if self.fragment_indices.contains_key(&locus) {
            return Ok(());
        }
        let required = OwnedSemanticNestedStoreCapacity {
            fragment_roots: self
                .fragment_roots
                .len()
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            fragment_indices: self
                .fragment_indices
                .len()
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
            ..OwnedSemanticNestedStoreCapacity::default()
        };
        self.reserve_capacity(required)?;
        let index = self.fragment_roots.len();
        self.fragment_roots.push(root.clone());
        self.fragment_indices.insert(locus, index);
        self.complete = false;
        Ok(())
    }

    pub(super) fn resume(
        &mut self,
        discovery: &OwnedSemanticMapDiscovery,
        work_budget: usize,
    ) -> Result<OwnedSemanticNestedStoreProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store discovery needs work budget",
            });
        }
        if !discovery.complete
            || self.source_identity != discovery.edge.as_ref().map(|edge| edge.identity())
        {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        if self.complete {
            return Ok(OwnedSemanticNestedStoreProgress::Ready { work_charged: 0 });
        }
        let mut charged = 0;
        while charged < work_budget {
            if let Some(opaque) = discovery.opaque_maps.get(self.initial_index) {
                let identity = PersistentNestedStoreIdentity::from_store(&opaque.store);
                if !self.indices.contains_key(&identity) {
                    let required = self.required_for_store()?;
                    if !self.has_capacity(required) {
                        return Ok(OwnedSemanticNestedStoreProgress::NeedCapacity {
                            work_charged: charged,
                            required,
                        });
                    }
                    let index = self.stores.len();
                    self.stores.push(Arc::clone(&opaque.store));
                    self.indices.insert(identity, index);
                }
                self.initial_index += 1;
                charged += 1;
                continue;
            }
            let Some(store) = self.stores.get(self.current_store).cloned() else {
                self.complete = true;
                return Ok(OwnedSemanticNestedStoreProgress::Ready {
                    work_charged: charged,
                });
            };
            if !self.scan_started {
                let required = OwnedSemanticNestedStoreCapacity {
                    store_starts: self
                        .store_starts
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    ..OwnedSemanticNestedStoreCapacity::default()
                };
                if !self.has_capacity(required) {
                    return Ok(OwnedSemanticNestedStoreProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                self.current_checkpoint =
                    store.map.cursor().map_err(map_cursor_error)?.checkpoint();
                self.store_starts.push(self.entry_checkpoints.len());
                self.scan_started = true;
                charged += 1;
                continue;
            }
            let Some(checkpoint) = self.current_checkpoint else {
                self.current_store += 1;
                self.scan_started = false;
                charged += 1;
                continue;
            };
            let entry = store
                .map
                .entry_from_checkpoint(checkpoint)
                .map_err(map_snapshot_resume_error)?;
            if self.side < 2 {
                let root = if self.side == 0 {
                    entry.key()
                } else {
                    entry.value()
                };
                if let Some(child) = root.nested_store_edge() {
                    let identity = child.identity();
                    if !self.indices.contains_key(&identity) {
                        let required = self.required_for_store()?;
                        if !self.has_capacity(required) {
                            return Ok(OwnedSemanticNestedStoreProgress::NeedCapacity {
                                work_charged: charged,
                                required,
                            });
                        }
                        let index = self.stores.len();
                        self.stores.push(Arc::clone(&child.0));
                        self.indices.insert(identity, index);
                    }
                }
                if let Some(identity) = root.fragment_storage_identity() {
                    let resolved = root
                        .resolve_fragment()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                    let locus = (identity, resolved);
                    if !self.fragment_indices.contains_key(&locus) {
                        let required = OwnedSemanticNestedStoreCapacity {
                            fragment_roots: self
                                .fragment_roots
                                .len()
                                .checked_add(1)
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                            fragment_indices: self
                                .fragment_indices
                                .len()
                                .checked_add(1)
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                            ..OwnedSemanticNestedStoreCapacity::default()
                        };
                        if !self.has_capacity(required) {
                            return Ok(OwnedSemanticNestedStoreProgress::NeedCapacity {
                                work_charged: charged,
                                required,
                            });
                        }
                        let index = self.fragment_roots.len();
                        self.fragment_roots.push(root.clone());
                        self.fragment_indices.insert(locus, index);
                    }
                }
                self.side += 1;
                charged += 1;
                continue;
            }
            let required = OwnedSemanticNestedStoreCapacity {
                entry_checkpoints: self
                    .entry_checkpoints
                    .len()
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
                ..OwnedSemanticNestedStoreCapacity::default()
            };
            if !self.has_capacity(required) {
                return Ok(OwnedSemanticNestedStoreProgress::NeedCapacity {
                    work_charged: charged,
                    required,
                });
            }
            let mut cursor = store
                .map
                .cursor_from_checkpoint(checkpoint)
                .map_err(map_snapshot_resume_error)?;
            cursor.advance().map_err(map_snapshot_resume_error)?;
            let next = cursor.checkpoint();
            self.entry_checkpoints.push(checkpoint);
            self.current_checkpoint = next;
            self.side = 0;
            charged += 1;
        }
        Ok(OwnedSemanticNestedStoreProgress::Pending {
            work_charged: charged,
        })
    }
}

pub(super) enum OwnedSemanticForeignFragmentProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_sources: usize,
        required_indices: usize,
    },
    NeedMapCapacity {
        work_charged: usize,
        source: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

pub(super) enum OwnedSemanticForeignOpaqueProgress {
    Pending { work_charged: usize },
    Ready { work_charged: usize },
}

/// Groups the Store census's retained Fragment roots by exact backing. One
/// source discovery accepts every root in that backing and yields on each
/// graph step; a later cross-backing coordinator will feed any opaque maps it
/// finds back into the Store census before semantic comparison is published.
pub(super) struct OwnedSemanticForeignFragmentDiscovery {
    sources: Vec<OwnedSemanticMapDiscovery>,
    indices: SemanticTable<UniqueFragmentIdentity, usize>,
    opaque_next: Vec<usize>,
    next_root: usize,
    next_source: usize,
    next_opaque_source: usize,
}

impl OwnedSemanticForeignFragmentDiscovery {
    pub(super) fn new(
        nested: &OwnedSemanticNestedStoreDiscovery,
    ) -> Result<Self, PersistentMapRejection> {
        if !nested.complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic foreign Fragment census is incomplete",
            });
        }
        Ok(Self {
            sources: Vec::new(),
            indices: SemanticTable::default(),
            opaque_next: Vec::new(),
            next_root: 0,
            next_source: 0,
            next_opaque_source: 0,
        })
    }

    pub(super) fn reserve_capacity(
        &mut self,
        required_sources: usize,
        required_indices: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required_sources > self.sources.len() {
            let additional = required_sources - self.sources.len();
            reserve_semantic_vec(
                &mut self.sources,
                additional,
                false,
                "owned semantic foreign Fragment sources",
            )?;
        }
        if required_indices > self.indices.len() {
            let additional = required_indices - self.indices.len();
            reserve_semantic_table(
                &mut self.indices,
                additional,
                "owned semantic foreign Fragment indices",
            )?;
        }
        if required_sources > self.opaque_next.len() {
            let additional = required_sources - self.opaque_next.len();
            reserve_semantic_vec(
                &mut self.opaque_next,
                additional,
                false,
                "owned semantic foreign opaque cursors",
            )?;
        }
        Ok(())
    }

    pub(super) fn reserve_map_capacity(
        &mut self,
        source: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    ) -> Result<(), PersistentMapRejection> {
        self.sources
            .get_mut(source)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .reserve_capacity(required)
    }

    pub(super) fn resume(
        &mut self,
        nested: &OwnedSemanticNestedStoreDiscovery,
        work_budget: usize,
    ) -> Result<OwnedSemanticForeignFragmentProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic foreign Fragment discovery needs work budget",
            });
        }
        if !nested.complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic foreign Fragment census is incomplete",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            if let Some(root) = nested.fragment_roots.get(self.next_root) {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if let Some(source) = self.indices.get(&identity).copied() {
                    self.sources
                        .get_mut(source)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .register_same_backing_root(root)?;
                    self.next_source = self.next_source.min(source);
                    self.next_opaque_source = self.next_opaque_source.min(source);
                } else {
                    let required_sources = self
                        .sources
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    let required_indices = self
                        .indices
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    if self.sources.capacity() < required_sources
                        || self.indices.capacity() < required_indices
                        || self.opaque_next.capacity() < required_sources
                    {
                        return Ok(OwnedSemanticForeignFragmentProgress::NeedCapacity {
                            work_charged: charged,
                            required_sources,
                            required_indices,
                        });
                    }
                    let PersistentMapPairRoot::Fragment(fragment) =
                        root.clone_for_map_pair_import()
                    else {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    };
                    let source = self.sources.len();
                    self.sources.push(OwnedSemanticMapDiscovery::new(
                        OwnedTerm::from_persistent_map_pair_fragment(fragment),
                    ));
                    self.indices.insert(identity, source);
                    self.opaque_next.push(0);
                }
                self.next_root += 1;
                charged += 1;
                continue;
            }
            let Some(source) = self.sources.get_mut(self.next_source) else {
                return Ok(OwnedSemanticForeignFragmentProgress::Ready {
                    work_charged: charged,
                });
            };
            match source.resume(1)? {
                OwnedSemanticMapDiscoveryProgress::Pending { work_charged } => {
                    charged += work_charged;
                }
                OwnedSemanticMapDiscoveryProgress::NeedCapacity {
                    work_charged,
                    required,
                } => {
                    return Ok(OwnedSemanticForeignFragmentProgress::NeedMapCapacity {
                        work_charged: charged + work_charged,
                        source: self.next_source,
                        required,
                    });
                }
                OwnedSemanticMapDiscoveryProgress::Ready { work_charged } => {
                    self.next_source += 1;
                    charged += work_charged.max(1);
                }
            }
        }
        Ok(OwnedSemanticForeignFragmentProgress::Pending {
            work_charged: charged,
        })
    }

    /// Feed completed Fragment discoveries back into the Store census one
    /// opaque map per charge. The Store registration reserves before it
    /// mutates, so a refusal preserves this exact opaque cursor for retry.
    pub(super) fn feed_opaque_stores(
        &mut self,
        nested: &mut OwnedSemanticNestedStoreDiscovery,
        work_budget: usize,
    ) -> Result<OwnedSemanticForeignOpaqueProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic foreign opaque feed needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            let Some(source) = self.sources.get(self.next_opaque_source) else {
                return Ok(OwnedSemanticForeignOpaqueProgress::Ready {
                    work_charged: charged,
                });
            };
            if !source.complete {
                return Err(PersistentMapRejection::SemanticContract {
                    message: "owned semantic foreign Fragment discovery is incomplete",
                });
            }
            let cursor = self
                .opaque_next
                .get_mut(self.next_opaque_source)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if let Some(opaque) = source.opaque_maps.get(*cursor) {
                nested.register_opaque_store(&opaque.store)?;
                *cursor += 1;
            } else {
                self.next_opaque_source += 1;
            }
            charged += 1;
        }
        Ok(OwnedSemanticForeignOpaqueProgress::Pending {
            work_charged: charged,
        })
    }
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticCrossBackingProgress {
    Pending {
        work_charged: usize,
    },
    /// Retry the retained pair root's additional initial Fragment discovery.
    NeedInitialCapacity {
        work_charged: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    },
    NeedStoreCapacity {
        work_charged: usize,
        required: OwnedSemanticNestedStoreCapacity,
    },
    NeedForeignCapacity {
        work_charged: usize,
        required_sources: usize,
        required_indices: usize,
    },
    NeedMapCapacity {
        work_charged: usize,
        source: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

#[derive(Clone, Copy)]
enum OwnedSemanticCrossBackingPhase {
    SeedPair,
    SeedInitial,
    Stores,
    Fragments,
    OpaqueFeed,
    Complete,
}

/// Fixed-point census across a detached Fragment's opaque Store maps and
/// every Fragment or nested Store reached from their immutable entries. It
/// retains the original detached source and never exposes a partial semantic
/// plan. Each call charges at most its requested number of source edges.
pub(super) struct OwnedSemanticCrossBackingDiscovery {
    initial: OwnedSemanticMapDiscovery,
    pair_root: Option<PersistentRoot>,
    nested: OwnedSemanticNestedStoreDiscovery,
    foreign: Option<OwnedSemanticForeignFragmentDiscovery>,
    phase: OwnedSemanticCrossBackingPhase,
}

impl OwnedSemanticCrossBackingDiscovery {
    pub(super) fn new(initial: OwnedSemanticMapDiscovery) -> Result<Self, PersistentMapRejection> {
        let nested = OwnedSemanticNestedStoreDiscovery::new(&initial)?;
        Ok(Self {
            initial,
            pair_root: None,
            nested,
            foreign: None,
            phase: OwnedSemanticCrossBackingPhase::Stores,
        })
    }

    pub(super) fn new_pair(
        initial: OwnedSemanticMapDiscovery,
        other: OwnedTerm,
    ) -> Result<Self, PersistentMapRejection> {
        let mut cross = Self::new(initial)?;
        cross.pair_root = Some(other.clone_persistent_root_for_semantics());
        cross.phase = OwnedSemanticCrossBackingPhase::SeedPair;
        Ok(cross)
    }

    pub(super) fn reserve_initial_capacity(
        &mut self,
        required: OwnedSemanticMapDiscoveryCapacity,
    ) -> Result<(), PersistentMapRejection> {
        self.initial.reserve_capacity(required)
    }

    pub(super) fn reserve_store_capacity(
        &mut self,
        required: OwnedSemanticNestedStoreCapacity,
    ) -> Result<(), PersistentMapRejection> {
        self.nested.reserve_capacity(required)
    }

    pub(super) fn reserve_foreign_capacity(
        &mut self,
        required_sources: usize,
        required_indices: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.foreign
            .as_mut()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .reserve_capacity(required_sources, required_indices)
    }

    pub(super) fn reserve_map_capacity(
        &mut self,
        source: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    ) -> Result<(), PersistentMapRejection> {
        self.foreign
            .as_mut()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .reserve_map_capacity(source, required)
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticCrossBackingProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic cross-backing census needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            match self.phase {
                OwnedSemanticCrossBackingPhase::SeedPair => {
                    let root = self
                        .pair_root
                        .as_ref()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    if let Some(identity) = root.fragment_storage_identity() {
                        if self.initial.edge.as_ref().map(|edge| edge.identity()) == Some(identity)
                        {
                            self.initial.register_same_backing_root(root)?;
                        } else {
                            self.nested.register_pair_fragment_root(root)?;
                        }
                    } else if let Some(edge) = root.nested_store_edge() {
                        self.nested.register_opaque_store(&edge.0)?;
                    }
                    self.phase = OwnedSemanticCrossBackingPhase::SeedInitial;
                    charged += 1;
                }
                OwnedSemanticCrossBackingPhase::SeedInitial => match self.initial.resume(1)? {
                    OwnedSemanticMapDiscoveryProgress::Pending { work_charged } => {
                        charged += work_charged;
                    }
                    OwnedSemanticMapDiscoveryProgress::NeedCapacity {
                        work_charged,
                        required,
                    } => {
                        return Ok(OwnedSemanticCrossBackingProgress::NeedInitialCapacity {
                            work_charged: charged + work_charged,
                            required,
                        });
                    }
                    OwnedSemanticMapDiscoveryProgress::Ready { work_charged } => {
                        self.phase = OwnedSemanticCrossBackingPhase::Stores;
                        charged += work_charged.max(1);
                    }
                },
                OwnedSemanticCrossBackingPhase::Stores => {
                    match self.nested.resume(&self.initial, 1)? {
                        OwnedSemanticNestedStoreProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticNestedStoreProgress::NeedCapacity {
                            work_charged,
                            required,
                        } => {
                            return Ok(OwnedSemanticCrossBackingProgress::NeedStoreCapacity {
                                work_charged: charged + work_charged,
                                required,
                            });
                        }
                        OwnedSemanticNestedStoreProgress::Ready { work_charged } => {
                            charged += work_charged;
                            if self.foreign.is_none() {
                                self.foreign =
                                    Some(OwnedSemanticForeignFragmentDiscovery::new(&self.nested)?);
                            }
                            self.phase = OwnedSemanticCrossBackingPhase::Fragments;
                        }
                    }
                }
                OwnedSemanticCrossBackingPhase::Fragments => {
                    let foreign = self
                        .foreign
                        .as_mut()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    match foreign.resume(&self.nested, 1)? {
                        OwnedSemanticForeignFragmentProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticForeignFragmentProgress::NeedCapacity {
                            work_charged,
                            required_sources,
                            required_indices,
                        } => {
                            return Ok(OwnedSemanticCrossBackingProgress::NeedForeignCapacity {
                                work_charged: charged + work_charged,
                                required_sources,
                                required_indices,
                            });
                        }
                        OwnedSemanticForeignFragmentProgress::NeedMapCapacity {
                            work_charged,
                            source,
                            required,
                        } => {
                            return Ok(OwnedSemanticCrossBackingProgress::NeedMapCapacity {
                                work_charged: charged + work_charged,
                                source,
                                required,
                            });
                        }
                        OwnedSemanticForeignFragmentProgress::Ready { work_charged } => {
                            charged += work_charged;
                            self.phase = OwnedSemanticCrossBackingPhase::OpaqueFeed;
                        }
                    }
                }
                OwnedSemanticCrossBackingPhase::OpaqueFeed => {
                    let foreign = self
                        .foreign
                        .as_mut()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    match foreign.feed_opaque_stores(&mut self.nested, 1)? {
                        OwnedSemanticForeignOpaqueProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticForeignOpaqueProgress::Ready { work_charged } => {
                            charged += work_charged;
                            self.phase = if self.nested.complete {
                                OwnedSemanticCrossBackingPhase::Complete
                            } else {
                                OwnedSemanticCrossBackingPhase::Stores
                            };
                        }
                    }
                }
                OwnedSemanticCrossBackingPhase::Complete => {
                    return Ok(OwnedSemanticCrossBackingProgress::Ready {
                        work_charged: charged,
                    });
                }
            }
        }
        Ok(OwnedSemanticCrossBackingProgress::Pending {
            work_charged: charged,
        })
    }
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticFragmentCohortProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_sorted: usize,
    },
    NeedOrderCapacity {
        work_charged: usize,
        required: OwnedSemanticMapOrderCapacity,
    },
    NeedScratch {
        work_charged: usize,
        required: usize,
    },
    NeedPairCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Ready {
        work_charged: usize,
    },
}

/// Builds one bounded sorted Fragment schedule per distinct backing after the
/// Store/Fragment fixed point. The first slot is the exact detached source;
/// later slots follow the foreign backing index recorded by the census. A
/// scalar initial source remains retained independently and needs no map plan.
pub(super) struct OwnedSemanticFragmentScheduleCohort {
    nested: OwnedSemanticNestedStoreDiscovery,
    pair_root: Option<PersistentRoot>,
    scalar_initial: Option<OwnedSemanticMapDiscovery>,
    initial: Option<OwnedSemanticMapDiscovery>,
    initial_identity: Option<UniqueFragmentIdentity>,
    foreign: std::vec::IntoIter<OwnedSemanticMapDiscovery>,
    foreign_indices: SemanticTable<UniqueFragmentIdentity, usize>,
    active: Option<OwnedSemanticFragmentScheduleSlot>,
    sorted: Vec<OwnedSemanticMapSorter>,
}

impl OwnedSemanticFragmentScheduleCohort {
    pub(super) fn new(
        cross: OwnedSemanticCrossBackingDiscovery,
    ) -> Result<Self, PersistentMapRejection> {
        if !matches!(cross.phase, OwnedSemanticCrossBackingPhase::Complete) {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic cross-backing census is incomplete",
            });
        }
        let foreign = cross
            .foreign
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let initial_identity = cross.initial.edge.as_ref().map(|edge| edge.identity());
        let (scalar_initial, initial) = if initial_identity.is_some() {
            (None, Some(cross.initial))
        } else {
            (Some(cross.initial), None)
        };
        Ok(Self {
            nested: cross.nested,
            pair_root: cross.pair_root,
            scalar_initial,
            initial,
            initial_identity,
            foreign: foreign.sources.into_iter(),
            foreign_indices: foreign.indices,
            active: None,
            sorted: Vec::new(),
        })
    }

    pub(super) fn reserve_sorted(&mut self, required: usize) -> Result<(), PersistentMapRejection> {
        if required > self.sorted.len() {
            let additional = required - self.sorted.len();
            reserve_semantic_vec(
                &mut self.sorted,
                additional,
                false,
                "owned semantic Fragment schedule cohort",
            )?;
        }
        Ok(())
    }

    pub(super) fn reserve_order_capacity(
        &mut self,
        required: OwnedSemanticMapOrderCapacity,
    ) -> Result<(), PersistentMapRejection> {
        self.active
            .as_mut()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .reserve_order_capacity(required)
    }

    pub(super) fn reserve_scratch(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.active
            .as_mut()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .reserve_scratch(required)
    }

    pub(super) fn reserve_pair_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.active
            .as_mut()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .reserve_pair_capacity(required_tasks, required_seen)
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticFragmentCohortProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment cohort needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            if self.active.is_none() {
                if self.initial.is_none() && self.foreign.as_slice().is_empty() {
                    return Ok(OwnedSemanticFragmentCohortProgress::Ready {
                        work_charged: charged,
                    });
                }
                let required = self
                    .sorted
                    .len()
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                if self.sorted.capacity() < required {
                    return Ok(OwnedSemanticFragmentCohortProgress::NeedCapacity {
                        work_charged: charged,
                        required_sorted: required,
                    });
                }
                let source = self
                    .initial
                    .take()
                    .or_else(|| self.foreign.next())
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                self.active = Some(OwnedSemanticFragmentScheduleSlot::new(source)?);
                charged += 1;
                continue;
            }
            let slot = self.active.as_mut().expect("checked Fragment slot");
            match slot.resume(1)? {
                OwnedSemanticFragmentScheduleProgress::Pending { work_charged } => {
                    charged += work_charged;
                }
                OwnedSemanticFragmentScheduleProgress::NeedOrderCapacity {
                    work_charged,
                    required,
                } => {
                    return Ok(OwnedSemanticFragmentCohortProgress::NeedOrderCapacity {
                        work_charged: charged + work_charged,
                        required,
                    });
                }
                OwnedSemanticFragmentScheduleProgress::NeedScratch {
                    work_charged,
                    required,
                } => {
                    return Ok(OwnedSemanticFragmentCohortProgress::NeedScratch {
                        work_charged: charged + work_charged,
                        required,
                    });
                }
                OwnedSemanticFragmentScheduleProgress::NeedPairCapacity {
                    work_charged,
                    required_tasks,
                    required_seen,
                } => {
                    return Ok(OwnedSemanticFragmentCohortProgress::NeedPairCapacity {
                        work_charged: charged + work_charged,
                        required_tasks,
                        required_seen,
                    });
                }
                OwnedSemanticFragmentScheduleProgress::Ready { work_charged } => {
                    charged += work_charged;
                    let slot = self.active.take().expect("checked Fragment slot");
                    let sorter = slot.into_sorter().map_err(|_| {
                        PersistentMapRejection::SemanticContract {
                            message: "owned semantic Fragment slot was not ready",
                        }
                    })?;
                    self.sorted.push(sorter);
                    charged += usize::from(work_charged == 0);
                }
            }
        }
        Ok(OwnedSemanticFragmentCohortProgress::Pending {
            work_charged: charged,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OwnedSemanticNestedStoreOrderCapacity {
    orders: usize,
    indices: usize,
}

pub(super) enum OwnedSemanticNestedStoreOrderProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: OwnedSemanticNestedStoreOrderCapacity,
    },
    Ready {
        work_charged: usize,
    },
}

/// Records the immutable Store's physical entry coordinates and its initial
/// lineage order in charged steps. Dynamic HAMT orders still need the bounded
/// semantic sort, and retained cross-backing Fragment roots still need their
/// own schedules before a comparison can publish.
pub(super) struct OwnedSemanticNestedStoreOrderBuilder {
    discovery: OwnedSemanticNestedStoreDiscovery,
    orders: Vec<NestedMapOrder>,
    order_indices: Vec<usize>,
    store_index: usize,
    entry_index: usize,
}

impl OwnedSemanticNestedStoreOrderBuilder {
    pub(super) fn new(
        discovery: OwnedSemanticNestedStoreDiscovery,
    ) -> Result<Self, PersistentMapRejection> {
        if !discovery.complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store discovery is incomplete",
            });
        }
        Ok(Self {
            discovery,
            orders: Vec::new(),
            order_indices: Vec::new(),
            store_index: 0,
            entry_index: 0,
        })
    }

    pub(super) fn reserve_capacity(
        &mut self,
        required: OwnedSemanticNestedStoreOrderCapacity,
    ) -> Result<(), PersistentMapRejection> {
        if required.orders > self.orders.len() {
            let additional = required.orders - self.orders.len();
            reserve_semantic_vec(
                &mut self.orders,
                additional,
                false,
                "owned semantic nested Store orders",
            )?;
        }
        if required.indices > self.order_indices.len() {
            let additional = required.indices - self.order_indices.len();
            reserve_semantic_vec(
                &mut self.order_indices,
                additional,
                false,
                "owned semantic nested Store order indices",
            )?;
        }
        Ok(())
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticNestedStoreOrderProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store order needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            let Some(store) = self.discovery.stores.get(self.store_index) else {
                return Ok(OwnedSemanticNestedStoreOrderProgress::Ready {
                    work_charged: charged,
                });
            };
            let start = *self
                .discovery
                .store_starts
                .get(self.store_index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let end = self
                .discovery
                .store_starts
                .get(self.store_index + 1)
                .copied()
                .unwrap_or(self.discovery.entry_checkpoints.len());
            let len = end
                .checked_sub(start)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if len != store.len() {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "nested semantic checkpoint count differs from Store length",
                });
            }
            if self.orders.len() == self.store_index {
                let required = OwnedSemanticNestedStoreOrderCapacity {
                    orders: self
                        .orders
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    indices: self.order_indices.len(),
                };
                if self.orders.capacity() < required.orders {
                    return Ok(OwnedSemanticNestedStoreOrderProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                self.orders.push(NestedMapOrder {
                    checkpoint_start: start,
                    order_start: self.order_indices.len(),
                    len,
                });
                charged += 1;
                continue;
            }
            if self.entry_index < len {
                let physical = match &store.order_lineage {
                    PersistentMapOrderLineage::Flat(order) => {
                        if order.len() != len {
                            return Err(PersistentMapRejection::InvalidHamtInvariant {
                                message: "flat order lineage length differs from Store length",
                            });
                        }
                        *order
                            .get(self.entry_index)
                            .filter(|index| **index < len)
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    }
                    PersistentMapOrderLineage::HamtDynamic => self.entry_index,
                };
                let required = OwnedSemanticNestedStoreOrderCapacity {
                    orders: self.orders.len(),
                    indices: self
                        .order_indices
                        .len()
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                };
                if self.order_indices.capacity() < required.indices {
                    return Ok(OwnedSemanticNestedStoreOrderProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                self.order_indices.push(physical);
                self.entry_index += 1;
                charged += 1;
                continue;
            }
            self.store_index += 1;
            self.entry_index = 0;
            charged += 1;
        }
        Ok(OwnedSemanticNestedStoreOrderProgress::Pending {
            work_charged: charged,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OwnedSemanticNestedStoreSortCompare {
    store: usize,
    left_entry: usize,
    right_entry: usize,
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticNestedStoreSortProgress {
    Pending {
        work_charged: usize,
    },
    NeedDependencyCapacity {
        work_charged: usize,
        required: usize,
    },
    NeedDependencyGraphCapacity {
        work_charged: usize,
        required_ranges: usize,
        required_edges: usize,
    },
    NeedFragmentDependencyCapacity {
        work_charged: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    },
    NeedCapacity {
        work_charged: usize,
        required_scratch: usize,
    },
    Compare {
        work_charged: usize,
        request: OwnedSemanticNestedStoreSortCompare,
    },
    Ready {
        work_charged: usize,
    },
}

#[derive(Clone, Copy)]
enum OwnedSemanticNestedStoreSortStep {
    Prepare,
    Merge {
        width: usize,
        start: usize,
        left: usize,
        right: usize,
        output: usize,
    },
    CopyBack {
        width: usize,
        index: usize,
    },
    Validate {
        index: usize,
    },
    CompleteStore,
}

#[derive(Clone, Copy)]
enum OwnedSemanticStoreDependencyPhase {
    Census,
    Init,
    Dfs,
}

/// Stable dynamic HAMT order over immutable checkpoint ordinals. Comparison
/// requests name Store and physical entry ordinals only; the later semantic
/// adapter reborrows each key from the retained Store on every resume.
pub(super) struct OwnedSemanticNestedStoreSorter {
    builder: OwnedSemanticNestedStoreOrderBuilder,
    scratch: Vec<usize>,
    dependency_phase: OwnedSemanticStoreDependencyPhase,
    dependency_ranges: Vec<NestedDependencyRange>,
    dependency_edges: Vec<usize>,
    dependency_scan_store: usize,
    dependency_scan_root: usize,
    dependency_fragment: Option<OwnedSemanticMapDiscovery>,
    dependency_opaque: usize,
    dependency_states: Vec<NestedVisitState>,
    sorted_stores: Vec<bool>,
    dependency_stack: Vec<NestedDfsFrame>,
    postorder: Vec<usize>,
    dependency_start: usize,
    dependencies_ready: bool,
    sort_ordinal: usize,
    store_index: usize,
    step: OwnedSemanticNestedStoreSortStep,
    awaiting: Option<OwnedSemanticNestedStoreSortCompare>,
}

impl OwnedSemanticNestedStoreSorter {
    pub(super) fn new(
        builder: OwnedSemanticNestedStoreOrderBuilder,
    ) -> Result<Self, PersistentMapRejection> {
        if builder.store_index != builder.discovery.stores.len() {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store order is incomplete",
            });
        }
        Ok(Self {
            builder,
            scratch: Vec::new(),
            dependency_phase: OwnedSemanticStoreDependencyPhase::Census,
            dependency_ranges: Vec::new(),
            dependency_edges: Vec::new(),
            dependency_scan_store: 0,
            dependency_scan_root: 0,
            dependency_fragment: None,
            dependency_opaque: 0,
            dependency_states: Vec::new(),
            sorted_stores: Vec::new(),
            dependency_stack: Vec::new(),
            postorder: Vec::new(),
            dependency_start: 0,
            dependencies_ready: false,
            sort_ordinal: 0,
            store_index: 0,
            step: OwnedSemanticNestedStoreSortStep::Prepare,
            awaiting: None,
        })
    }

    pub(super) fn reserve_scratch(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required > self.scratch.len() {
            let additional = required - self.scratch.len();
            reserve_semantic_vec(
                &mut self.scratch,
                additional,
                false,
                "owned semantic nested Store merge scratch",
            )?;
        }
        Ok(())
    }

    pub(super) fn reserve_dependency_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required > self.dependency_states.len() {
            let additional = required - self.dependency_states.len();
            reserve_semantic_vec(
                &mut self.dependency_states,
                additional,
                false,
                "owned semantic nested Store dependency states",
            )?;
        }
        if required > self.sorted_stores.len() {
            let additional = required - self.sorted_stores.len();
            reserve_semantic_vec(
                &mut self.sorted_stores,
                additional,
                false,
                "owned semantic nested Store sort completion",
            )?;
        }
        if required > self.dependency_stack.len() {
            let additional = required - self.dependency_stack.len();
            reserve_semantic_vec(
                &mut self.dependency_stack,
                additional,
                false,
                "owned semantic nested Store dependency stack",
            )?;
        }
        if required > self.postorder.len() {
            let additional = required - self.postorder.len();
            reserve_semantic_vec(
                &mut self.postorder,
                additional,
                false,
                "owned semantic nested Store postorder",
            )?;
        }
        Ok(())
    }

    pub(super) fn reserve_dependency_graph_capacity(
        &mut self,
        required_ranges: usize,
        required_edges: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required_ranges > self.dependency_ranges.len() {
            let additional = required_ranges - self.dependency_ranges.len();
            reserve_semantic_vec(
                &mut self.dependency_ranges,
                additional,
                false,
                "owned semantic Store dependency ranges",
            )?;
        }
        if required_edges > self.dependency_edges.len() {
            let additional = required_edges - self.dependency_edges.len();
            reserve_semantic_vec(
                &mut self.dependency_edges,
                additional,
                false,
                "owned semantic Store dependency edges",
            )?;
        }
        Ok(())
    }

    pub(super) fn reserve_fragment_dependency_capacity(
        &mut self,
        required: OwnedSemanticMapDiscoveryCapacity,
    ) -> Result<(), PersistentMapRejection> {
        self.dependency_fragment
            .as_mut()
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment dependency scan is not active",
            })?
            .reserve_capacity(required)
    }

    fn append_dependency(
        &mut self,
        child: usize,
    ) -> Result<OwnedSemanticNestedStoreSortProgress, PersistentMapRejection> {
        let required_edges = self
            .dependency_edges
            .len()
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if self.dependency_edges.capacity() < required_edges {
            return Ok(
                OwnedSemanticNestedStoreSortProgress::NeedDependencyGraphCapacity {
                    work_charged: 0,
                    required_ranges: self.dependency_ranges.len(),
                    required_edges,
                },
            );
        }
        self.dependency_edges.push(child);
        self.dependency_ranges
            .get_mut(self.dependency_scan_store)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            .len += 1;
        Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 })
    }

    /// Scan one retained root edge. A Fragment discovery starts from this
    /// exact root, so unrelated roots sharing its backing add no false Store
    /// dependencies. Its source remains retained across capacity retries.
    fn resume_dependency_census(
        &mut self,
    ) -> Result<OwnedSemanticNestedStoreSortProgress, PersistentMapRejection> {
        let Some(store) = self
            .builder
            .discovery
            .stores
            .get(self.dependency_scan_store)
        else {
            self.dependency_phase = OwnedSemanticStoreDependencyPhase::Init;
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        };
        if self.dependency_ranges.len() == self.dependency_scan_store {
            let required_ranges = self
                .dependency_ranges
                .len()
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if self.dependency_ranges.capacity() < required_ranges {
                return Ok(
                    OwnedSemanticNestedStoreSortProgress::NeedDependencyGraphCapacity {
                        work_charged: 0,
                        required_ranges,
                        required_edges: self.dependency_edges.len(),
                    },
                );
            }
            self.dependency_ranges.push(NestedDependencyRange {
                start: self.dependency_edges.len(),
                len: 0,
            });
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        let order = *self
            .builder
            .orders
            .get(self.dependency_scan_store)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let roots = order
            .len
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if self.dependency_scan_root == roots {
            self.dependency_scan_store += 1;
            self.dependency_scan_root = 0;
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        if let Some(fragment) = self.dependency_fragment.as_mut() {
            if !fragment.complete {
                return match fragment.resume(1)? {
                    OwnedSemanticMapDiscoveryProgress::Pending { work_charged }
                    | OwnedSemanticMapDiscoveryProgress::Ready { work_charged } => {
                        Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged })
                    }
                    OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => Ok(
                        OwnedSemanticNestedStoreSortProgress::NeedFragmentDependencyCapacity {
                            work_charged: 0,
                            required,
                        },
                    ),
                };
            }
            if let Some(opaque) = fragment.opaque_maps.get(self.dependency_opaque) {
                let child = self
                    .builder
                    .discovery
                    .indices
                    .get(&PersistentNestedStoreIdentity::from_store(&opaque.store))
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let result = self.append_dependency(child)?;
                if matches!(result, OwnedSemanticNestedStoreSortProgress::Pending { .. }) {
                    self.dependency_opaque += 1;
                }
                return Ok(result);
            }
            self.dependency_fragment = None;
            self.dependency_opaque = 0;
            self.dependency_scan_root += 1;
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        let checkpoint = *self
            .builder
            .discovery
            .entry_checkpoints
            .get(
                order
                    .checkpoint_start
                    .checked_add(self.dependency_scan_root / 2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let entry = store
            .map
            .entry_from_checkpoint(checkpoint)
            .map_err(map_snapshot_resume_error)?;
        let root = if self.dependency_scan_root.is_multiple_of(2) {
            entry.key()
        } else {
            entry.value()
        };
        if let Some(edge) = root.nested_store_edge() {
            let child = self
                .builder
                .discovery
                .indices
                .get(&edge.identity())
                .copied()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let result = self.append_dependency(child)?;
            if matches!(result, OwnedSemanticNestedStoreSortProgress::Pending { .. }) {
                self.dependency_scan_root += 1;
            }
            return Ok(result);
        }
        if root.fragment_storage_identity().is_some() {
            let PersistentMapPairRoot::Fragment(source) = root.clone_for_map_pair_import() else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            self.dependency_fragment = Some(OwnedSemanticMapDiscovery::new(
                OwnedTerm::from_persistent_map_pair_fragment(source),
            ));
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        self.dependency_scan_root += 1;
        Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 })
    }

    /// Complete one dependency graph operation or DFS edge before sorting.
    fn resume_dependencies(
        &mut self,
    ) -> Result<OwnedSemanticNestedStoreSortProgress, PersistentMapRejection> {
        if matches!(
            self.dependency_phase,
            OwnedSemanticStoreDependencyPhase::Census
        ) {
            return self.resume_dependency_census();
        }
        let count = self.builder.discovery.stores.len();
        if self.dependency_states.len() < count {
            if self.dependency_states.capacity() < count || self.sorted_stores.capacity() < count {
                return Ok(
                    OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                        work_charged: 0,
                        required: count,
                    },
                );
            }
            self.dependency_states.push(NestedVisitState::Unseen);
            self.sorted_stores.push(false);
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        self.dependency_phase = OwnedSemanticStoreDependencyPhase::Dfs;
        if let Some(frame) = self.dependency_stack.last().copied() {
            let range = *self
                .dependency_ranges
                .get(frame.store)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if frame.next_dependency == range.len {
                if self.postorder.capacity() < count {
                    return Ok(
                        OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                            work_charged: 0,
                            required: count,
                        },
                    );
                }
                self.postorder.push(frame.store);
                self.dependency_states[frame.store] = NestedVisitState::Done;
                self.dependency_stack.pop();
                return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
            }
            let child = *self
                .dependency_edges
                .get(
                    range
                        .start
                        .checked_add(frame.next_dependency)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let frame_index = self.dependency_stack.len() - 1;
            match self
                .dependency_states
                .get(child)
                .copied()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            {
                NestedVisitState::Unseen => {
                    if self.dependency_stack.capacity() < count {
                        return Ok(
                            OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                                work_charged: 0,
                                required: count,
                            },
                        );
                    }
                    self.dependency_states[child] = NestedVisitState::Visiting;
                    self.dependency_stack.push(NestedDfsFrame {
                        store: child,
                        next_dependency: 0,
                    });
                }
                NestedVisitState::Visiting => {
                    return Err(PersistentMapRejection::CyclicNestedMapGraph);
                }
                NestedVisitState::Done => {}
            }
            self.dependency_stack
                .get_mut(frame_index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .next_dependency += 1;
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        if self.dependency_start < count {
            let start = self.dependency_start;
            self.dependency_start += 1;
            if self.dependency_states[start] == NestedVisitState::Unseen {
                if self.dependency_stack.capacity() < count {
                    self.dependency_start -= 1;
                    return Ok(
                        OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                            work_charged: 0,
                            required: count,
                        },
                    );
                }
                self.dependency_states[start] = NestedVisitState::Visiting;
                self.dependency_stack.push(NestedDfsFrame {
                    store: start,
                    next_dependency: 0,
                });
            }
            return Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 });
        }
        self.dependencies_ready = true;
        self.store_index = self.postorder.first().copied().unwrap_or(0);
        Ok(OwnedSemanticNestedStoreSortProgress::Pending { work_charged: 1 })
    }

    fn current_order(&self) -> Result<NestedMapOrder, PersistentMapRejection> {
        self.builder
            .orders
            .get(self.store_index)
            .copied()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn indices(&self) -> Result<&[usize], PersistentMapRejection> {
        let order = self.current_order()?;
        let end = order
            .order_start
            .checked_add(order.len)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.builder
            .order_indices
            .get(order.order_start..end)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn indices_mut(&mut self) -> Result<&mut [usize], PersistentMapRejection> {
        let order = self.current_order()?;
        let end = order
            .order_start
            .checked_add(order.len)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.builder
            .order_indices
            .get_mut(order.order_start..end)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn merge_start(width: usize, start: usize, len: usize) -> OwnedSemanticNestedStoreSortStep {
        OwnedSemanticNestedStoreSortStep::Merge {
            width,
            start,
            left: start,
            right: start.saturating_add(width).min(len),
            output: start,
        }
    }

    pub(super) fn supply_comparison(
        &mut self,
        ordering: Ordering,
    ) -> Result<(), PersistentMapRejection> {
        let request = self
            .awaiting
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store sort has no comparison request",
            })?;
        if request.store != self.store_index {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        match self.step {
            OwnedSemanticNestedStoreSortStep::Merge {
                width,
                start,
                mut left,
                mut right,
                output,
            } => {
                let physical = if ordering == Ordering::Greater {
                    right += 1;
                    request.right_entry
                } else {
                    left += 1;
                    request.left_entry
                };
                *self
                    .scratch
                    .get_mut(output)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)? = physical;
                self.step = OwnedSemanticNestedStoreSortStep::Merge {
                    width,
                    start,
                    left,
                    right,
                    output: output + 1,
                };
            }
            OwnedSemanticNestedStoreSortStep::Validate { index } => {
                if ordering == Ordering::Equal {
                    return Err(PersistentMapRejection::DuplicateKey);
                }
                self.step = OwnedSemanticNestedStoreSortStep::Validate { index: index + 1 };
            }
            _ => {
                return Err(PersistentMapRejection::SemanticContract {
                    message: "owned semantic nested Store sort comparison phase changed",
                });
            }
        }
        self.awaiting = None;
        Ok(())
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticNestedStoreSortProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store sort needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            if !self.dependencies_ready {
                match self.resume_dependencies()? {
                    OwnedSemanticNestedStoreSortProgress::Pending { work_charged } => {
                        charged += work_charged;
                        continue;
                    }
                    OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                        required,
                        ..
                    } => {
                        return Ok(
                            OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                                work_charged: charged,
                                required,
                            },
                        );
                    }
                    OwnedSemanticNestedStoreSortProgress::NeedDependencyGraphCapacity {
                        required_ranges,
                        required_edges,
                        ..
                    } => {
                        return Ok(
                            OwnedSemanticNestedStoreSortProgress::NeedDependencyGraphCapacity {
                                work_charged: charged,
                                required_ranges,
                                required_edges,
                            },
                        );
                    }
                    OwnedSemanticNestedStoreSortProgress::NeedFragmentDependencyCapacity {
                        required,
                        ..
                    } => {
                        return Ok(
                            OwnedSemanticNestedStoreSortProgress::NeedFragmentDependencyCapacity {
                                work_charged: charged,
                                required,
                            },
                        );
                    }
                    _ => unreachable!("dependency stage only advances its own cursor"),
                }
            }
            if self.sort_ordinal == self.postorder.len() {
                return Ok(OwnedSemanticNestedStoreSortProgress::Ready {
                    work_charged: charged,
                });
            }
            let store = self
                .builder
                .discovery
                .stores
                .get(self.store_index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if let Some(request) = self.awaiting {
                return Ok(OwnedSemanticNestedStoreSortProgress::Compare {
                    work_charged: charged,
                    request,
                });
            }
            let len = self.current_order()?.len;
            if !store.order_lineage.is_dynamic() {
                self.sorted_stores[self.store_index] = true;
                self.sort_ordinal += 1;
                self.store_index = self.postorder.get(self.sort_ordinal).copied().unwrap_or(0);
                charged += 1;
                continue;
            }
            match self.step {
                OwnedSemanticNestedStoreSortStep::Prepare => {
                    if self.scratch.len() < len {
                        let required = self.scratch.len() + 1;
                        if self.scratch.capacity() < required {
                            return Ok(OwnedSemanticNestedStoreSortProgress::NeedCapacity {
                                work_charged: charged,
                                required_scratch: required,
                            });
                        }
                        self.scratch.push(0);
                        charged += 1;
                        continue;
                    }
                    self.step = if len < 2 {
                        OwnedSemanticNestedStoreSortStep::CompleteStore
                    } else {
                        Self::merge_start(1, 0, len)
                    };
                }
                OwnedSemanticNestedStoreSortStep::Merge {
                    width,
                    start,
                    mut left,
                    mut right,
                    output,
                } => {
                    let mid = start.saturating_add(width).min(len);
                    let end = mid.saturating_add(width).min(len);
                    if output == end {
                        self.step = if end == len {
                            OwnedSemanticNestedStoreSortStep::CopyBack { width, index: 0 }
                        } else {
                            Self::merge_start(width, end, len)
                        };
                        charged += 1;
                        continue;
                    }
                    let indices = self.indices()?;
                    if left < mid && right < end {
                        let request = OwnedSemanticNestedStoreSortCompare {
                            store: self.store_index,
                            left_entry: indices[left],
                            right_entry: indices[right],
                        };
                        self.awaiting = Some(request);
                        return Ok(OwnedSemanticNestedStoreSortProgress::Compare {
                            work_charged: charged,
                            request,
                        });
                    }
                    let physical = if left < mid {
                        let entry = indices[left];
                        left += 1;
                        entry
                    } else {
                        let entry = indices[right];
                        right += 1;
                        entry
                    };
                    self.scratch[output] = physical;
                    self.step = OwnedSemanticNestedStoreSortStep::Merge {
                        width,
                        start,
                        left,
                        right,
                        output: output + 1,
                    };
                    charged += 1;
                }
                OwnedSemanticNestedStoreSortStep::CopyBack { width, index } => {
                    if index < len {
                        let physical = self.scratch[index];
                        self.indices_mut()?[index] = physical;
                        self.step = OwnedSemanticNestedStoreSortStep::CopyBack {
                            width,
                            index: index + 1,
                        };
                        charged += 1;
                        continue;
                    }
                    let next_width = width.checked_mul(2).unwrap_or(len);
                    self.step = if next_width >= len {
                        OwnedSemanticNestedStoreSortStep::Validate { index: 1 }
                    } else {
                        Self::merge_start(next_width, 0, len)
                    };
                    charged += 1;
                }
                OwnedSemanticNestedStoreSortStep::Validate { index } => {
                    if index < len {
                        let indices = self.indices()?;
                        let request = OwnedSemanticNestedStoreSortCompare {
                            store: self.store_index,
                            left_entry: indices[index - 1],
                            right_entry: indices[index],
                        };
                        self.awaiting = Some(request);
                        return Ok(OwnedSemanticNestedStoreSortProgress::Compare {
                            work_charged: charged,
                            request,
                        });
                    }
                    self.step = OwnedSemanticNestedStoreSortStep::CompleteStore;
                    charged += 1;
                }
                OwnedSemanticNestedStoreSortStep::CompleteStore => {
                    self.sorted_stores[self.store_index] = true;
                    self.sort_ordinal += 1;
                    self.store_index = self.postorder.get(self.sort_ordinal).copied().unwrap_or(0);
                    self.step = OwnedSemanticNestedStoreSortStep::Prepare;
                    charged += 1;
                }
            }
        }
        Ok(OwnedSemanticNestedStoreSortProgress::Pending {
            work_charged: charged,
        })
    }
}

pub(super) enum OwnedSemanticNestedStoreCompareProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Ready {
        work_charged: usize,
    },
}

/// Compares Store keys against finished Fragment and child Store schedules.
/// The source checks each Store projection against completed postorder bits.
struct OwnedSemanticCrossBackingStoreComparator {
    active: Option<OwnedSemanticNestedStoreSortCompare>,
    pair: OwnedSemanticPairCursor<PreparedSemanticObject>,
}

impl OwnedSemanticCrossBackingStoreComparator {
    fn new() -> Self {
        Self {
            active: None,
            pair: OwnedSemanticPairCursor::new(),
        }
    }

    fn reserve_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.pair.reserve_capacity(required_tasks, required_seen)
    }

    fn resume(
        &mut self,
        sorter: &mut OwnedSemanticNestedStoreSorter,
        fragments: &[OwnedSemanticMapSorter],
        initial_identity: Option<UniqueFragmentIdentity>,
        foreign_indices: &SemanticTable<UniqueFragmentIdentity, usize>,
        overrides: &SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
        work_budget: usize,
    ) -> Result<OwnedSemanticNestedStoreCompareProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic cross-backing Store comparison needs work budget",
            });
        }
        let request = sorter
            .awaiting
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store sorter has no comparison request",
            })?;
        if self.active.is_some_and(|active| active != request) {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic cross-backing comparison request changed",
            });
        }
        let result = {
            let order = sorter.current_order()?;
            let store = sorter
                .builder
                .discovery
                .stores
                .get(request.store)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let checkpoint = |physical| {
                sorter
                    .builder
                    .discovery
                    .entry_checkpoints
                    .get(
                        order
                            .checkpoint_start
                            .checked_add(physical)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                    )
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)
            };
            let left = store
                .map
                .entry_from_checkpoint(checkpoint(request.left_entry)?)
                .map_err(map_snapshot_resume_error)?;
            let right = store
                .map
                .entry_from_checkpoint(checkpoint(request.right_entry)?)
                .map_err(map_snapshot_resume_error)?;
            let fragment_edge = |owner: usize| {
                fragments
                    .get(owner)
                    .and_then(|fragment| fragment.builder.discovery.edge.as_ref())
            };
            let nested_store = |index: usize| sorter.builder.discovery.stores.get(index);
            let left_source = OwnedSemanticCrossBackingSchedule::borrowed_source_with_sorter(
                left.key(),
                sorter,
                fragments,
                initial_identity,
                foreign_indices,
                Some(overrides),
                &fragment_edge,
                &nested_store,
                true,
            )?;
            let right_source = OwnedSemanticCrossBackingSchedule::borrowed_source_with_sorter(
                right.key(),
                sorter,
                fragments,
                initial_identity,
                foreign_indices,
                Some(overrides),
                &fragment_edge,
                &nested_store,
                true,
            )?;
            self.pair.resume(&left_source, &right_source, work_budget)?
        };
        self.active = Some(request);
        match result {
            OwnedSemanticPairProgress::Pending { work_charged } => {
                Ok(OwnedSemanticNestedStoreCompareProgress::Pending { work_charged })
            }
            OwnedSemanticPairProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            } => Ok(OwnedSemanticNestedStoreCompareProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            }),
            OwnedSemanticPairProgress::Ready {
                work_charged,
                ordering,
            } => {
                sorter.supply_comparison(ordering)?;
                self.pair.reset_after_ready()?;
                self.active = None;
                Ok(OwnedSemanticNestedStoreCompareProgress::Ready { work_charged })
            }
        }
    }
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticCrossBackingScheduleProgress {
    Pending {
        work_charged: usize,
    },
    NeedOrderCapacity {
        work_charged: usize,
        required: OwnedSemanticNestedStoreOrderCapacity,
    },
    NeedOverrideCapacity {
        work_charged: usize,
        required: usize,
    },
    NeedDependencyCapacity {
        work_charged: usize,
        required: usize,
    },
    NeedDependencyGraphCapacity {
        work_charged: usize,
        required_ranges: usize,
        required_edges: usize,
    },
    NeedFragmentDependencyCapacity {
        work_charged: usize,
        required: OwnedSemanticMapDiscoveryCapacity,
    },
    NeedScratch {
        work_charged: usize,
        required: usize,
    },
    NeedPairCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    Ready {
        work_charged: usize,
    },
}

enum OwnedSemanticCrossBackingStoreState {
    Order(OwnedSemanticNestedStoreOrderBuilder),
    Sort {
        sorter: OwnedSemanticNestedStoreSorter,
        comparator: OwnedSemanticCrossBackingStoreComparator,
    },
    Ready(OwnedSemanticNestedStoreSorter),
}

#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum OwnedSemanticOverrideProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        required: usize,
    },
    Ready {
        work_charged: usize,
    },
}

/// Retains all finished Fragment schedules while building one nested Store
/// checkpoint order. Exact retained-root dependencies place child Stores
/// before map-valued parent keys; the source checks completion on use.
pub(super) struct OwnedSemanticCrossBackingSchedule {
    scalar_initial: Option<OwnedSemanticMapDiscovery>,
    pair_root: Option<PersistentRoot>,
    initial_identity: Option<UniqueFragmentIdentity>,
    foreign_indices: SemanticTable<UniqueFragmentIdentity, usize>,
    fragments: Vec<OwnedSemanticMapSorter>,
    store: Option<OwnedSemanticCrossBackingStoreState>,
    fragment_map_store_overrides:
        SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
    override_owner: usize,
    override_map: usize,
    overrides_complete: bool,
}

impl OwnedSemanticCrossBackingSchedule {
    pub(super) fn new(
        cohort: OwnedSemanticFragmentScheduleCohort,
    ) -> Result<Self, PersistentMapRejection> {
        if cohort.active.is_some()
            || cohort.initial.is_some()
            || !cohort.foreign.as_slice().is_empty()
        {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment cohort is incomplete",
            });
        }
        Ok(Self {
            scalar_initial: cohort.scalar_initial,
            pair_root: cohort.pair_root,
            initial_identity: cohort.initial_identity,
            foreign_indices: cohort.foreign_indices,
            fragments: cohort.sorted,
            store: Some(OwnedSemanticCrossBackingStoreState::Order(
                OwnedSemanticNestedStoreOrderBuilder::new(cohort.nested)?,
            )),
            fragment_map_store_overrides: SemanticTable::default(),
            override_owner: 0,
            override_map: 0,
            overrides_complete: false,
        })
    }

    pub(super) fn reserve_override_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        if required > self.fragment_map_store_overrides.len() {
            let additional = required - self.fragment_map_store_overrides.len();
            reserve_semantic_table(
                &mut self.fragment_map_store_overrides,
                additional,
                "owned semantic opaque Fragment map routes",
            )?;
        }
        Ok(())
    }

    /// Build only source-relative map-to-Store coordinates. The exact Store
    /// owner remains in the completed nested census; this table never owns a
    /// map, Fragment, or key and does not publish a partial semantic source.
    pub(super) fn resume_overrides(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticOverrideProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic opaque map routing needs work budget",
            });
        }
        let store_indices = match self.store.as_ref() {
            Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, .. })
            | Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) => {
                &sorter.builder.discovery.indices
            }
            _ => {
                return Err(PersistentMapRejection::SemanticContract {
                    message: "owned semantic Store order is incomplete",
                });
            }
        };
        if self.overrides_complete {
            return Ok(OwnedSemanticOverrideProgress::Ready { work_charged: 0 });
        }
        let mut charged = 0;
        while charged < work_budget {
            let Some(fragment) = self.fragments.get(self.override_owner) else {
                self.overrides_complete = true;
                return Ok(OwnedSemanticOverrideProgress::Ready {
                    work_charged: charged,
                });
            };
            if let Some(opaque) = fragment
                .builder
                .discovery
                .opaque_maps
                .get(self.override_map)
            {
                let store = store_indices
                    .get(&PersistentNestedStoreIdentity::from_store(&opaque.store))
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let required = self
                    .fragment_map_store_overrides
                    .len()
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                if self.fragment_map_store_overrides.capacity() < required {
                    return Ok(OwnedSemanticOverrideProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                let key = (
                    SemanticFragmentOwnerLocus(self.override_owner),
                    opaque.locus,
                );
                if self.fragment_map_store_overrides.contains_key(&key) {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                self.fragment_map_store_overrides.insert(key, store);
                self.override_map += 1;
            } else {
                self.override_owner += 1;
                self.override_map = 0;
            }
            charged += 1;
        }
        Ok(OwnedSemanticOverrideProgress::Pending {
            work_charged: charged,
        })
    }

    pub(super) fn reserve_order_capacity(
        &mut self,
        required: OwnedSemanticNestedStoreOrderCapacity,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Order(builder)) = self.store.as_mut() else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Store order is not active",
            });
        };
        builder.reserve_capacity(required)
    }

    pub(super) fn reserve_scratch(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, .. }) = self.store.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Store sort is not active",
            });
        };
        sorter.reserve_scratch(required)
    }

    pub(super) fn reserve_dependency_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, .. }) = self.store.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Store dependency order is not active",
            });
        };
        sorter.reserve_dependency_capacity(required)
    }

    pub(super) fn reserve_dependency_graph_capacity(
        &mut self,
        required_ranges: usize,
        required_edges: usize,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, .. }) = self.store.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Store dependency graph is not active",
            });
        };
        sorter.reserve_dependency_graph_capacity(required_ranges, required_edges)
    }

    pub(super) fn reserve_fragment_dependency_capacity(
        &mut self,
        required: OwnedSemanticMapDiscoveryCapacity,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, .. }) = self.store.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Fragment dependency graph is not active",
            });
        };
        sorter.reserve_fragment_dependency_capacity(required)
    }

    pub(super) fn reserve_pair_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Sort { comparator, .. }) =
            self.store.as_mut()
        else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic Store comparison is not active",
            });
        };
        comparator.reserve_capacity(required_tasks, required_seen)
    }

    /// Reborrow one exact root through the existing prepared semantic source.
    /// The two resolver closures are call-local projections of this retained
    /// schedule, so neither a Fragment edge nor Store entry escapes a yield.
    fn borrowed_source<'source>(
        &'source self,
        root: &'source PersistentRoot,
        fragment_edge: &'source dyn Fn(usize) -> Option<&'source PersistentFragmentSemanticEdge>,
        nested_store: &'source dyn Fn(usize) -> Option<&'source Arc<PersistentMapStore>>,
    ) -> Result<PreparedSemanticSource<'source>, PersistentMapRejection> {
        let Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) = self.store.as_ref() else {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic cross-backing schedule is incomplete",
            });
        };
        if !self.overrides_complete {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic opaque map routing is incomplete",
            });
        }
        Self::borrowed_source_with_sorter(
            root,
            sorter,
            &self.fragments,
            self.initial_identity,
            &self.foreign_indices,
            Some(&self.fragment_map_store_overrides),
            fragment_edge,
            nested_store,
            false,
        )
    }

    fn borrowed_pair_sources<'source>(
        &'source self,
        fragment_edge: &'source dyn Fn(usize) -> Option<&'source PersistentFragmentSemanticEdge>,
        nested_store: &'source dyn Fn(usize) -> Option<&'source Arc<PersistentMapStore>>,
    ) -> Result<
        (
            PreparedSemanticSource<'source>,
            PreparedSemanticSource<'source>,
        ),
        PersistentMapRejection,
    > {
        let initial = if self.initial_identity.is_some() {
            &self
                .fragments
                .first()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .builder
                .discovery
                .root
        } else {
            &self
                .scalar_initial
                .as_ref()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .root
        };
        let pair = self
            .pair_root
            .as_ref()
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic pair root is absent",
            })?;
        Ok((
            self.borrowed_source(initial, fragment_edge, nested_store)?,
            self.borrowed_source(pair, fragment_edge, nested_store)?,
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument carries a distinct borrowed source or semantic inventory used by this boundary"
    )]
    fn borrowed_source_with_sorter<'source>(
        root: &'source PersistentRoot,
        sorter: &'source OwnedSemanticNestedStoreSorter,
        fragments: &'source [OwnedSemanticMapSorter],
        initial_identity: Option<UniqueFragmentIdentity>,
        foreign_indices: &'source SemanticTable<UniqueFragmentIdentity, usize>,
        overrides: Option<
            &'source SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
        >,
        fragment_edge: &'source dyn Fn(usize) -> Option<&'source PersistentFragmentSemanticEdge>,
        nested_store: &'source dyn Fn(usize) -> Option<&'source Arc<PersistentMapStore>>,
        sorting_store_key: bool,
    ) -> Result<PreparedSemanticSource<'source>, PersistentMapRejection> {
        let prepared_root = match root.project()? {
            PersistentRootProjection::Inline(immediate) => PreparedSemanticRoot::Inline(immediate),
            PersistentRootProjection::Fragment { resolved, .. } => {
                let identity = root
                    .fragment_storage_identity()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let owner = PreparedFragmentOwnerIndices::Borrowed {
                    initial: initial_identity,
                    foreign: foreign_indices,
                }
                .get(&identity)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                PreparedSemanticRoot::Object(PreparedSemanticObject::Fragment {
                    owner: SemanticFragmentOwnerLocus(owner),
                    object: resolved,
                })
            }
            PersistentRootProjection::NestedMap => {
                let identity = root
                    .nested_store_edge()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .identity();
                let store = sorter
                    .builder
                    .discovery
                    .indices
                    .get(&identity)
                    .copied()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                if sorting_store_key && !sorter.sorted_stores.get(store).copied().unwrap_or(false) {
                    return Err(PersistentMapRejection::SemanticContract {
                        message: "Store key has an unsorted nested Store dependency",
                    });
                }
                PreparedSemanticRoot::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                ))
            }
        };
        Ok(PreparedSemanticSource {
            root: prepared_root,
            owners: PreparedSemanticOwners::Borrowed {
                fragment_edge,
                nested_store,
            },
            fragment_edge_indices: PreparedFragmentOwnerIndices::Borrowed {
                initial: initial_identity,
                foreign: foreign_indices,
            },
            fragment_owner_schedule_indices: PreparedFragmentScheduleIndices::Direct,
            fragment_schedules: PreparedFragmentSchedules::Borrowed(fragments),
            fragment_map_store_overrides: overrides,
            available_stores: sorting_store_key.then_some(&sorter.sorted_stores),
            nested_store_indices: &sorter.builder.discovery.indices,
            nested_orders: PreparedNestedOrders::Borrowed(&sorter.builder.orders),
            nested_entry_checkpoints: &sorter.builder.discovery.entry_checkpoints,
            nested_order_indices: &sorter.builder.order_indices,
        })
    }

    pub(super) fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedSemanticCrossBackingScheduleProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic cross-backing schedule needs work budget",
            });
        }
        let mut charged = 0;
        while charged < work_budget {
            if matches!(
                self.store,
                Some(OwnedSemanticCrossBackingStoreState::Sort { .. })
            ) && !self.overrides_complete
            {
                match self.resume_overrides(1)? {
                    OwnedSemanticOverrideProgress::Pending { work_charged } => {
                        charged += work_charged;
                        continue;
                    }
                    OwnedSemanticOverrideProgress::NeedCapacity { required, .. } => {
                        return Ok(
                            OwnedSemanticCrossBackingScheduleProgress::NeedOverrideCapacity {
                                work_charged: charged,
                                required,
                            },
                        );
                    }
                    OwnedSemanticOverrideProgress::Ready { work_charged } => {
                        charged += work_charged.max(1);
                        continue;
                    }
                }
            }
            match self.store.as_mut() {
                Some(OwnedSemanticCrossBackingStoreState::Order(builder)) => {
                    match builder.resume(1)? {
                        OwnedSemanticNestedStoreOrderProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticNestedStoreOrderProgress::NeedCapacity {
                            work_charged,
                            required,
                        } => {
                            return Ok(
                                OwnedSemanticCrossBackingScheduleProgress::NeedOrderCapacity {
                                    work_charged: charged + work_charged,
                                    required,
                                },
                            );
                        }
                        OwnedSemanticNestedStoreOrderProgress::Ready { work_charged } => {
                            charged += work_charged;
                            let Some(OwnedSemanticCrossBackingStoreState::Order(builder)) =
                                self.store.take()
                            else {
                                unreachable!("checked Store order state");
                            };
                            self.store = Some(OwnedSemanticCrossBackingStoreState::Sort {
                                sorter: OwnedSemanticNestedStoreSorter::new(builder)?,
                                comparator: OwnedSemanticCrossBackingStoreComparator::new(),
                            });
                        }
                    }
                }
                Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, comparator }) => {
                    match sorter.resume(1)? {
                        OwnedSemanticNestedStoreSortProgress::Pending { work_charged } => {
                            charged += work_charged;
                        }
                        OwnedSemanticNestedStoreSortProgress::NeedDependencyCapacity {
                            work_charged,
                            required,
                        } => {
                            return Ok(
                                OwnedSemanticCrossBackingScheduleProgress::NeedDependencyCapacity {
                                    work_charged: charged + work_charged,
                                    required,
                                },
                            );
                        }
                        OwnedSemanticNestedStoreSortProgress::NeedDependencyGraphCapacity {
                            work_charged,
                            required_ranges,
                            required_edges,
                        } => {
                            return Ok(OwnedSemanticCrossBackingScheduleProgress::NeedDependencyGraphCapacity {
                                work_charged: charged + work_charged,
                                required_ranges,
                                required_edges,
                            });
                        }
                        OwnedSemanticNestedStoreSortProgress::NeedFragmentDependencyCapacity {
                            work_charged,
                            required,
                        } => {
                            return Ok(OwnedSemanticCrossBackingScheduleProgress::NeedFragmentDependencyCapacity {
                                work_charged: charged + work_charged,
                                required,
                            });
                        }
                        OwnedSemanticNestedStoreSortProgress::NeedCapacity {
                            work_charged,
                            required_scratch,
                        } => {
                            return Ok(OwnedSemanticCrossBackingScheduleProgress::NeedScratch {
                                work_charged: charged + work_charged,
                                required: required_scratch,
                            });
                        }
                        OwnedSemanticNestedStoreSortProgress::Compare { work_charged, .. } => {
                            charged += work_charged;
                            if charged >= work_budget {
                                break;
                            }
                            match comparator.resume(
                                sorter,
                                &self.fragments,
                                self.initial_identity,
                                &self.foreign_indices,
                                &self.fragment_map_store_overrides,
                                1,
                            )? {
                                OwnedSemanticNestedStoreCompareProgress::Pending {
                                    work_charged,
                                } => {
                                    charged += work_charged;
                                }
                                OwnedSemanticNestedStoreCompareProgress::NeedCapacity {
                                    work_charged,
                                    required_tasks,
                                    required_seen,
                                } => {
                                    return Ok(
                                        OwnedSemanticCrossBackingScheduleProgress::NeedPairCapacity {
                                            work_charged: charged + work_charged,
                                            required_tasks,
                                            required_seen,
                                        },
                                    );
                                }
                                OwnedSemanticNestedStoreCompareProgress::Ready { work_charged } => {
                                    charged += work_charged.max(1);
                                }
                            }
                        }
                        OwnedSemanticNestedStoreSortProgress::Ready { work_charged } => {
                            charged += work_charged;
                            let Some(OwnedSemanticCrossBackingStoreState::Sort { sorter, .. }) =
                                self.store.take()
                            else {
                                unreachable!("checked Store sort state");
                            };
                            self.store = Some(OwnedSemanticCrossBackingStoreState::Ready(sorter));
                        }
                    }
                }
                Some(OwnedSemanticCrossBackingStoreState::Ready(_)) => {
                    return Ok(OwnedSemanticCrossBackingScheduleProgress::Ready {
                        work_charged: charged,
                    });
                }
                None => {
                    return Err(PersistentMapRejection::SemanticContract {
                        message: "owned semantic Store schedule was consumed",
                    });
                }
            }
        }
        Ok(OwnedSemanticCrossBackingScheduleProgress::Pending {
            work_charged: charged,
        })
    }
}

fn fragment_object_field_count(
    owner: &impl FragmentSemanticOwner,
    backing: &FragmentBackingV1,
    object: ResolvedFragmentRoot,
) -> Result<usize, PersistentMapRejection> {
    match object.shape() {
        FragmentObjectShape::Tuple | FragmentObjectShape::Cons | FragmentObjectShape::Fun => {
            Ok(backing.object_fields(object)?.len())
        }
        FragmentObjectShape::NativeRecord => {
            Ok(backing.native_record_projection(object)?.field_count())
        }
        FragmentObjectShape::HamtMap if backing.is_private_map_allocation(object)? => {
            Ok(backing.object_fields(object)?.len())
        }
        FragmentObjectShape::HamtMap if owner.is_opaque_persistent_map(object)? => Ok(0),
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => backing
            .structural_map_projection(object)?
            .pair_count()
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow),
        FragmentObjectShape::Float
        | FragmentObjectShape::BigInt
        | FragmentObjectShape::Ref
        | FragmentObjectShape::Port
        | FragmentObjectShape::Pid
        | FragmentObjectShape::Binary
        | FragmentObjectShape::BitBinary
        | FragmentObjectShape::Resource
        | FragmentObjectShape::MagicRef => Ok(0),
    }
}

fn fragment_object_field(
    backing: &FragmentBackingV1,
    object: ResolvedFragmentRoot,
    index: usize,
) -> Result<FragmentStorageWord, PersistentMapRejection> {
    if object.shape() == FragmentObjectShape::NativeRecord {
        backing
            .native_record_projection(object)?
            .value(index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    } else {
        backing
            .object_fields(object)?
            .get(index)
            .copied()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }
}

fn finish_semantic_exact_box<T>(
    values: Vec<T>,
    stage: &'static str,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<Box<[T]>, PersistentMapRejection> {
    if values.len() == values.capacity() {
        return Ok(values.into_boxed_slice());
    }
    let expected = values.len();
    let replaced_payload_bytes = values
        .capacity()
        .checked_mul(size_of::<T>())
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let mut exact = Vec::new();
    reserve_semantic_vec_with_budget(&mut exact, expected, true, stage, budget)?;
    if exact.capacity() != expected {
        return Err(PersistentMapRejection::Storage { stage });
    }
    exact.extend(values);
    if let Some(budget) = budget {
        budget.release_known_payload_bytes(replaced_payload_bytes)?;
    }
    Ok(exact.into_boxed_slice())
}

fn finish_schedule_exact_box<T>(
    values: ScheduleVec<T>,
    stage: &'static str,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<ScheduleBox<T>, PersistentMapRejection> {
    if values.len() == values.capacity() {
        return Ok(values.into_boxed_slice());
    }
    let expected = values.len();
    let replaced_payload_bytes = values
        .capacity()
        .checked_mul(size_of::<T>())
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let mut exact = ScheduleVec::new_in(values.allocator().clone());
    reserve_schedule_vec_with_budget(&mut exact, expected, true, stage, budget)?;
    if exact.capacity() != expected {
        return Err(PersistentMapRejection::Storage { stage });
    }
    exact.extend(values);
    if let Some(budget) = budget {
        budget.release_known_payload_bytes(replaced_payload_bytes)?;
    }
    Ok(exact.into_boxed_slice())
}

fn record_exact_box_peak<T>(
    len: usize,
    capacity: usize,
    live: &mut u64,
    peak: &mut u64,
) -> Result<(), PersistentMapRejection> {
    if len == capacity {
        return Ok(());
    }
    let builder_bytes = payload_bytes(capacity, size_of::<T>())?;
    let retained_bytes = payload_bytes(len, size_of::<T>())?;
    *peak = (*peak).max(
        live.checked_add(retained_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?,
    );
    *live = live
        .checked_sub(builder_bytes)
        .and_then(|bytes| bytes.checked_add(retained_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok(())
}

#[derive(Clone, Copy)]
struct FragmentMapScheduleReportInputs {
    semantic_work: SemanticWork,
    validation_work: SemanticWork,
    map_count: usize,
    pair_count: usize,
    builder_map_capacity: usize,
    builder_order_capacity: usize,
    builder_pair_index_capacity: usize,
    builder_loader_pair_index_capacity: usize,
    map_box_replaced: bool,
    order_box_replaced: bool,
    pair_index_box_replaced: bool,
    loader_pair_index_box_replaced: bool,
    discovery_visit_capacity: usize,
    discovery_stack_capacity: usize,
    opaque_map_capacity: usize,
    opaque_semantic_known_payload_bytes: usize,
    postorder_capacity: usize,
    comparison_scratch_peak: u64,
    comparison_task_capacity: usize,
    comparison_seen_capacity: usize,
    current_order_capacity: usize,
    current_map_key_capacity: usize,
    sort_scratch_capacity: usize,
}

struct UnreportedCanonicalFragmentMapSchedule {
    plan: CanonicalFragmentMapSchedule,
    opaque_maps: ScheduleVec<FragmentOpaquePersistentMap>,
    report: FragmentMapScheduleReportInputs,
}

fn fragment_map_schedule_report(
    plan: &CanonicalFragmentMapSchedule,
    inputs: FragmentMapScheduleReportInputs,
) -> Result<CanonicalFragmentMapScheduleReport, PersistentMapRejection> {
    let retained_map_locus_bytes =
        payload_bytes(plan.maps.len(), size_of::<ResolvedFragmentRoot>())?;
    let retained_order_range_bytes =
        payload_bytes(plan.orders.len(), size_of::<CanonicalFragmentMapOrder>())?;
    let retained_canonical_pair_index_bytes =
        payload_bytes(plan.pair_indices.len(), size_of::<usize>())?;
    let retained_loader_pair_index_bytes =
        payload_bytes(plan.loader_pair_indices.len(), size_of::<usize>())?;
    let retained_pair_index_bytes = retained_canonical_pair_index_bytes
        .checked_add(retained_loader_pair_index_bytes)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let retained_postorder_bytes = payload_bytes(plan.postorder.len(), size_of::<usize>())?;
    let retained_map_index_entry_payload_bytes = payload_bytes(
        plan.map_indices.capacity(),
        size_of::<(ResolvedFragmentRoot, usize)>(),
    )?;
    let retained_known_payload_bytes = retained_map_locus_bytes
        .checked_add(retained_order_range_bytes)
        .and_then(|bytes| bytes.checked_add(retained_pair_index_bytes))
        .and_then(|bytes| bytes.checked_add(retained_postorder_bytes))
        .and_then(|bytes| bytes.checked_add(retained_map_index_entry_payload_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let common_builder_bytes = payload_bytes(
        inputs.discovery_visit_capacity,
        size_of::<(ResolvedFragmentRoot, NestedVisitState)>(),
    )?
    .checked_add(payload_bytes(
        inputs.discovery_stack_capacity,
        size_of::<FragmentCopyScheduleFrame>(),
    )?)
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(
                inputs.opaque_map_capacity,
                size_of::<FragmentOpaquePersistentMap>(),
            )
            .ok()?,
        )
    })
    .and_then(|bytes| bytes.checked_add(inputs.opaque_semantic_known_payload_bytes as u64))
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    let phase_scratch_peak = inputs
        .comparison_scratch_peak
        .max(inputs.validation_work.scratch_peak_known_payload_bytes);
    let postbox_transient_bytes = payload_bytes(inputs.current_order_capacity, size_of::<usize>())?
        .checked_add(payload_bytes(
            inputs.current_map_key_capacity,
            size_of::<FragmentStorageWord>(),
        )?)
        .and_then(|bytes| {
            bytes.checked_add(payload_bytes(inputs.sort_scratch_capacity, size_of::<usize>()).ok()?)
        })
        .and_then(|bytes| bytes.checked_add(phase_scratch_peak))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let builder_vector_bytes = payload_bytes(
        inputs.builder_map_capacity,
        size_of::<ResolvedFragmentRoot>(),
    )?
    .checked_add(payload_bytes(
        inputs.builder_order_capacity,
        size_of::<CanonicalFragmentMapOrder>(),
    )?)
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(inputs.builder_pair_index_capacity, size_of::<usize>()).ok()?,
        )
    })
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(
                inputs.builder_loader_pair_index_capacity,
                size_of::<usize>(),
            )
            .ok()?,
        )
    })
    .and_then(|bytes| {
        bytes.checked_add(payload_bytes(inputs.postorder_capacity, size_of::<usize>()).ok()?)
    })
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    let builder_map_bytes = payload_bytes(
        inputs.builder_map_capacity,
        size_of::<ResolvedFragmentRoot>(),
    )?;
    let builder_order_bytes = payload_bytes(
        inputs.builder_order_capacity,
        size_of::<CanonicalFragmentMapOrder>(),
    )?;
    let builder_pair_index_bytes =
        payload_bytes(inputs.builder_pair_index_capacity, size_of::<usize>())?;
    let builder_loader_pair_index_bytes = payload_bytes(
        inputs.builder_loader_pair_index_capacity,
        size_of::<usize>(),
    )?;
    let builder_postorder_bytes = payload_bytes(inputs.postorder_capacity, size_of::<usize>())?;
    let mut boxing_live_bytes = builder_vector_bytes;
    let mut boxing_peak_bytes = boxing_live_bytes;
    if inputs.map_box_replaced {
        boxing_peak_bytes = boxing_peak_bytes.max(
            boxing_live_bytes
                .checked_add(retained_map_locus_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        boxing_live_bytes = boxing_live_bytes
            .checked_sub(builder_map_bytes)
            .and_then(|bytes| bytes.checked_add(retained_map_locus_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    if inputs.order_box_replaced {
        boxing_peak_bytes = boxing_peak_bytes.max(
            boxing_live_bytes
                .checked_add(retained_order_range_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        boxing_live_bytes = boxing_live_bytes
            .checked_sub(builder_order_bytes)
            .and_then(|bytes| bytes.checked_add(retained_order_range_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    if inputs.pair_index_box_replaced {
        boxing_peak_bytes = boxing_peak_bytes.max(
            boxing_live_bytes
                .checked_add(retained_canonical_pair_index_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        boxing_live_bytes = boxing_live_bytes
            .checked_sub(builder_pair_index_bytes)
            .and_then(|bytes| bytes.checked_add(retained_canonical_pair_index_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    if inputs.loader_pair_index_box_replaced {
        boxing_peak_bytes = boxing_peak_bytes.max(
            boxing_live_bytes
                .checked_add(retained_loader_pair_index_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        boxing_live_bytes = boxing_live_bytes
            .checked_sub(builder_loader_pair_index_bytes)
            .and_then(|bytes| bytes.checked_add(retained_loader_pair_index_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    if inputs.postorder_capacity != plan.postorder.len() {
        boxing_peak_bytes = boxing_peak_bytes.max(
            boxing_live_bytes
                .checked_add(retained_postorder_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        boxing_live_bytes = boxing_live_bytes
            .checked_sub(builder_postorder_bytes)
            .and_then(|bytes| bytes.checked_add(retained_postorder_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
    }
    debug_assert_eq!(
        boxing_live_bytes,
        retained_known_payload_bytes - retained_map_index_entry_payload_bytes
    );
    let transient_known_payload_bytes = common_builder_bytes
        .checked_add(boxing_peak_bytes.max(postbox_transient_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let prebox_peak = common_builder_bytes
        .checked_add(retained_map_index_entry_payload_bytes)
        .and_then(|bytes| bytes.checked_add(boxing_peak_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let postbox_peak = common_builder_bytes
        .checked_add(retained_known_payload_bytes)
        .and_then(|bytes| bytes.checked_add(postbox_transient_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let simultaneous_peak_known_payload_bytes = prebox_peak.max(postbox_peak);
    let prebox_control_inline_bytes = size_of::<ScheduleVec<ResolvedFragmentRoot>>()
        + size_of::<ScheduleTable<ResolvedFragmentRoot, usize>>()
        + size_of::<ScheduleTable<ResolvedFragmentRoot, NestedVisitState>>()
        + size_of::<ScheduleVec<FragmentCopyScheduleFrame>>()
        + size_of::<ScheduleVec<usize>>()
        + size_of::<ScheduleVec<CanonicalFragmentMapOrder>>()
        + size_of::<ScheduleVec<usize>>()
        + size_of::<ScheduleVec<FragmentStorageWord>>()
        + size_of::<ScheduleVec<usize>>()
        + size_of::<ScheduleVec<FragmentOpaquePersistentMap>>();
    let postbox_control_inline_bytes = size_of::<CanonicalFragmentMapSchedule>()
        + size_of::<ScheduleTable<ResolvedFragmentRoot, NestedVisitState>>()
        + size_of::<ScheduleVec<FragmentCopyScheduleFrame>>()
        + size_of::<ScheduleVec<usize>>()
        + size_of::<ScheduleVec<usize>>()
        + size_of::<ScheduleVec<FragmentStorageWord>>()
        + size_of::<ScheduleVec<usize>>();
    Ok(CanonicalFragmentMapScheduleReport {
        semantic_work: inputs.semantic_work,
        schedule_inline_bytes: size_of::<CanonicalFragmentMapSchedule>(),
        builder_control_inline_bytes: prebox_control_inline_bytes.max(postbox_control_inline_bytes),
        map_count: inputs.map_count,
        pair_count: inputs.pair_count,
        retained_map_locus_bytes,
        retained_order_range_bytes,
        retained_pair_index_bytes,
        retained_postorder_bytes,
        retained_map_index_entry_capacity: plan.map_indices.capacity(),
        retained_map_index_entry_payload_bytes,
        retained_known_payload_bytes,
        retained_known_allocations: u64::from(!plan.maps.is_empty())
            + u64::from(!plan.orders.is_empty())
            + u64::from(!plan.pair_indices.is_empty())
            + u64::from(!plan.loader_pair_indices.is_empty())
            + u64::from(!plan.postorder.is_empty())
            + u64::from(plan.map_indices.capacity() != 0),
        builder_map_capacity: inputs.builder_map_capacity,
        builder_order_capacity: inputs.builder_order_capacity,
        builder_pair_index_capacity: inputs.builder_pair_index_capacity,
        transient_discovery_visit_capacity: inputs.discovery_visit_capacity,
        transient_discovery_stack_capacity: inputs.discovery_stack_capacity,
        transient_postorder_capacity: inputs.postorder_capacity,
        transient_compare_task_capacity: inputs.comparison_task_capacity,
        transient_compare_seen_capacity: inputs.comparison_seen_capacity,
        transient_current_order_capacity: inputs.current_order_capacity,
        transient_map_key_capacity: inputs.current_map_key_capacity,
        transient_sort_scratch_capacity: inputs.sort_scratch_capacity,
        transient_validation_task_capacity: usize::try_from(
            inputs
                .validation_work
                .task_capacity
                .max(inputs.validation_work.equality_stack_capacity),
        )
        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
        transient_validation_digest_capacity: usize::try_from(
            inputs.validation_work.digest_capacity,
        )
        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
        transient_validation_memo_capacity: usize::try_from(inputs.validation_work.memo_capacity)
            .map_err(|_| PersistentMapRejection::CounterOverflow)?,
        transient_validation_seen_capacity: usize::try_from(
            inputs.validation_work.equality_seen_capacity,
        )
        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
        transient_known_payload_bytes,
        simultaneous_peak_known_payload_bytes,
        hash_table_bucket_bytes: None,
        allocator_header_bytes: None,
        rss_bytes: None,
    })
}

#[inline(never)]
fn prepare_unreported_canonical_fragment_map_schedule(
    owner: &impl FragmentSemanticOwner,
    roots: &[ResolvedFragmentRoot],
    validation: FragmentMapValidationPolicy,
    budget: Option<&SemanticWorkspaceBudget>,
    capture_opaque_maps: bool,
) -> Result<UnreportedCanonicalFragmentMapSchedule, PersistentMapRejection> {
    let mut planner_scratch = budget.map(SemanticWorkspaceBudget::scratch);
    let planner_budget = planner_scratch.as_ref().map(|scratch| scratch.owner);
    let mut built = build_unreported_canonical_fragment_map_schedule(
        owner,
        roots,
        planner_budget,
        capture_opaque_maps,
    )?;
    let plan = &built.plan;
    let opaque_maps = &built.opaque_maps;
    let validation_work = match validation {
        FragmentMapValidationPolicy::CompleteRoots => {
            if let Some(&root) = roots.first() {
                let source = FragmentMapSemanticSource::new(
                    owner,
                    plan,
                    opaque_maps,
                    FragmentPlanRoot::Object(root),
                )?;
                validate_fragment_semantic_roots(&source, roots, planner_budget)?
            } else {
                SemanticWork::default()
            }
        }
        FragmentMapValidationPolicy::CopyMapKeys if plan.maps.is_empty() => SemanticWork::default(),
        FragmentMapValidationPolicy::CopyMapKeys => {
            let backing = owner.fragment_backing()?;
            let mut work = SemanticWork::default();
            for map in 0..plan.maps.len() {
                let projection = backing.structural_map_projection(plan.maps[map])?;
                let pair_count = projection.pair_count();
                let mut pairs = projection.cursor()?;
                for _ in 0..pair_count {
                    let key = pairs
                        .next_pair(backing)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .0;
                    let source = FragmentMapSemanticSource::new(
                        owner,
                        plan,
                        opaque_maps,
                        FragmentPlanRoot::Word(key),
                    )?;
                    let (_, key_work) = match planner_budget {
                        Some(budget) => {
                            exact_semantic_hash_using_budget(&FixedMapKeyState, &source, budget)?
                        }
                        None => exact_semantic_hash(&FixedMapKeyState, &source)?,
                    };
                    work = work.checked_add(key_work)?;
                }
                if pairs.next_pair(backing)?.is_some() {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
            }
            work
        }
    };
    built.report.semantic_work = built.report.semantic_work.checked_add(validation_work)?;
    built.report.validation_work = validation_work;

    if let Some(scratch) = planner_scratch.as_mut() {
        let retained =
            fragment_map_schedule_report(plan, built.report)?.retained_known_payload_bytes;
        scratch.retain_known_payload_bytes(
            usize::try_from(retained).map_err(|_| PersistentMapRejection::CounterOverflow)?,
        )?;
    }
    Ok(built)
}

#[inline(never)]
fn build_unreported_canonical_fragment_map_schedule(
    owner: &impl FragmentSemanticOwner,
    roots: &[ResolvedFragmentRoot],
    budget: Option<&SemanticWorkspaceBudget>,
    capture_opaque_maps: bool,
) -> Result<UnreportedCanonicalFragmentMapSchedule, PersistentMapRejection> {
    let planner_budget = budget;
    let backing = owner.fragment_backing()?;
    let allocator = capture_allocator();
    let mut maps = ScheduleVec::new_in(allocator.clone());
    let mut map_indices = new_schedule_table(&allocator);
    let mut visit_states = new_schedule_table(&allocator);
    let mut dfs = ScheduleVec::<FragmentCopyScheduleFrame>::new_in(allocator.clone());
    let mut postorder = ScheduleVec::new_in(allocator.clone());
    let mut opaque_maps = ScheduleVec::new_in(allocator.clone());
    let mut opaque_semantic_known_payload_bytes = 0usize;
    for &root in roots {
        if visit_states.get(&root).copied() == Some(NestedVisitState::Done) {
            continue;
        }
        reserve_schedule_table_with_budget(
            &mut visit_states,
            1,
            "Fragment map discovery visits",
            planner_budget,
        )?;
        visit_states.insert(root, NestedVisitState::Visiting);
        if matches!(
            root.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) && !backing.is_private_map_allocation(root)?
        {
            if owner.is_opaque_persistent_map(root)? {
                if capture_opaque_maps {
                    reserve_schedule_vec_with_budget(
                        &mut opaque_maps,
                        1,
                        true,
                        "Fragment opaque persistent maps",
                        planner_budget,
                    )?;
                    let store = owner
                        .clone_opaque_persistent_map(root)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let semantic = PersistentSemanticForest::from_store(Arc::clone(&store))?;
                    opaque_semantic_known_payload_bytes = opaque_semantic_known_payload_bytes
                        .checked_add(semantic.retained_known_payload_bytes())
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    opaque_maps.push(FragmentOpaquePersistentMap {
                        locus: root,
                        store,
                        semantic,
                    });
                }
            } else {
                register_fragment_map(&mut maps, &mut map_indices, root, planner_budget)?;
            }
        }
        reserve_schedule_vec_with_budget(
            &mut dfs,
            1,
            false,
            "Fragment map discovery stack",
            planner_budget,
        )?;
        dfs.push(fragment_copy_schedule_frame(owner, backing, root)?);
        while let Some(frame_index) = dfs.len().checked_sub(1) {
            let frame = dfs[frame_index];
            if frame.next_field < frame.field_count {
                let word = next_fragment_copy_schedule_field(backing, &mut dfs[frame_index])?;
                dfs[frame_index].next_field += 1;
                match word.decode()? {
                    DecodedFragmentStorageWord::Local(reference) => {
                        let child = backing.resolve_reference(reference)?;
                        match visit_states.get(&child).copied() {
                            None => {
                                reserve_schedule_table_with_budget(
                                    &mut visit_states,
                                    1,
                                    "Fragment map discovery visits",
                                    planner_budget,
                                )?;
                                visit_states.insert(child, NestedVisitState::Visiting);
                                if matches!(
                                    child.shape(),
                                    FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
                                ) && !backing.is_private_map_allocation(child)?
                                {
                                    if owner.is_opaque_persistent_map(child)? {
                                        if capture_opaque_maps {
                                            reserve_schedule_vec_with_budget(
                                                &mut opaque_maps,
                                                1,
                                                true,
                                                "Fragment opaque persistent maps",
                                                planner_budget,
                                            )?;
                                            let store = owner
                                                .clone_opaque_persistent_map(child)?
                                                .ok_or(
                                                PersistentMapRejection::InvalidFragmentProjection,
                                            )?;
                                            let semantic = PersistentSemanticForest::from_store(
                                                Arc::clone(&store),
                                            )?;
                                            opaque_semantic_known_payload_bytes =
                                                opaque_semantic_known_payload_bytes
                                                    .checked_add(
                                                        semantic.retained_known_payload_bytes(),
                                                    )
                                                    .ok_or(
                                                        PersistentMapRejection::CounterOverflow,
                                                    )?;
                                            opaque_maps.push(FragmentOpaquePersistentMap {
                                                locus: child,
                                                store,
                                                semantic,
                                            });
                                        }
                                    } else {
                                        register_fragment_map(
                                            &mut maps,
                                            &mut map_indices,
                                            child,
                                            planner_budget,
                                        )?;
                                    }
                                }
                                reserve_schedule_vec_with_budget(
                                    &mut dfs,
                                    1,
                                    false,
                                    "Fragment map discovery stack",
                                    planner_budget,
                                )?;
                                dfs.push(fragment_copy_schedule_frame(owner, backing, child)?);
                            }
                            Some(NestedVisitState::Visiting) => {
                                return Err(PersistentMapRejection::CyclicFragmentGraph);
                            }
                            Some(NestedVisitState::Done) => {}
                            Some(NestedVisitState::Unseen) => unreachable!(),
                        }
                    }
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
                    | DecodedFragmentStorageWord::Nil => {}
                    DecodedFragmentStorageWord::Header(_) => {
                        return Err(PersistentMapRejection::InvalidFragmentWord);
                    }
                }
                continue;
            }
            dfs.pop();
            visit_states.insert(frame.object, NestedVisitState::Done);
            if let Some(map) = map_indices.get(&frame.object).copied() {
                reserve_schedule_vec_with_budget(
                    &mut postorder,
                    1,
                    false,
                    "Fragment map postorder",
                    planner_budget,
                )?;
                postorder.push(map);
            }
        }
    }
    let map_count = maps.len();

    let mut orders = ScheduleVec::new_in(allocator.clone());
    reserve_schedule_vec_with_budget(
        &mut orders,
        map_count,
        true,
        "Fragment map order ranges",
        planner_budget,
    )?;
    let mut pair_total = 0_usize;
    let mut maximum_pair_count = 0_usize;
    for &object in &maps {
        let pair_count = backing.structural_map_projection(object)?.pair_count();
        let field_count = pair_count
            .checked_mul(2)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        orders.push(CanonicalFragmentMapOrder {
            order_start: pair_total,
            pair_count,
            field_count,
        });
        pair_total = pair_total
            .checked_add(pair_count)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        maximum_pair_count = maximum_pair_count.max(pair_count);
    }
    let mut pair_indices = ScheduleVec::new_in(allocator.clone());
    reserve_schedule_vec_with_budget(
        &mut pair_indices,
        pair_total,
        true,
        "Fragment map pair indices",
        planner_budget,
    )?;
    pair_indices.resize(pair_total, 0);
    let mut loader_pair_indices = ScheduleVec::new_in(allocator.clone());
    reserve_schedule_vec_with_budget(
        &mut loader_pair_indices,
        pair_total,
        true,
        "Fragment loader map pair indices",
        planner_budget,
    )?;
    loader_pair_indices.resize(pair_total, 0);

    let builder_map_capacity = maps.capacity();
    let builder_order_capacity = orders.capacity();
    let builder_pair_index_capacity = pair_indices.capacity();
    let builder_loader_pair_index_capacity = loader_pair_indices.capacity();
    let postorder_capacity = postorder.capacity();
    let map_box_replaced = builder_map_capacity != maps.len();
    let order_box_replaced = builder_order_capacity != orders.len();
    let pair_index_box_replaced = builder_pair_index_capacity != pair_indices.len();
    let loader_pair_index_box_replaced =
        builder_loader_pair_index_capacity != loader_pair_indices.len();

    let mut plan = CanonicalFragmentMapSchedule {
        identity: owner.fragment_identity(),
        maps: finish_schedule_exact_box(maps, "Fragment map loci box", planner_budget)?,
        map_indices,
        orders: finish_schedule_exact_box(orders, "Fragment map order ranges box", planner_budget)?,
        pair_indices: finish_schedule_exact_box(
            pair_indices,
            "Fragment map pair indices box",
            planner_budget,
        )?,
        loader_pair_indices: finish_schedule_exact_box(
            loader_pair_indices,
            "Fragment loader map pair indices box",
            planner_budget,
        )?,
        postorder: finish_schedule_exact_box(
            postorder,
            "Fragment map postorder box",
            planner_budget,
        )?,
        route_layouts: Vec::new(),
        report: CanonicalFragmentMapScheduleReport::default(),
    };
    let mut current = ScheduleVec::new_in(allocator.clone());
    reserve_schedule_vec_with_budget(
        &mut current,
        maximum_pair_count,
        true,
        "Fragment map current order",
        planner_budget,
    )?;
    let mut scratch = ScheduleVec::new_in(allocator.clone());
    reserve_schedule_vec_with_budget(
        &mut scratch,
        maximum_pair_count,
        true,
        "Fragment map sort scratch",
        planner_budget,
    )?;
    scratch.resize(maximum_pair_count, 0);
    let mut current_keys = ScheduleVec::new_in(allocator.clone());
    reserve_schedule_vec_with_budget(
        &mut current_keys,
        maximum_pair_count,
        true,
        "Fragment map current keys",
        planner_budget,
    )?;
    let mut comparison_scratch_peak = 0_u64;
    let mut comparison_task_capacity = 0_usize;
    let mut comparison_seen_capacity = 0_usize;
    let mut semantic_work = SemanticWork::default();
    for &map in plan.postorder.iter() {
        let order = plan.orders[map];
        fill_fragment_copy_map_keys(backing, plan.maps[map], order.pair_count, &mut current_keys)?;
        current.clear();
        current.extend(0..order.pair_count);
        stable_sort_indices(
            &mut current,
            &mut scratch[..order.pair_count],
            |left, right| {
                let left = *current_keys
                    .get(left)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let right = *current_keys
                    .get(right)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let left = FragmentMapSemanticSource::new(
                    owner,
                    &plan,
                    &opaque_maps,
                    FragmentPlanRoot::Word(left),
                )?;
                let right = FragmentMapSemanticSource::new(
                    owner,
                    &plan,
                    &opaque_maps,
                    FragmentPlanRoot::Word(right),
                )?;
                let (ordering, work) =
                    exact_semantic_compare_using_budget(&left, &right, planner_budget)?;
                semantic_work = semantic_work.checked_add(work)?;
                comparison_scratch_peak =
                    comparison_scratch_peak.max(work.scratch_peak_known_payload_bytes);
                comparison_task_capacity = comparison_task_capacity
                    .max(usize::try_from(work.equality_stack_capacity).unwrap_or(usize::MAX));
                comparison_seen_capacity = comparison_seen_capacity
                    .max(usize::try_from(work.equality_seen_capacity).unwrap_or(usize::MAX));
                Ok(ordering)
            },
        )?;
        for pair in current.windows(2) {
            let left = FragmentMapSemanticSource::new(
                owner,
                &plan,
                &opaque_maps,
                FragmentPlanRoot::Word(
                    *current_keys
                        .get(pair[0])
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                ),
            )?;
            let right = FragmentMapSemanticSource::new(
                owner,
                &plan,
                &opaque_maps,
                FragmentPlanRoot::Word(
                    *current_keys
                        .get(pair[1])
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                ),
            )?;
            let (ordering, work) =
                exact_semantic_compare_using_budget(&left, &right, planner_budget)?;
            semantic_work = semantic_work.checked_add(work)?;
            comparison_scratch_peak =
                comparison_scratch_peak.max(work.scratch_peak_known_payload_bytes);
            comparison_task_capacity = comparison_task_capacity
                .max(usize::try_from(work.equality_stack_capacity).unwrap_or(usize::MAX));
            comparison_seen_capacity = comparison_seen_capacity
                .max(usize::try_from(work.equality_seen_capacity).unwrap_or(usize::MAX));
            if ordering == Ordering::Equal {
                return Err(PersistentMapRejection::DuplicateKey);
            }
        }
        plan.pair_indices[order.order_start..order.order_start + order.pair_count]
            .copy_from_slice(&current);
    }

    // The loader's root Atom/Atom shortcut is deliberately confined to each
    // Flat map's virtual key-array schedule. Every fallback comparison uses
    // ordinary exact semantics whose nested Flat children consult schedules
    // already completed by this postorder walk. HAMTs keep the canonical
    // exact-minimum schedule.
    for &map in plan.postorder.iter() {
        let order = plan.orders[map];
        let object = plan.maps[map];
        if !(owner.uses_loader_flat_map_order(object)?
            || (object.shape() == FragmentObjectShape::HamtMap
                && order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT))
        {
            let source =
                &plan.pair_indices[order.order_start..order.order_start + order.pair_count];
            plan.loader_pair_indices[order.order_start..order.order_start + order.pair_count]
                .copy_from_slice(source);
            continue;
        }
        fill_fragment_copy_map_keys(backing, object, order.pair_count, &mut current_keys)?;
        current.clear();
        current.extend(0..order.pair_count);
        stable_sort_indices(
            &mut current,
            &mut scratch[..order.pair_count],
            |left, right| {
                let left = *current_keys
                    .get(left)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let right = *current_keys
                    .get(right)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let direct = match (left.decode()?, right.decode()?) {
                    (
                        DecodedFragmentStorageWord::Atom(left),
                        DecodedFragmentStorageWord::Atom(right),
                    ) => Some(left.cmp(&right)),
                    _ => None,
                };
                let (ordering, work) = match direct {
                    Some(ordering) => (
                        ordering,
                        SemanticWork {
                            exact_comparisons: 1,
                            ..SemanticWork::default()
                        },
                    ),
                    None => {
                        let left = FragmentLoaderMapSemanticSource::new(
                            owner,
                            &plan,
                            &opaque_maps,
                            FragmentPlanRoot::Word(left),
                        )?;
                        let right = FragmentLoaderMapSemanticSource::new(
                            owner,
                            &plan,
                            &opaque_maps,
                            FragmentPlanRoot::Word(right),
                        )?;
                        exact_semantic_compare_using_budget(&left, &right, planner_budget)?
                    }
                };
                semantic_work = semantic_work.checked_add(work)?;
                comparison_scratch_peak =
                    comparison_scratch_peak.max(work.scratch_peak_known_payload_bytes);
                comparison_task_capacity = comparison_task_capacity
                    .max(usize::try_from(work.equality_stack_capacity).unwrap_or(usize::MAX));
                comparison_seen_capacity = comparison_seen_capacity
                    .max(usize::try_from(work.equality_seen_capacity).unwrap_or(usize::MAX));
                Ok(ordering)
            },
        )?;
        plan.loader_pair_indices[order.order_start..order.order_start + order.pair_count]
            .copy_from_slice(&current);
    }

    let report = FragmentMapScheduleReportInputs {
        semantic_work,
        validation_work: SemanticWork::default(),
        map_count,
        pair_count: pair_total,
        builder_map_capacity,
        builder_order_capacity,
        builder_pair_index_capacity,
        builder_loader_pair_index_capacity,
        map_box_replaced,
        order_box_replaced,
        pair_index_box_replaced,
        loader_pair_index_box_replaced,
        discovery_visit_capacity: visit_states.capacity(),
        discovery_stack_capacity: dfs.capacity(),
        opaque_map_capacity: opaque_maps.capacity(),
        opaque_semantic_known_payload_bytes,
        postorder_capacity,
        comparison_scratch_peak,
        comparison_task_capacity,
        comparison_seen_capacity,
        current_order_capacity: current.capacity(),
        current_map_key_capacity: current_keys.capacity(),
        sort_scratch_capacity: scratch.capacity(),
    };
    Ok(UnreportedCanonicalFragmentMapSchedule {
        plan,
        opaque_maps,
        report,
    })
}

fn prepare_canonical_fragment_map_schedule(
    owner: &impl FragmentSemanticOwner,
    roots: &[ResolvedFragmentRoot],
    validation: FragmentMapValidationPolicy,
) -> Result<CanonicalFragmentMapSchedule, PersistentMapRejection> {
    let unreported =
        prepare_unreported_canonical_fragment_map_schedule(owner, roots, validation, None, false)?;
    let mut plan = unreported.plan;
    plan.report = fragment_map_schedule_report(&plan, unreported.report)?;
    Ok(plan)
}

/// One checked map copy route. A large Flat source lends its actual HAMT
/// layout to the output writer; a small HAMT source lends loader-ordered
/// fields for a canonical Flat output.
pub(super) struct PreparedFragmentCopyMapRoute {
    pub(super) rows: Vec<(MapKeyHash64, FragmentStorageWord, FragmentStorageWord)>,
    pub(super) layout: Option<Arc<HamtRouteLayout>>,
}

/// One validated schedule for every map copied from the same source. The
/// postorder route layouts are consumed by hash traversal and output writers.
pub(super) struct PreparedFragmentCopyMapRoutes {
    schedule: CanonicalFragmentMapSchedule,
    opaque_maps: ScheduleVec<FragmentOpaquePersistentMap>,
}

impl PreparedFragmentCopyMapRoutes {
    pub(super) fn prepare(
        source: &FragmentHeapCopySource,
        roots: &[ResolvedFragmentRoot],
    ) -> Result<Self, PersistentMapRejection> {
        let mut built = prepare_unreported_canonical_fragment_map_schedule(
            source,
            roots,
            FragmentMapValidationPolicy::CopyMapKeys,
            None,
            true,
        )?;
        built
            .plan
            .prepare_route_layouts(source, &built.opaque_maps)?;
        Ok(Self {
            schedule: built.plan,
            opaque_maps: built.opaque_maps,
        })
    }

    pub(super) fn map_route(
        &self,
        source: &FragmentHeapCopySource,
        map: ResolvedFragmentRoot,
    ) -> Result<PreparedFragmentCopyMapRoute, PersistentMapRejection> {
        let schedule = &self.schedule;
        let map_index = schedule
            .map_index(map)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let order = schedule
            .order(map_index)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let backing = source.fragment_backing()?;
        let projection = backing.structural_map_projection(map)?;
        if projection.pair_count() != order.pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let large_flat = map.shape() == FragmentObjectShape::FlatMap
            && order.pair_count > PERSISTENT_FLAT_MAP_LIMIT;
        let small_hamt = map.shape() == FragmentObjectShape::HamtMap
            && order.pair_count <= PERSISTENT_FLAT_MAP_LIMIT;
        if !large_flat && !small_hamt {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        let route = schedule
            .route_layouts
            .get(map_index)
            .and_then(Option::as_ref);
        if large_flat && route.is_none() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }

        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(order.pair_count)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "copied structural HAMT key routes",
            })?;
        for ordinal in 0..order.pair_count {
            let physical = if large_flat {
                ordinal
            } else {
                *schedule
                    .loader_pair_indices
                    .get(order.order_start + ordinal)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            };
            let (key, value) = projection
                .pair(physical)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let hash = if let Some(route) = route {
                *route
                    .pair_hashes
                    .get(physical)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            } else {
                let semantic_source = FragmentMapSemanticSource::new(
                    source,
                    schedule,
                    &self.opaque_maps,
                    FragmentPlanRoot::Word(key),
                )?;
                exact_semantic_hash(&FixedMapKeyState, &semantic_source)?.0
            };
            pairs.push((MapKeyHash64::from_raw(hash), key, value));
        }
        if pairs.len() != order.pair_count {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        Ok(PreparedFragmentCopyMapRoute {
            rows: pairs,
            layout: route.map(|route| Arc::clone(&route.layout)),
        })
    }
}

pub(super) fn prepare_module_literal_fragment_map_schedule(
    source: &LocalFragmentBuilding,
) -> Result<CanonicalFragmentMapSchedule, PersistentMapRejection> {
    let root_count = source.module_literal_root_count();
    let mut roots = Vec::new();
    roots
        .try_reserve_exact(root_count)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "module literal map roots",
        })?;
    for index in 0..root_count {
        roots.push(
            source
                .module_literal_resolve_root(index)
                .map_err(|_| PersistentMapRejection::InvalidFragmentRoot)?,
        );
    }
    let mut schedule = prepare_canonical_fragment_map_schedule(
        source,
        &roots,
        FragmentMapValidationPolicy::CopyMapKeys,
    )?;
    drop(roots);
    schedule.prepare_route_layouts(source, &[])?;
    Ok(schedule)
}

pub(super) fn module_literal_fragment_persistent_root(
    source: &FragmentHeapCopySource,
    locus: ResolvedFragmentRoot,
) -> Result<PersistentRoot, ModuleLiteralInternalRootRejection> {
    let root = source.mint_module_literal_internal_root(locus)?;
    Ok(PersistentRoot::from_module_literal_fragment(root))
}

pub(super) fn module_literal_nested_persistent_root(
    source: &FragmentHeapCopySource,
    store: Arc<PersistentMapStore>,
) -> Result<PersistentRoot, PersistentMapRejection> {
    if !store.belongs_to_vm(source.vm()) || source.module_literal_map_lineage().is_none() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    Ok(PersistentRoot::from_nested_store_edge(
        PersistentNestedStoreEdge::from_shared(store),
    ))
}

/// Hash one borrowed persistent Fragment object through the operation's
/// prepared semantic owner. Synchronous map equality can select an internal
/// key object while retaining only its enclosing original root and plan.
pub(in crate::execution_word) fn hash_persistent_fragment_object(
    root: &PersistentRoot,
    resolved: ResolvedFragmentRoot,
) -> Result<u64, PersistentMapRejection> {
    let child = root
        .fragment_root()
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
        .select_internal_root(resolved)
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
    let selected = PersistentRoot::from_owned_semantic_fragment(child);
    PersistentSemanticWorkspace::default().hash_root(&FixedMapKeyState, &selected)
}

pub(super) fn build_module_literal_hamt_store(
    source: &FragmentHeapCopySource,
    pairs: Vec<(PersistentRoot, PersistentRoot)>,
) -> Result<Arc<PersistentMapStore>, PersistentMapRejection> {
    let lineage = source
        .module_literal_map_lineage()
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    build_immutable_literal_hamt_store(
        source.vm().clone(),
        source.fragment_identity(),
        lineage.declared_root_count(),
        pairs,
    )
}

fn literal_fragment_child_root(
    source: &SharedFragmentRoot,
    word: FragmentStorageWord,
) -> Result<PersistentRoot, PersistentMapRejection> {
    match word
        .decode()
        .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
    {
        DecodedFragmentStorageWord::Small(value) => Ok(PersistentRoot::inline(
            PortableImmediate::small(value)
                .map_err(|_| PersistentMapRejection::NonCanonicalSmallInteger)?,
        )),
        DecodedFragmentStorageWord::Atom(index) => {
            let atom = crate::atom_registry::resolve(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            Ok(PersistentRoot::inline(PortableImmediate::atom(
                atom.atom_index().atom().clone(),
            )))
        }
        DecodedFragmentStorageWord::EmptyTuple => {
            Ok(PersistentRoot::inline(PortableImmediate::empty_tuple()))
        }
        DecodedFragmentStorageWord::Nil => Ok(PersistentRoot::inline(PortableImmediate::nil())),
        DecodedFragmentStorageWord::Local(reference) => {
            let (backing, _) = source
                .projection()
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let child = backing.resolve_reference(reference)?;
            let root = source
                .select_internal_root(child)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            Ok(PersistentRoot::from_module_literal_fragment(root))
        }
        DecodedFragmentStorageWord::Header(_) => Err(PersistentMapRejection::InvalidFragmentWord),
    }
}

fn build_immutable_literal_hamt_store(
    vm: VmIdentityDomain,
    identity: UniqueFragmentIdentity,
    declared_root_count: usize,
    pairs: Vec<(PersistentRoot, PersistentRoot)>,
) -> Result<Arc<PersistentMapStore>, PersistentMapRejection> {
    PersistentMapStore::from_pair_vec(
        vm,
        pairs,
        PutPolicy::RejectDuplicate,
        PersistentMapSourceOrder::HamtDynamic,
        PersistentMapBulkCohortPolicy::ImmutableLiteralShared {
            identity,
            declared_root_count,
        },
        None,
        None,
    )
    .map(Arc::new)
    .map_err(|error| error.into_parts().0)
}

fn prepare_semantic_pair_bounds(
    selected: &[(usize, usize)],
    signatures: &[SemanticRootSignature],
    indices: &mut Vec<usize>,
    scratch: &mut [usize],
) -> Result<(usize, usize), PersistentMapRejection> {
    if indices.capacity() < selected.len() || scratch.len() < selected.len() {
        return Err(PersistentMapRejection::InvalidHamtInvariant {
            message: "bulk semantic pair-bound scratch is incomplete",
        });
    }
    indices.clear();
    let mut largest_object_count = None::<usize>;
    let mut second_largest_object_count = None::<usize>;
    for &(key_locus, _) in selected {
        let signature =
            signatures
                .get(key_locus)
                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                    message: "bulk selected signature locus is outside source",
                })?;
        indices.push(key_locus);
        match largest_object_count {
            None => largest_object_count = Some(signature.object_count),
            Some(largest) if signature.object_count >= largest => {
                second_largest_object_count = Some(largest);
                largest_object_count = Some(signature.object_count);
            }
            Some(_) => {
                second_largest_object_count = Some(
                    second_largest_object_count.map_or(signature.object_count, |second| {
                        second.max(signature.object_count)
                    }),
                );
            }
        }
    }
    if selected.len() < 2 {
        return Ok((0, 0));
    }

    // Comparisons only occur between distinct selected rows. The pair-visit
    // bound is the product of the two largest object counts at distinct row
    // ordinals. For task expansion, order rows by descending maximum arity.
    // At row i, every prior row has Aj >= Ai, so Ni * max_prior(Nj) * Ai is
    // the maximum Ni * Nj * min(Ai, Aj) against that prefix. This reuses the
    // already reserved policy-sort buffers and allocates nothing.
    stable_sort_indices(indices, &mut scratch[..selected.len()], |left, right| {
        Ok(signatures[right]
            .max_object_arity
            .cmp(&signatures[left].max_object_arity))
    })?;
    let mut maximum_task_expansion = 0_usize;
    let mut maximum_prior_object_count = None::<usize>;
    for &key_locus in indices.iter() {
        let signature = &signatures[key_locus];
        if let Some(prior_object_count) = maximum_prior_object_count {
            let expansion = signature
                .object_count
                .checked_mul(prior_object_count)
                .and_then(|product| product.checked_mul(signature.max_object_arity))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            maximum_task_expansion = maximum_task_expansion.max(expansion);
        }
        maximum_prior_object_count = Some(
            maximum_prior_object_count.map_or(signature.object_count, |prior| {
                prior.max(signature.object_count)
            }),
        );
    }
    let maximum_pair_seen = largest_object_count
        .expect("two selected rows have a largest object count")
        .checked_mul(
            second_largest_object_count
                .expect("two selected rows have a second-largest object count"),
        )
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let pair_task_bound = maximum_task_expansion
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok((maximum_pair_seen, pair_task_bound))
}

fn prepare_nested_semantic_bounds(
    selected: &[(usize, usize)],
    signatures: &[SemanticRootSignature],
) -> Result<NestedSemanticBounds, PersistentMapRejection> {
    if selected.len() < 2 {
        return Ok(NestedSemanticBounds::default());
    }
    let mut maximum = SemanticRootSignature::default();
    for &(key_locus, _) in selected {
        let signature =
            signatures
                .get(key_locus)
                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                    message: "bulk selected nested signature locus is outside source",
                })?;
        maximum.nested_store_count = maximum.nested_store_count.max(signature.nested_store_count);
        maximum.fragment_backing_count = maximum
            .fragment_backing_count
            .max(signature.fragment_backing_count);
        maximum.nested_entry_count = maximum.nested_entry_count.max(signature.nested_entry_count);
        maximum.nested_dependency_count = maximum
            .nested_dependency_count
            .max(signature.nested_dependency_count);
        maximum.max_nested_map_len = maximum.max_nested_map_len.max(signature.max_nested_map_len);
    }
    if maximum.nested_store_count == 0 && maximum.fragment_backing_count == 0 {
        return Ok(NestedSemanticBounds::default());
    }
    let fragment_owner_count = maximum
        .fragment_backing_count
        .checked_mul(2)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let store_count = maximum
        .nested_store_count
        .checked_mul(2)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let entry_count = maximum
        .nested_entry_count
        .checked_mul(2)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    let dependency_count = maximum
        .nested_dependency_count
        .checked_mul(2)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok(NestedSemanticBounds {
        fragment_owner_count,
        store_count,
        entry_count,
        dependency_count,
        max_map_len: maximum.max_nested_map_len,
    })
}

impl PartialEq<PersistentMapRejection> for PersistentMapMutationError {
    fn eq(&self, other: &PersistentMapRejection) -> bool {
        self.cause == *other
    }
}

impl PersistentMapMutationError {
    pub(super) fn from_inputs(
        cause: PersistentMapRejection,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Self {
        Self { cause, key, value }
    }

    #[cfg(test)]
    fn cause(&self) -> &PersistentMapRejection {
        &self.cause
    }

    pub(super) fn into_parts(self) -> (PersistentMapRejection, PersistentRoot, PersistentRoot) {
        (self.cause, self.key, self.value)
    }
}

/// One move-only nested Store edge.
///
/// Only this module can borrow the Store or mint semantic-operation clones. The
/// root sibling may clone the opaque edge solely for `PersistentRoot::Clone`
/// and may test VM or storage identity through the restricted predicates
/// below, but it cannot borrow the Store or its `Arc`.
pub(super) struct PersistentNestedStoreEdge(Arc<PersistentMapStore>);

/// Nonowning identity token for one nested Store in a semantic plan.
///
/// Keeping the allocation control block prevents address reuse without
/// retaining any map entry, Fragment, binary lease, or nested Store value.
/// Callers upgrade one exact ordinal only after validating the enclosing
/// source-role and publication receipt.
struct PersistentNestedStoreWeakEdge {
    store: Weak<PersistentMapStore>,
    identity: PersistentNestedStoreIdentity,
}

impl PersistentNestedStoreWeakEdge {
    fn retained_control_blocks(&self) -> usize {
        let _ = &self.store;
        1
    }

    fn matches_semantic_owner(&self, owner: &PersistentNestedStoreEdge) -> bool {
        self.identity == owner.identity()
            && std::ptr::eq(self.store.as_ptr(), Arc::as_ptr(&owner.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PersistentNestedStoreIdentity(usize);

impl PersistentNestedStoreIdentity {
    fn from_store(store: &PersistentMapStore) -> Self {
        Self((store as *const PersistentMapStore).addr())
    }
}

impl PersistentNestedStoreEdge {
    #[cfg(test)]
    fn new(store: PersistentMapStore) -> Self {
        Self(Arc::new(store))
    }

    pub(super) fn from_shared(store: Arc<PersistentMapStore>) -> Self {
        Self(store)
    }

    pub(super) fn store(&self) -> &PersistentMapStore {
        &self.0
    }

    fn clone_for_semantic_operation(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    fn downgrade_for_semantic_plan(&self) -> PersistentNestedStoreWeakEdge {
        PersistentNestedStoreWeakEdge {
            store: Arc::downgrade(&self.0),
            identity: self.identity(),
        }
    }

    fn into_unique_store(self) -> Option<PersistentMapStore> {
        Arc::into_inner(self.0)
    }

    pub(super) fn identity(&self) -> PersistentNestedStoreIdentity {
        PersistentNestedStoreIdentity::from_store(&self.0)
    }

    pub(super) fn clone_for_root(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    pub(super) fn same_store(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(super) fn into_map_pair_store(self) -> Arc<PersistentMapStore> {
        self.0
    }

    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.0.belongs_to_vm(vm)
    }
}

/// Traversal direction for one purpose-bound resident map snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapSnapshotDirection {
    Forward,
    Reverse,
}

/// Exact output role selected by one resident snapshot step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapSnapshotRole {
    Association,
    Key,
    Value,
}

/// Allocation-free physical progress through one exact retained Store.
///
/// Map-version identity is deliberately not encoded here. The resident
/// process snapshot authority retains and validates the exact map root that
/// this progress belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum PersistentMapSnapshotCheckpoint {
    Initial,
    Flat { expected_len: usize, visited: usize },
    Hamt(OtpHamtCursorCheckpoint),
    SelectedHamt(crate::otp_hamt::OtpHamtIterationEntryCheckpoint),
    Complete { expected_len: usize },
}

/// Store-selected owner edges for one resident snapshot transaction.
///
/// The Store and its traversal authority stay borrowed. Only the owner edges
/// required by the selected result role are cloned, and the destination
/// consumes them without exposing either [`PersistentRoot`] or
/// [`PersistentMapStore`].
pub(super) enum PersistentMapSnapshotImport {
    Association {
        key: PersistentMapPairRoot,
        value: PersistentMapPairRoot,
    },
    Key(PersistentMapPairRoot),
    Value(PersistentMapPairRoot),
}

/// Scalar progress from one immutable Store snapshot selection.
#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum PersistentMapSnapshotSelection {
    End {
        end: usize,
    },
    Selected {
        import: PersistentMapSnapshotImport,
        next_checkpoint: PersistentMapSnapshotCheckpoint,
        has_more: bool,
    },
}

/// Borrowed physical entry selected by one exact Store checkpoint.
///
/// Unlike [`PersistentMapSnapshotSelection`], this projection clones no
/// owner edge. The caller must separately retain and revalidate the Store
/// version that qualifies the checkpoint.
#[allow(
    dead_code,
    reason = "diagnostic evidence fields no caller reads; see the backlog entry on dreamvm-term dead evidence"
)]
pub(super) enum PersistentMapSnapshotBorrowedSelection<'store> {
    End {
        end: usize,
    },
    Selected {
        hash: MapKeyHash64,
        key: &'store PersistentRoot,
        value: &'store PersistentRoot,
        checkpoint: PersistentMapSnapshotCheckpoint,
        next_checkpoint: PersistentMapSnapshotCheckpoint,
        has_more: bool,
    },
}

fn persistent_map_snapshot_import(
    key: &PersistentRoot,
    value: &PersistentRoot,
    role: PersistentMapSnapshotRole,
) -> PersistentMapSnapshotImport {
    match role {
        PersistentMapSnapshotRole::Association => PersistentMapSnapshotImport::Association {
            key: key.clone_for_map_pair_import(),
            value: value.clone_for_map_pair_import(),
        },
        PersistentMapSnapshotRole::Key => {
            PersistentMapSnapshotImport::Key(key.clone_for_map_pair_import())
        }
        PersistentMapSnapshotRole::Value => {
            PersistentMapSnapshotImport::Value(value.clone_for_map_pair_import())
        }
    }
}

/// One private immutable HAMT over closed same-VM persistent roots.
#[cfg_attr(test, derive(Clone))]
#[doc(hidden)]
pub struct PersistentMapStore {
    vm: VmIdentityDomain,
    map: OtpHamtMap<PersistentRoot, PersistentRoot>,
    order_lineage: PersistentMapOrderLineage,
}

/// Representation-owned observable order for one immutable Store version.
///
/// Flat maps retain only physical entry ordinals selected at publication.
/// HAMTs derive current semantic BEAM-key order after enumerating the
/// immutable kernel. Neither form owns a key, root, Fragment, nested Store
/// edge, or semantic comparator.
#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
enum PersistentMapOrderLineage {
    Flat(Vec<usize>),
    HamtDynamic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapSourceOrder {
    Flat,
    HamtDynamic,
}

#[derive(Clone, Copy)]
enum PersistentMapBulkCohortPolicy {
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "constructed only by test-gated constructors")
    )]
    ExclusiveIndependent,
    ImmutableLiteralShared {
        identity: UniqueFragmentIdentity,
        declared_root_count: usize,
    },
}

pub(super) const PERSISTENT_FLAT_MAP_LIMIT: usize = 32;

impl PersistentMapOrderLineage {
    fn empty() -> Self {
        Self::Flat(Vec::new())
    }

    fn fill_indices(
        &self,
        len: usize,
        destination: &mut Vec<usize>,
    ) -> Result<(), PersistentMapRejection> {
        destination.clear();
        match self {
            Self::Flat(order) => {
                if order.len() != len {
                    return Err(PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat order lineage length differs from Store length",
                    });
                }
                destination.extend_from_slice(order);
            }
            Self::HamtDynamic => destination.extend(0..len),
        }
        Ok(())
    }

    fn is_dynamic(&self) -> bool {
        matches!(self, Self::HamtDynamic)
    }

    fn copy_for_version(&self, stage: &'static str) -> Result<Self, PersistentMapRejection> {
        match self {
            Self::Flat(order) => {
                let mut copied = Vec::new();
                #[cfg(test)]
                lineage_reserve_attempt(stage)?;
                copied
                    .try_reserve_exact(order.len())
                    .map_err(|_| PersistentMapRejection::Storage { stage })?;
                copied.extend_from_slice(order);
                Ok(Self::Flat(copied))
            }
            Self::HamtDynamic => Ok(Self::HamtDynamic),
        }
    }
}

/// Allocation-complete flat lineage transition prepared before HAMT mutation.
///
/// A nonzero slot is the address of one retained entry allocation. Zero names
/// the sole replacement or insertion entry allocated by the kernel commit.
enum PersistentMapLineageMutationPlan {
    Flat(Vec<usize>),
    HamtDynamic,
}

const _: () = {
    assert!(size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>() == 88);
    assert!(align_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>() == 8);
    assert!(size_of::<PersistentMapStore>() == 48);
    assert!(align_of::<PersistentMapStore>() == 8);
};

impl PersistentMapStore {
    pub(in crate::execution_word) fn semantic_hash_root_node(
        &self,
    ) -> Option<OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>> {
        (self.map.len() > PERSISTENT_FLAT_MAP_LIMIT)
            .then(|| self.map.hash_root_node())
            .flatten()
    }

    /// Count the copied shell of this map plus the pairs of `additional`:
    /// OTP's flat head and keys tuple up to 32 pairs, trie nodes beyond.
    pub(super) fn flat_copy_hamt_words(
        &self,
        additional: impl Iterator<Item = MapKeyHash64>,
    ) -> Result<u64, PersistentMapRejection> {
        let mut additional = additional.peekable();
        if self.map.len() <= 32 && additional.peek().is_none() {
            let pairs = u64::try_from(self.map.len()).expect("a flat map count fits");
            return Ok(pairs * 2 + if pairs == 0 { 3 } else { 4 });
        }
        let mut routes = Vec::new();
        routes
            .try_reserve_exact(self.map.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "copied map routes",
            })?;
        // Entries retain the route hash validated when this immutable Store
        // was built. Reusing it preserves the exact graph's route and avoids
        // rebuilding semantic workspaces for many roots in one Fragment.
        routes.extend(self.map.iter().map(|entry| entry.hash()));
        for route in additional {
            routes
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "copied map routes",
                })?;
            routes.push(route);
        }
        if routes.len() <= 32 {
            let pairs = u64::try_from(routes.len()).expect("a flat map count fits");
            return Ok(pairs * 2 + if pairs == 0 { 3 } else { 4 });
        }
        crate::otp_hamt::flat_copy_container_words(routes.into_iter()).map_err(map_cursor_error)
    }

    pub(super) fn physical_events(
        &self,
    ) -> crate::otp_hamt::OtpHamtPhysicalEvents<'_, PersistentRoot, PersistentRoot> {
        self.map.physical_events()
    }

    /// Create the existing dynamic HAMT authority in one VM identity domain.
    /// This grants no persistent-term publication capability.
    #[must_use]
    pub fn new_dynamic(vm: VmIdentityDomain) -> Self {
        Self::new_hamt_dynamic(vm)
    }

    /// Mint one detach-head wrapper without changing its representation order.
    #[cfg(test)]
    pub(super) fn clone_for_detach_head(&self) -> Result<Self, PersistentMapRejection> {
        let order_lineage = match &self.order_lineage {
            PersistentMapOrderLineage::HamtDynamic => PersistentMapOrderLineage::HamtDynamic,
            PersistentMapOrderLineage::Flat(order) => {
                let mut copied = Vec::new();
                copied.try_reserve_exact(order.len()).map_err(|_| {
                    PersistentMapRejection::Storage {
                        stage: "detached map head order",
                    }
                })?;
                copied.extend_from_slice(order);
                PersistentMapOrderLineage::Flat(copied)
            }
        };
        Ok(Self {
            vm: self.vm.clone(),
            map: self.map.clone(),
            order_lineage,
        })
    }

    pub(super) fn persistent_term_clone_version(&self) -> Self {
        debug_assert!(matches!(
            self.order_lineage,
            PersistentMapOrderLineage::HamtDynamic
        ));
        Self {
            vm: self.vm.clone(),
            map: self.map.clone(),
            order_lineage: PersistentMapOrderLineage::HamtDynamic,
        }
    }

    /// Borrow an exact key. Outer `None` means preparation was refused;
    /// `Some(None)` means the key is absent.
    pub fn lookup_root(&self, key: &PersistentRoot) -> Option<Option<PersistentRoot>> {
        self.lookup_root_checked(key).ok()
    }

    /// Snapshot an atom-only Store without cloning arbitrary term owners.
    ///
    /// `Ok(None)` means a key or value is not an inline atom. The returned
    /// atoms are independent of later Store mutations.
    ///
    /// # Errors
    ///
    /// Returns allocation refusal before returning a partial snapshot.
    pub fn atom_pairs_snapshot(
        &self,
    ) -> Result<Option<Vec<(Atom, Atom)>>, std::collections::TryReserveError> {
        let mut pairs = Vec::new();
        pairs.try_reserve_exact(self.map.len())?;
        for entry in self.map.iter() {
            let Some(key) = entry.key().as_inline().and_then(PortableImmediate::as_atom) else {
                return Ok(None);
            };
            let Some(value) = entry
                .value()
                .as_inline()
                .and_then(PortableImmediate::as_atom)
            else {
                return Ok(None);
            };
            pairs.push((key.clone(), value.clone()));
        }
        Ok(Some(pairs))
    }

    /// Prepare an independently owned point insertion before publication.
    /// Refusal returns both candidate roles unchanged.
    ///
    /// # Errors
    ///
    /// Returns the original candidate pair if point admission or preparation
    /// fails, without publishing a replacement.
    ///
    /// # Panics
    ///
    /// Panics if the Store rejects its own identity domain, an implementation
    /// invariant.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains both original candidate owners"
    )]
    pub fn prepare_independent_put(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, (PersistentRoot, PersistentRoot)> {
        self.scope(&self.vm)
            .expect("a Store accepts its own identity domain")
            .put(key, value)
            .map_err(|failure| {
                let (_, key, value) = failure.into_parts();
                (key, value)
            })
    }

    pub(super) fn lookup_root_checked(
        &self,
        key: &PersistentRoot,
    ) -> Result<Option<PersistentRoot>, PersistentMapRejection> {
        let scope = self.scope(&self.vm)?;
        if !key.belongs_to_vm(scope.vm) {
            return Err(PersistentMapRejection::ForeignRoot);
        }
        let mut workspace = PersistentSemanticWorkspace::default();
        let hash = workspace.hash_root(&FixedMapKeyState, key)?;
        let lookup = scope
            .store
            .map
            .get_ref(
                MapKeyHash64::from_raw(hash),
                key,
                &PersistentSemantics,
                &mut workspace,
            )
            .map_err(map_hamt_error)?;
        Ok(lookup.entry.map(|entry| entry.value().clone()))
    }

    pub(super) fn persistent_term_value_equals(
        &self,
        key: &PersistentRoot,
        value: &PersistentRoot,
    ) -> Result<Option<bool>, PersistentMapRejection> {
        if !key.belongs_to_vm(&self.vm) || !value.belongs_to_vm(&self.vm) {
            return Err(PersistentMapRejection::ForeignRoot);
        }
        let mut workspace = PersistentSemanticWorkspace::default();
        let hash = workspace.hash_root(&FixedMapKeyState, key)?;
        let lookup = self
            .map
            .get_ref(
                MapKeyHash64::from_raw(hash),
                key,
                &PersistentSemantics,
                &mut workspace,
            )
            .map_err(map_hamt_error)?;
        lookup
            .entry
            .map(|entry| {
                workspace
                    .compare_roots(entry.value(), value)
                    .map(|ordering| ordering == Ordering::Equal)
            })
            .transpose()
    }

    pub(super) fn persistent_term_cohort_value_equals(
        &self,
        key: &PersistentRoot,
        value: &PersistentRoot,
        publication: &crate::FragmentVmDomain,
    ) -> Result<Option<bool>, PersistentMapRejection> {
        persistent_term_cohort_policy(key, value, publication)?;
        self.persistent_term_value_equals(key, value)
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains both unchanged candidate owners without allocation"
    )]
    #[cfg(test)]
    pub(super) fn put_independent(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<(Self, bool), PersistentMapMutationError> {
        self.scope(&self.vm)
            .expect("a Store accepts its own VM domain")
            .put(key, value)
            .map(|mutation| {
                let changed = mutation.report.inserted || mutation.report.replaced;
                (mutation.store, changed)
            })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains both unchanged candidate owners without allocation"
    )]
    pub(super) fn persistent_term_put_with_release(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
        publication: &crate::FragmentVmDomain,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        self.scope(&self.vm)
            .expect("a Store accepts its own VM domain")
            .put_with_policy(
                key,
                value,
                PutPolicy::LastWins,
                PersistentMapPointOwnership::PersistentTermIndependent { publication },
            )
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the unchanged cohort candidate owners without allocation"
    )]
    pub(super) fn persistent_term_put_cohort(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
        publication: &crate::FragmentVmDomain,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        let ownership = match persistent_term_cohort_policy(&key, &value, publication) {
            Ok(ownership) => ownership,
            Err(cause) => return Err(PersistentMapMutationError { cause, key, value }),
        };
        self.scope(&self.vm)
            .expect("a Store accepts its own VM domain")
            .put_with_policy(key, value, PutPolicy::LastWins, ownership)
    }

    pub(super) fn persistent_term_remove(
        &self,
        key: &PersistentRoot,
    ) -> Result<
        (
            Self,
            bool,
            Option<super::persistent_term_store::ResidentPersistentTermRelease>,
        ),
        PersistentMapRejection,
    > {
        self.scope(&self.vm)?.remove(key).map(|mutation| {
            let removed = mutation.report.removed;
            let release = mutation
                .removed
                .and_then(super::persistent_term_store::ResidentPersistentTermRelease::from_entry);
            (mutation.store, removed, release)
        })
    }

    pub(super) fn persistent_term_all_releases(
        &self,
    ) -> Result<
        Vec<super::persistent_term_store::ResidentPersistentTermRelease>,
        PersistentMapRejection,
    > {
        let mut releases = Vec::new();
        releases
            .try_reserve_exact(self.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent-term bulk release sources",
            })?;
        for entry in self.map.iter() {
            if let Some(release) =
                super::persistent_term_store::ResidentPersistentTermRelease::from_roots(
                    entry.key(),
                    entry.value(),
                )
            {
                releases.push(release);
            }
        }
        Ok(releases)
    }

    pub(super) fn persistent_term_memory_bytes(&self) -> Result<u64, PersistentMapRejection> {
        let report = self.observe()?;
        let store_bytes = usize_u64(
            report
                .store_count
                .checked_mul(size_of::<PersistentMapStore>())
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        )?;
        let entry_bytes = usize_u64(
            report
                .entry_allocations
                .checked_mul(size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>())
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        )?;
        store_bytes
            .checked_add(entry_bytes)
            .and_then(|bytes| bytes.checked_add(usize_u64(report.node_inline_bytes).ok()?))
            .and_then(|bytes| bytes.checked_add(usize_u64(report.child_slice_bytes).ok()?))
            .and_then(|bytes| bytes.checked_add(usize_u64(report.collision_slice_bytes).ok()?))
            .and_then(|bytes| bytes.checked_add(report.order_lineage_known_payload_bytes))
            .and_then(|bytes| bytes.checked_add(report.fragment_requested_bytes))
            .and_then(|bytes| bytes.checked_add(report.table_value_source_requested_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)
    }

    /// Borrow the selected immutable routing authority under its current owner.
    pub(super) fn iteration_routing_map(&self) -> &OtpHamtMap<PersistentRoot, PersistentRoot> {
        &self.map
    }

    /// Project a selected physical seat without advancing a sequential cursor.
    /// The retained caller version qualifies this coordinate. In particular,
    /// its private visit field is not an ordinal or a work receipt.
    pub(super) fn iteration_selected_entry(
        &self,
        checkpoint: crate::otp_hamt::OtpHamtIterationEntryCheckpoint,
    ) -> Result<PersistentMapSnapshotBorrowedSelection<'_>, PersistentMapRejection> {
        let entry = self
            .map
            .entry_from_checkpoint(checkpoint)
            .map_err(map_snapshot_resume_error)?;
        Ok(PersistentMapSnapshotBorrowedSelection::Selected {
            hash: entry.hash(),
            key: entry.key(),
            value: entry.value(),
            checkpoint: PersistentMapSnapshotCheckpoint::SelectedHamt(checkpoint),
            next_checkpoint: PersistentMapSnapshotCheckpoint::Complete {
                expected_len: self.len(),
            },
            has_more: false,
        })
    }

    /// Reborrow one exact physical entry without cloning either root owner.
    pub(super) fn representation_snapshot_borrowed_entry(
        &self,
        checkpoint: PersistentMapSnapshotCheckpoint,
        direction: PersistentMapSnapshotDirection,
    ) -> Result<PersistentMapSnapshotBorrowedSelection<'_>, PersistentMapRejection> {
        if let PersistentMapSnapshotCheckpoint::SelectedHamt(selected) = checkpoint {
            return self.iteration_selected_entry(selected);
        }
        let end = self.len();
        match &self.order_lineage {
            PersistentMapOrderLineage::Flat(order) => {
                if order.len() != end || end > PERSISTENT_FLAT_MAP_LIMIT {
                    return Err(PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat snapshot lineage differs from the Store",
                    });
                }
                let visited = match checkpoint {
                    PersistentMapSnapshotCheckpoint::Initial => 0,
                    PersistentMapSnapshotCheckpoint::Flat {
                        expected_len,
                        visited,
                    } if expected_len == end => visited,
                    PersistentMapSnapshotCheckpoint::Complete { expected_len }
                        if expected_len == end =>
                    {
                        return Ok(PersistentMapSnapshotBorrowedSelection::End { end });
                    }
                    PersistentMapSnapshotCheckpoint::Flat { .. }
                    | PersistentMapSnapshotCheckpoint::Complete { .. }
                    | PersistentMapSnapshotCheckpoint::Hamt(_)
                    | PersistentMapSnapshotCheckpoint::SelectedHamt(_) => {
                        return Err(PersistentMapRejection::InvalidHamtInvariant {
                            message: "flat snapshot checkpoint does not match the Store",
                        });
                    }
                };
                if visited >= end {
                    return if visited == end {
                        Ok(PersistentMapSnapshotBorrowedSelection::End { end })
                    } else {
                        Err(PersistentMapRejection::InvalidHamtInvariant {
                            message: "flat snapshot checkpoint exceeds the Store",
                        })
                    };
                }
                let lineage_ordinal = match direction {
                    PersistentMapSnapshotDirection::Forward => visited,
                    PersistentMapSnapshotDirection::Reverse => end - visited - 1,
                };
                let physical_ordinal = *order.get(lineage_ordinal).ok_or(
                    PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat snapshot lineage ordinal is absent",
                    },
                )?;
                let entry = self.map.iter().nth(physical_ordinal).ok_or(
                    PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat snapshot physical ordinal is absent",
                    },
                )?;
                let next_visited = visited
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let has_more = next_visited < end;
                let next_checkpoint = if has_more {
                    PersistentMapSnapshotCheckpoint::Flat {
                        expected_len: end,
                        visited: next_visited,
                    }
                } else {
                    PersistentMapSnapshotCheckpoint::Complete { expected_len: end }
                };
                Ok(PersistentMapSnapshotBorrowedSelection::Selected {
                    hash: entry.hash(),
                    key: entry.key(),
                    value: entry.value(),
                    checkpoint: PersistentMapSnapshotCheckpoint::Flat {
                        expected_len: end,
                        visited,
                    },
                    next_checkpoint,
                    has_more,
                })
            }
            PersistentMapOrderLineage::HamtDynamic => {
                self.physical_hamt_snapshot_borrowed_entry(checkpoint, direction)
            }
        }
    }

    /// Borrow the actual HAMT kernel independently of a retained flat lineage.
    /// Only physical consumers may capture or rejoin these checkpoints.
    pub(super) fn physical_hamt_snapshot_borrowed_entry(
        &self,
        checkpoint: PersistentMapSnapshotCheckpoint,
        direction: PersistentMapSnapshotDirection,
    ) -> Result<PersistentMapSnapshotBorrowedSelection<'_>, PersistentMapRejection> {
        let end = self.len();

        enum Cursor<K, V> {
            Initial(OtpHamtCursor<K, V>),
            Resumed(crate::otp_hamt::OtpHamtResumedCursor<K, V>),
        }
        impl<K, V> Cursor<K, V> {
            fn current(&self) -> Option<&OtpHamtEntry<K, V>> {
                match self {
                    Self::Initial(cursor) => cursor.current(),
                    Self::Resumed(cursor) => cursor.current(),
                }
            }

            fn advance(&mut self) -> Result<bool, PersistentMapRejection> {
                match self {
                    Self::Initial(cursor) => cursor.advance().map_err(map_cursor_error),
                    Self::Resumed(cursor) => cursor.advance().map_err(map_snapshot_resume_error),
                }
            }

            fn checkpoint(&self) -> Option<OtpHamtCursorCheckpoint> {
                match self {
                    Self::Initial(cursor) => cursor.checkpoint(),
                    Self::Resumed(cursor) => cursor.checkpoint(),
                }
            }
        }

        let mut cursor = match checkpoint {
            PersistentMapSnapshotCheckpoint::Initial => Cursor::Initial(
                match direction {
                    PersistentMapSnapshotDirection::Forward => self.map.cursor(),
                    PersistentMapSnapshotDirection::Reverse => self.map.cursor_rev(),
                }
                .map_err(map_cursor_error)?,
            ),
            PersistentMapSnapshotCheckpoint::Hamt(checkpoint) => Cursor::Resumed(
                self.map
                    .cursor_from_checkpoint(checkpoint)
                    .map_err(map_snapshot_resume_error)?,
            ),
            PersistentMapSnapshotCheckpoint::Complete { expected_len } if expected_len == end => {
                return Ok(PersistentMapSnapshotBorrowedSelection::End { end });
            }
            PersistentMapSnapshotCheckpoint::Flat { .. }
            | PersistentMapSnapshotCheckpoint::SelectedHamt(_)
            | PersistentMapSnapshotCheckpoint::Complete { .. } => {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "HAMT snapshot checkpoint does not match the Store",
                });
            }
        };
        if cursor.current().is_none() {
            return if end == 0 && matches!(checkpoint, PersistentMapSnapshotCheckpoint::Initial) {
                Ok(PersistentMapSnapshotBorrowedSelection::End { end })
            } else {
                Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "HAMT snapshot checkpoint has no current entry",
                })
            };
        }
        let current = cursor
            .checkpoint()
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "HAMT snapshot current entry has no checkpoint",
            })?;
        let has_more = cursor.advance()?;
        let next_checkpoint = if has_more {
            PersistentMapSnapshotCheckpoint::Hamt(cursor.checkpoint().ok_or(
                PersistentMapRejection::InvalidHamtInvariant {
                    message: "advanced HAMT snapshot has no checkpoint",
                },
            )?)
        } else {
            PersistentMapSnapshotCheckpoint::Complete { expected_len: end }
        };
        let entry = self
            .map
            .entry_from_checkpoint(current)
            .map_err(map_snapshot_resume_error)?;
        Ok(PersistentMapSnapshotBorrowedSelection::Selected {
            hash: entry.hash(),
            key: entry.key(),
            value: entry.value(),
            checkpoint: PersistentMapSnapshotCheckpoint::Hamt(current),
            next_checkpoint,
            has_more,
        })
    }

    pub(super) fn borrowed_entries(
        &self,
    ) -> crate::otp_hamt::OtpHamtIter<'_, PersistentRoot, PersistentRoot> {
        self.map.iter()
    }

    pub(super) fn borrowed_candidates(
        &self,
        hash: MapKeyHash64,
    ) -> Result<
        crate::otp_hamt::OtpHamtBorrowedCandidates<'_, PersistentRoot, PersistentRoot>,
        PersistentMapRejection,
    > {
        self.map
            .borrowed_candidates(hash)
            .map_err(map_infallible_otp_hamt_error)
    }

    pub(super) fn prepare_map_update_query_route(
        &self,
        hash: MapKeyHash64,
    ) -> Result<PersistentMapUpdateQueryRoute, PersistentMapRejection> {
        self.map
            .prepare_query_route(hash)
            .map(|route| PersistentMapUpdateQueryRoute {
                route,
                vm: self.vm.clone(),
                hamt_dynamic: matches!(self.order_lineage, PersistentMapOrderLineage::HamtDynamic),
            })
            .map_err(map_infallible_otp_hamt_error)
    }

    #[cfg(test)]
    pub(super) fn map_update_hash_for_test(
        &self,
        root: &PersistentRoot,
    ) -> Result<u64, PersistentMapRejection> {
        PersistentSemanticWorkspace::default().hash_root(&FixedMapKeyState, root)
    }

    fn new_with_source(vm: VmIdentityDomain, source: PersistentMapSourceOrder) -> Self {
        Self {
            vm,
            map: OtpHamtMap::new(),
            order_lineage: match source {
                PersistentMapSourceOrder::Flat => PersistentMapOrderLineage::empty(),
                PersistentMapSourceOrder::HamtDynamic => PersistentMapOrderLineage::HamtDynamic,
            },
        }
    }

    pub(super) fn new_hamt_dynamic(vm: VmIdentityDomain) -> Self {
        Self::new_with_source(vm, PersistentMapSourceOrder::HamtDynamic)
    }

    #[cfg(test)]
    fn into_nested_root(
        self,
        vm: &VmIdentityDomain,
    ) -> Result<PersistentRoot, PersistentMapNestedRootError> {
        if !self.belongs_to_vm(vm) {
            return Err(PersistentMapNestedRootError { store: self });
        }
        Ok(PersistentRoot::from_nested_store_edge(
            PersistentNestedStoreEdge::new(self),
        ))
    }

    #[cfg(test)]
    pub(super) fn from_hamt_pairs_last_wins(
        vm: VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
    ) -> Result<Self, PersistentMapBulkError> {
        Self::from_pair_vec(
            vm,
            pairs,
            PutPolicy::LastWins,
            PersistentMapSourceOrder::HamtDynamic,
            PersistentMapBulkCohortPolicy::ExclusiveIndependent,
            None,
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn from_flat_pairs_last_wins(
        vm: VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
    ) -> Result<Self, PersistentMapBulkError> {
        Self::from_pair_vec(
            vm,
            pairs,
            PutPolicy::LastWins,
            PersistentMapSourceOrder::Flat,
            PersistentMapBulkCohortPolicy::ExclusiveIndependent,
            None,
            None,
        )
    }

    #[cfg(test)]
    fn from_hamt_pairs_reject_duplicates(
        vm: VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
    ) -> Result<Self, PersistentMapBulkError> {
        Self::from_pair_vec(
            vm,
            pairs,
            PutPolicy::RejectDuplicate,
            PersistentMapSourceOrder::HamtDynamic,
            PersistentMapBulkCohortPolicy::ExclusiveIndependent,
            None,
            None,
        )
    }

    fn from_pair_vec(
        vm: VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
        policy: PutPolicy,
        source_order: PersistentMapSourceOrder,
        cohort_policy: PersistentMapBulkCohortPolicy,
        kernel_reserve_fault: Option<usize>,
        semantic_workspace_limit: Option<usize>,
    ) -> Result<Self, PersistentMapBulkError> {
        if pairs.is_empty() {
            return Ok(Self::new_with_source(vm, source_order));
        }
        let mut workspace = PersistentSemanticWorkspace::default();
        workspace.begin_bulk_operation();
        let prepare = (|| {
            let mut identities = HashSet::<
                super::UniqueFragmentIdentity,
                BuildHasherDefault<MapKeyHasher64>,
            >::with_hasher(BuildHasherDefault::default());
            if matches!(
                cohort_policy,
                PersistentMapBulkCohortPolicy::ExclusiveIndependent
            ) {
                let Some(identity_capacity) = pairs.len().checked_mul(2) else {
                    return Err(PersistentMapRejection::CounterOverflow);
                };
                identities.try_reserve(identity_capacity).map_err(|_| {
                    PersistentMapRejection::Storage {
                        stage: "persistent bulk Fragment identity census",
                    }
                })?;
            }
            let mut shared_fragment_root_count = 0_usize;
            for (key, value) in &pairs {
                if !key.belongs_to_vm(&vm) || !value.belongs_to_vm(&vm) {
                    return Err(PersistentMapRejection::ForeignRoot);
                }
                for root in [key, value] {
                    if let Some(identity) = root.fragment_storage_identity() {
                        match cohort_policy {
                            PersistentMapBulkCohortPolicy::ExclusiveIndependent => {
                                if !identities.insert(identity) {
                                    return Err(PersistentMapRejection::AliasedIndependentCohorts);
                                }
                            }
                            PersistentMapBulkCohortPolicy::ImmutableLiteralShared {
                                identity: expected,
                                declared_root_count,
                            } => {
                                if declared_root_count == 0 || identity != expected {
                                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                                }
                                shared_fragment_root_count = shared_fragment_root_count
                                    .checked_add(1)
                                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                            }
                        }
                    }
                }
            }
            if shared_fragment_root_count != 0 {
                let mut shared_fragment_roots = Vec::new();
                PersistentSemanticWorkspace::reserve_vec(
                    &mut shared_fragment_roots,
                    shared_fragment_root_count,
                    true,
                    "immutable literal bulk Fragment roots",
                    None,
                )?;
                shared_fragment_roots.extend(
                    pairs
                        .iter()
                        .flat_map(|(key, value)| [key, value])
                        .filter(|root| root.fragment_storage_identity().is_some()),
                );
                // Hashing one key at a time shares a backing-identity cache.
                // Prepare only the qualified Fragment operands before the
                // first hash; immediate and nested Store roots need no slot.
                workspace.complete_literal_roots = true;
                workspace.prepare_nested_maps(&shared_fragment_roots, None)?;
                workspace.finish_nested_operation()?;
            }
            let mut key_hashes = Vec::new();
            key_hashes.try_reserve_exact(pairs.len()).map_err(|_| {
                PersistentMapRejection::Storage {
                    stage: "persistent bulk semantic hashes",
                }
            })?;
            let mut key_signatures = Vec::new();
            key_signatures.try_reserve_exact(pairs.len()).map_err(|_| {
                PersistentMapRejection::Storage {
                    stage: "persistent bulk semantic signatures",
                }
            })?;
            for (key, value) in &pairs {
                if matches!(
                    cohort_policy,
                    PersistentMapBulkCohortPolicy::ExclusiveIndependent
                ) {
                    ensure_vm_and_exclusive(&vm, key)?;
                    ensure_vm_and_exclusive(&vm, value)?;
                }
                let (hash, signature) =
                    workspace.hash_root_with_signature(&FixedMapKeyState, key)?;
                key_hashes.push(hash);
                key_signatures.push(signature);
                workspace.hash_root_bulk_preparation(&FixedMapKeyState, value)?;
            }

            let mut strict = Vec::<usize>::new();
            strict
                .try_reserve_exact(pairs.len())
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent bulk strict indices",
                })?;
            strict.extend(0..pairs.len());
            let mut scratch = Vec::<usize>::new();
            scratch.try_reserve_exact(pairs.len()).map_err(|_| {
                PersistentMapRejection::Storage {
                    stage: "persistent bulk sort scratch",
                }
            })?;
            scratch.resize(pairs.len(), 0);
            stable_sort_indices(&mut strict, &mut scratch, |left, right| {
                workspace.compare_roots(&pairs[left].0, &pairs[right].0)
            })?;
            let mut selected = Vec::<(usize, usize)>::new();
            selected.try_reserve_exact(pairs.len()).map_err(|_| {
                PersistentMapRejection::Storage {
                    stage: "persistent bulk selected rows",
                }
            })?;
            let mut cursor = 0;
            while cursor < strict.len() {
                let first_sorted = cursor;
                cursor += 1;
                while cursor < strict.len()
                    && workspace
                        .compare_roots(&pairs[strict[first_sorted]].0, &pairs[strict[cursor]].0)?
                        == Ordering::Equal
                {
                    cursor += 1;
                }
                if policy == PutPolicy::RejectDuplicate && cursor - first_sorted != 1 {
                    return Err(PersistentMapRejection::DuplicateKey);
                }
                let cohort = &strict[first_sorted..cursor];
                let first = *cohort.iter().min().expect("nonempty strict-key cohort");
                let last = *cohort.iter().max().expect("nonempty strict-key cohort");
                let selected_key = match policy {
                    PutPolicy::LastWins => last,
                    PutPolicy::RejectDuplicate | PutPolicy::UpdateExisting => first,
                };
                selected.push((selected_key, last));
            }

            let semantic_pair_bounds = prepare_semantic_pair_bounds(
                &selected,
                &key_signatures,
                &mut strict,
                &mut scratch,
            )?;
            let nested_semantic_bounds =
                prepare_nested_semantic_bounds(&selected, &key_signatures)?;
            workspace.prune_fragment_schedules_to_selected(&selected, &key_signatures)?;
            Ok((
                selected,
                key_hashes,
                semantic_pair_bounds,
                nested_semantic_bounds,
                scratch,
            ))
        })();
        let (selected, key_hashes, semantic_pair_bounds, nested_semantic_bounds, mut scratch) =
            match prepare {
                Ok(prepared) => prepared,
                Err(cause) => return Err(PersistentMapBulkError { cause, pairs }),
            };
        let route_indices = (|| {
            let mut route_indices = Vec::new();
            route_indices
                .try_reserve_exact(selected.len())
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent bulk route indices",
                })?;
            route_indices.extend(0..selected.len());
            stable_sort_indices(
                &mut route_indices,
                &mut scratch[..selected.len()],
                |left, right| {
                    let left_hash = key_hashes[selected[left].0];
                    let right_hash = key_hashes[selected[right].0];
                    let hash_order = left_hash.cmp(&right_hash);
                    if hash_order == Ordering::Equal {
                        workspace
                            .compare_roots(&pairs[selected[left].0].0, &pairs[selected[right].0].0)
                    } else {
                        Ok(hash_order)
                    }
                },
            )?;
            Ok::<_, PersistentMapRejection>(route_indices)
        })();
        let route_indices = match route_indices {
            Ok(route_indices) => route_indices,
            Err(cause) => return Err(PersistentMapBulkError { cause, pairs }),
        };
        let mut lineage_entries = Vec::new();
        let retain_flat_order = source_order == PersistentMapSourceOrder::Flat
            && selected.len() <= PERSISTENT_FLAT_MAP_LIMIT;
        #[cfg(test)]
        if retain_flat_order
            && let Err(cause) =
                lineage_reserve_attempt("persistent bulk order-lineage entry references")
        {
            return Err(PersistentMapBulkError { cause, pairs });
        }
        if retain_flat_order && lineage_entries.try_reserve_exact(selected.len()).is_err() {
            return Err(PersistentMapBulkError {
                cause: PersistentMapRejection::Storage {
                    stage: "persistent bulk order-lineage entry references",
                },
                pairs,
            });
        }
        let mut lineage_order = Vec::new();
        #[cfg(test)]
        if retain_flat_order
            && let Err(cause) = lineage_reserve_attempt("persistent bulk order-lineage ordinals")
        {
            return Err(PersistentMapBulkError { cause, pairs });
        }
        if retain_flat_order && lineage_order.try_reserve_exact(selected.len()).is_err() {
            return Err(PersistentMapBulkError {
                cause: PersistentMapRejection::Storage {
                    stage: "persistent bulk order-lineage ordinals",
                },
                pairs,
            });
        }
        if let Err(cause) = workspace.finish_bulk_preparation(
            semantic_pair_bounds.0,
            semantic_pair_bounds.1,
            nested_semantic_bounds,
            semantic_workspace_limit.unwrap_or(MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES),
        ) {
            return Err(PersistentMapBulkError { cause, pairs });
        }
        let candidates = (|| {
            let mut candidates = SourceBackedRows::new(&pairs, selected.len())?;
            for order_index in route_indices {
                let (first_index, selected_index) = selected[order_index];
                candidates.plan(first_index, selected_index)?;
            }
            Ok::<_, PersistentMapRejection>(candidates)
        })();
        let candidates = match candidates {
            Ok(candidates) => candidates,
            Err(cause) => return Err(PersistentMapBulkError { cause, pairs }),
        };
        let SourceBackedRowParts { rows, loci } = candidates.commit(&key_hashes).into_parts();
        let build = {
            #[cfg(test)]
            {
                match kernel_reserve_fault {
                    Some(ordinal) => OtpHamtMap::build_preplanned_with_reserve_fault(
                        rows,
                        &PersistentSemantics,
                        &mut workspace,
                        ordinal,
                    ),
                    None => {
                        OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace)
                    }
                }
            }
            #[cfg(not(test))]
            {
                let _ = kernel_reserve_fault;
                OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace)
            }
        };
        let map = match build {
            Ok(map) => map,
            Err(error) => {
                let (cause, rows) = error.into_parts();
                let retire = SourceBackedRows::retire_returned(&pairs, rows, loci);
                let cause = retire.err().unwrap_or_else(|| map_hamt_error(cause));
                return Err(PersistentMapBulkError { cause, pairs });
            }
        };
        let order_lineage = if retain_flat_order {
            lineage_entries.extend(map.iter());
            for (first, _) in &selected {
                let mut matches = lineage_entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry.key().same_storage(&pairs[*first].0));
                let physical = matches
                    .next()
                    .map(|(index, _)| index)
                    .expect("selected flat source retains one physical entry");
                assert!(
                    matches.next().is_none(),
                    "selected flat source cannot name two physical entries"
                );
                lineage_order.push(physical);
            }
            PersistentMapOrderLineage::Flat(lineage_order)
        } else {
            PersistentMapOrderLineage::HamtDynamic
        };
        drop(loci);
        workspace.finish_bulk_operation();
        drop(pairs);
        Ok(Self {
            vm,
            map,
            order_lineage,
        })
    }

    #[cfg(test)]
    fn from_pairs_with_kernel_reserve_fault(
        vm: VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
        reserve_ordinal: usize,
    ) -> Result<Self, PersistentMapBulkError> {
        Self::from_pair_vec(
            vm,
            pairs,
            PutPolicy::LastWins,
            PersistentMapSourceOrder::HamtDynamic,
            PersistentMapBulkCohortPolicy::ExclusiveIndependent,
            Some(reserve_ordinal),
            None,
        )
    }

    #[cfg(test)]
    fn from_pairs_with_semantic_workspace_limit(
        vm: VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
        limit_bytes: usize,
    ) -> Result<Self, PersistentMapBulkError> {
        Self::from_pair_vec(
            vm,
            pairs,
            PutPolicy::LastWins,
            PersistentMapSourceOrder::HamtDynamic,
            PersistentMapBulkCohortPolicy::ExclusiveIndependent,
            None,
            Some(limit_bytes),
        )
    }

    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    pub(super) fn materialize_portable_pairs(
        &self,
    ) -> Result<Vec<(PersistentMapPairRoot, PersistentMapPairRoot)>, PersistentMapRejection> {
        let (materialization, _) = self.scope(&self.vm)?.materialize_beam_key_order()?;
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(materialization.rows.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "owned-term portable map rows",
            })?;
        for (key, value) in materialization.rows {
            pairs.push((key.into_map_pair_root(), value.into_map_pair_root()));
        }
        Ok(pairs)
    }

    /// Select existing routes and ordered children for one resident copy.
    /// The Store remains borrowed until all ordering and output storage succeeds.
    pub(super) fn materialize_resident_copy_rows(
        &self,
    ) -> Result<
        Vec<(MapKeyHash64, PersistentMapPairRoot, PersistentMapPairRoot)>,
        PersistentMapRejection,
    > {
        let mut borrowed = PersistentMapBorrowedOrder::new(
            self,
            PersistentBorrowedOrderReserve::Materialization {
                entry_ordinal: 0,
                order_ordinal: 1,
            },
            "resident map copy entry references",
            "resident map copy order",
        )?;
        let mut scratch = Vec::new();
        if borrowed.dynamic {
            scratch
                .try_reserve_exact(self.len())
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "resident map copy sort scratch",
                })?;
            scratch.resize(self.len(), 0);
        }
        borrowed.sort(&mut scratch, &mut PersistentSemanticWorkspace::default())?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(self.len())
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "resident map copy rows",
            })?;
        for ordinal in borrowed.order.iter().copied() {
            let entry = borrowed
                .entries
                .get(ordinal)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            rows.push((
                entry.hash(),
                entry.key().clone().into_map_pair_root(),
                entry.value().clone().into_map_pair_root(),
            ));
        }
        Ok(rows)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn scope<'store, 'vm>(
        &'store self,
        vm: &'vm VmIdentityDomain,
    ) -> Result<PersistentMapScope<'store, 'vm>, PersistentMapRejection> {
        if !self.belongs_to_vm(vm) {
            return Err(PersistentMapRejection::ForeignStoreScope);
        }
        Ok(PersistentMapScope { store: self, vm })
    }

    #[cfg(test)]
    fn cursor(&self) -> Result<PersistentMapCursor, PersistentMapRejection> {
        Ok(PersistentMapCursor {
            inner: self.map.cursor().map_err(map_cursor_error)?,
        })
    }

    #[cfg(test)]
    pub(super) fn representation_order_small_pairs(&self) -> Vec<(i64, i64)> {
        let pair = |entry: &OtpHamtEntry<PersistentRoot, PersistentRoot>| {
            (
                entry.key().as_inline().unwrap().as_small().unwrap(),
                entry.value().as_inline().unwrap().as_small().unwrap(),
            )
        };
        match &self.order_lineage {
            PersistentMapOrderLineage::Flat(order) => order
                .iter()
                .map(|ordinal| pair(self.map.iter().nth(*ordinal).unwrap()))
                .collect(),
            PersistentMapOrderLineage::HamtDynamic => self.map.iter().map(pair).collect(),
        }
    }

    /// Select the exact roots needed for one representation-owned snapshot
    /// result.
    ///
    /// Schedule allocation and semantic sorting finish before either selected
    /// owner edge is cloned. The Store is borrowed throughout, so every
    /// rejection preserves it and any caller-owned cursor checkpoint.
    pub(super) fn prepare_representation_snapshot_import(
        &self,
        checkpoint: PersistentMapSnapshotCheckpoint,
        direction: PersistentMapSnapshotDirection,
        role: PersistentMapSnapshotRole,
    ) -> Result<PersistentMapSnapshotSelection, PersistentMapRejection> {
        if let PersistentMapSnapshotCheckpoint::SelectedHamt(selected) = checkpoint {
            let entry = self
                .map
                .entry_from_checkpoint(selected)
                .map_err(map_snapshot_resume_error)?;
            return Ok(PersistentMapSnapshotSelection::Selected {
                import: persistent_map_snapshot_import(entry.key(), entry.value(), role),
                next_checkpoint: PersistentMapSnapshotCheckpoint::Complete {
                    expected_len: self.len(),
                },
                has_more: false,
            });
        }
        let end = self.len();
        let (import, next_checkpoint, has_more) = match &self.order_lineage {
            PersistentMapOrderLineage::Flat(order) => {
                if order.len() != end || end > PERSISTENT_FLAT_MAP_LIMIT {
                    return Err(PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat snapshot lineage differs from the Store",
                    });
                }
                let visited = match checkpoint {
                    PersistentMapSnapshotCheckpoint::Initial => 0,
                    PersistentMapSnapshotCheckpoint::Flat {
                        expected_len,
                        visited,
                    } if expected_len == end => visited,
                    PersistentMapSnapshotCheckpoint::Complete { expected_len }
                        if expected_len == end =>
                    {
                        return Ok(PersistentMapSnapshotSelection::End { end });
                    }
                    PersistentMapSnapshotCheckpoint::Flat { .. }
                    | PersistentMapSnapshotCheckpoint::Complete { .. }
                    | PersistentMapSnapshotCheckpoint::Hamt(_)
                    | PersistentMapSnapshotCheckpoint::SelectedHamt(_) => {
                        return Err(PersistentMapRejection::InvalidHamtInvariant {
                            message: "flat snapshot checkpoint does not match the Store",
                        });
                    }
                };
                if visited >= end {
                    return if visited == end {
                        Ok(PersistentMapSnapshotSelection::End { end })
                    } else {
                        Err(PersistentMapRejection::InvalidHamtInvariant {
                            message: "flat snapshot checkpoint exceeds the Store",
                        })
                    };
                }
                let lineage_ordinal = match direction {
                    PersistentMapSnapshotDirection::Forward => visited,
                    PersistentMapSnapshotDirection::Reverse => end - visited - 1,
                };
                let physical_ordinal = *order.get(lineage_ordinal).ok_or(
                    PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat snapshot lineage ordinal is absent",
                    },
                )?;
                let entry = self.map.iter().nth(physical_ordinal).ok_or(
                    PersistentMapRejection::InvalidHamtInvariant {
                        message: "flat snapshot physical ordinal is absent",
                    },
                )?;
                let next_visited = visited
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let has_more = next_visited < end;
                let next_checkpoint = if has_more {
                    PersistentMapSnapshotCheckpoint::Flat {
                        expected_len: end,
                        visited: next_visited,
                    }
                } else {
                    PersistentMapSnapshotCheckpoint::Complete { expected_len: end }
                };
                (
                    persistent_map_snapshot_import(entry.key(), entry.value(), role),
                    next_checkpoint,
                    has_more,
                )
            }
            PersistentMapOrderLineage::HamtDynamic => {
                enum Cursor<K, V> {
                    Initial(OtpHamtCursor<K, V>),
                    Resumed(crate::otp_hamt::OtpHamtResumedCursor<K, V>),
                }
                impl<K, V> Cursor<K, V> {
                    fn current(&self) -> Option<&OtpHamtEntry<K, V>> {
                        match self {
                            Self::Initial(cursor) => cursor.current(),
                            Self::Resumed(cursor) => cursor.current(),
                        }
                    }

                    fn advance(&mut self) -> Result<bool, PersistentMapRejection> {
                        match self {
                            Self::Initial(cursor) => cursor.advance().map_err(map_cursor_error),
                            Self::Resumed(cursor) => {
                                cursor.advance().map_err(map_snapshot_resume_error)
                            }
                        }
                    }

                    fn checkpoint(&self) -> Option<OtpHamtCursorCheckpoint> {
                        match self {
                            Self::Initial(cursor) => cursor.checkpoint(),
                            Self::Resumed(cursor) => cursor.checkpoint(),
                        }
                    }
                }

                let mut cursor = match checkpoint {
                    PersistentMapSnapshotCheckpoint::Initial => Cursor::Initial(
                        match direction {
                            PersistentMapSnapshotDirection::Forward => self.map.cursor(),
                            PersistentMapSnapshotDirection::Reverse => self.map.cursor_rev(),
                        }
                        .map_err(map_cursor_error)?,
                    ),
                    PersistentMapSnapshotCheckpoint::Hamt(checkpoint) => Cursor::Resumed(
                        self.map
                            .cursor_from_checkpoint(checkpoint)
                            .map_err(map_snapshot_resume_error)?,
                    ),
                    PersistentMapSnapshotCheckpoint::Complete { expected_len }
                        if expected_len == end =>
                    {
                        return Ok(PersistentMapSnapshotSelection::End { end });
                    }
                    PersistentMapSnapshotCheckpoint::Flat { .. }
                    | PersistentMapSnapshotCheckpoint::SelectedHamt(_)
                    | PersistentMapSnapshotCheckpoint::Complete { .. } => {
                        return Err(PersistentMapRejection::InvalidHamtInvariant {
                            message: "HAMT snapshot checkpoint does not match the Store",
                        });
                    }
                };
                let Some(entry) = cursor.current() else {
                    return if end == 0
                        && matches!(checkpoint, PersistentMapSnapshotCheckpoint::Initial)
                    {
                        Ok(PersistentMapSnapshotSelection::End { end })
                    } else {
                        Err(PersistentMapRejection::InvalidHamtInvariant {
                            message: "HAMT snapshot checkpoint has no current entry",
                        })
                    };
                };
                let import = persistent_map_snapshot_import(entry.key(), entry.value(), role);
                let has_more = cursor.advance()?;
                let next_checkpoint = if has_more {
                    PersistentMapSnapshotCheckpoint::Hamt(cursor.checkpoint().ok_or(
                        PersistentMapRejection::InvalidHamtInvariant {
                            message: "advanced HAMT snapshot has no checkpoint",
                        },
                    )?)
                } else {
                    PersistentMapSnapshotCheckpoint::Complete { expected_len: end }
                };
                (import, next_checkpoint, has_more)
            }
        };
        Ok(PersistentMapSnapshotSelection::Selected {
            import,
            next_checkpoint,
            has_more,
        })
    }

    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    pub(super) fn vm_domain(&self) -> &VmIdentityDomain {
        &self.vm
    }

    pub(super) fn observe(&self) -> Result<PersistentMapObservation, PersistentMapRejection> {
        PersistentMapObservation::measure(self)
    }

    /// Test-only lease-total convenience over the full production census.
    #[cfg(test)]
    fn external_lease_observation(
        &self,
    ) -> Result<PersistentMapExternalLeaseObservation, PersistentMapRejection> {
        let census = self.external_lease_census()?;
        assert!(census.scratch.physical_event_walker_inline_bytes > 0);
        assert!(census.scratch.census_control_inline_bytes > 0);
        assert!(census.scratch.store_identity_capacity >= 1);
        assert!(census.scratch.known_payload_bytes > 0);
        assert!(census.scratch.hash_table_bucket_bytes.is_none());
        assert!(census.scratch.allocator_header_bytes.is_none());
        assert!(census.scratch.rss_bytes.is_none());
        Ok(census.observation)
    }

    /// Observe the complete transitive Store graph and neutral binary leases.
    ///
    /// The iterative walk deduplicates Store identity, physical HAMT
    /// allocations, and sealed Fragment backing identity. Independent
    /// manifests remain distinct even when they retain the same binary payload,
    /// and every lease uses the B5 per-lease word-floor law before aggregation.
    /// The detached scratch report separates three identity tables, the
    /// borrowed Store worklist, and the physical walker inline control. Hash
    /// buckets and controls, allocator headers, and RSS remain typed
    /// unavailable. The result owns no Store, root, manifest, or generation
    /// policy.
    pub(super) fn external_lease_census(
        &self,
    ) -> Result<PersistentMapExternalLeaseCensus, PersistentMapRejection> {
        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeExternalLeaseObservation)?;
        let physical = PersistentMapObservation::measure(self)?;
        Ok(PersistentMapExternalLeaseCensus {
            observation: PersistentMapExternalLeaseObservation {
                retained_words: physical.binary_lease_retained_words,
                lease_count: physical.binary_lease_count,
            },
            scratch: physical.census_scratch_report(),
            physical,
        })
    }
}

impl Drop for PersistentMapStore {
    fn drop(&mut self) {
        if self.map.is_empty() {
            return;
        }
        let map = core::mem::take(&mut self.map);
        let mut visitor = OtpHamtConsumingVisitor::new(map);
        let terminal = visitor.drain(|key, value, visitor| {
            consume_persistent_root_for_terminal(key, visitor);
            consume_persistent_root_for_terminal(value, visitor);
        });
        debug_assert_eq!(terminal.inline_frontier_capacity, 32);
        debug_assert!(
            terminal.frontier_peak <= terminal.inline_frontier_capacity + terminal.spill_capacity
        );
        debug_assert_eq!(
            terminal.spill_capacity == 0,
            terminal.spill_known_payload_bytes == 0
        );
        debug_assert!(terminal.visitor_inline_bytes > 0);
        debug_assert!(terminal.allocator_header_bytes.is_none());
        debug_assert!(terminal.rss_bytes.is_none());
    }
}

fn consume_persistent_root_for_terminal(
    root: PersistentRoot,
    visitor: &mut OtpHamtConsumingVisitor<PersistentRoot, PersistentRoot>,
) {
    match root.into_nested_store_edge() {
        Ok(edge) => {
            let Some(mut store) = edge.into_unique_store() else {
                return;
            };
            let map = core::mem::take(&mut store.map);
            visitor.push_map(map);
            drop(store);
        }
        Err(root) => {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(root))) {
                core::mem::forget(payload);
            }
        }
    }
}

fn insert_hamt_allocation_identity(
    report: &mut PersistentMapObservation,
    seen: &mut HashSet<OtpHamtAllocationIdentity>,
    identity: OtpHamtAllocationIdentity,
    stage: &'static str,
) -> Result<bool, PersistentMapRejection> {
    if seen.contains(&identity) {
        return Ok(false);
    }
    report.before_census_reserve()?;
    seen.try_reserve(1)
        .map_err(|_| PersistentMapRejection::Storage { stage })?;
    seen.insert(identity);
    Ok(true)
}

fn transitive_census_known_payload_bytes(
    stores: &HashSet<PersistentNestedStoreIdentity>,
    fragments: &HashSet<super::UniqueFragmentIdentity>,
    hamt: &HashSet<OtpHamtAllocationIdentity>,
    pending: &Vec<&PersistentMapStore>,
) -> Result<u64, PersistentMapRejection> {
    payload_bytes(
        stores.capacity(),
        size_of::<PersistentNestedStoreIdentity>(),
    )?
    .checked_add(payload_bytes(
        fragments.capacity(),
        size_of::<super::UniqueFragmentIdentity>(),
    )?)
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(hamt.capacity(), size_of::<OtpHamtAllocationIdentity>()).ok()?,
        )
    })
    .and_then(|bytes| {
        bytes.checked_add(payload_bytes(pending.capacity(), size_of::<&PersistentMapStore>()).ok()?)
    })
    .ok_or(PersistentMapRejection::CounterOverflow)
}

fn check_transitive_census_payload_accounting(
    stores: &HashSet<PersistentNestedStoreIdentity>,
    fragments: &HashSet<super::UniqueFragmentIdentity>,
    hamt: &HashSet<OtpHamtAllocationIdentity>,
    pending: &Vec<&PersistentMapStore>,
) -> Result<u64, PersistentMapRejection> {
    transitive_census_known_payload_bytes(stores, fragments, hamt, pending)
}

struct PersistentMapScope<'store, 'vm> {
    store: &'store PersistentMapStore,
    vm: &'vm VmIdentityDomain,
}

impl PersistentMapScope<'_, '_> {
    fn physical_entry(
        &self,
        ordinal: usize,
    ) -> Result<&OtpHamtEntry<PersistentRoot, PersistentRoot>, PersistentMapRejection> {
        self.store
            .map
            .iter()
            .nth(ordinal)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "order lineage physical ordinal is outside the Store",
            })
    }

    fn reserve_lineage_slots(
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<usize>, PersistentMapRejection> {
        let mut slots = Vec::new();
        #[cfg(test)]
        lineage_reserve_attempt(stage)?;
        slots
            .try_reserve_exact(len)
            .map_err(|_| PersistentMapRejection::Storage { stage })?;
        Ok(slots)
    }

    fn prepare_put_lineage(
        &self,
        existing: Option<&Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>>,
        incoming: &PersistentRoot,
        workspace: &mut PersistentSemanticWorkspace,
    ) -> Result<PersistentMapLineageMutationPlan, PersistentMapRejection> {
        let PersistentMapOrderLineage::Flat(order) = &self.store.order_lineage else {
            return Ok(PersistentMapLineageMutationPlan::HamtDynamic);
        };
        let inserted = existing.is_none();
        if inserted && order.len() == PERSISTENT_FLAT_MAP_LIMIT {
            return Ok(PersistentMapLineageMutationPlan::HamtDynamic);
        }
        let target_len = order
            .len()
            .checked_add(usize::from(inserted))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut slots =
            Self::reserve_lineage_slots(target_len, "persistent put order-lineage transition")?;
        let replaced = existing.map(|entry| Arc::as_ptr(entry).addr());
        let mut inserted_marker = false;
        for physical in order {
            let entry = self.physical_entry(*physical)?;
            let address = core::ptr::from_ref(entry).addr();
            if replaced == Some(address) {
                slots.push(0);
                inserted_marker = true;
                continue;
            }
            if inserted
                && !inserted_marker
                && workspace.compare_roots(entry.key(), incoming)? != Ordering::Less
            {
                slots.push(0);
                inserted_marker = true;
            }
            slots.push(address);
        }
        if !inserted_marker {
            slots.push(0);
        }
        if slots.len() != target_len {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "put order-lineage transition is incomplete",
            });
        }
        Ok(PersistentMapLineageMutationPlan::Flat(slots))
    }

    fn prepare_remove_lineage(
        &self,
        removed: Option<&OtpHamtEntry<PersistentRoot, PersistentRoot>>,
        workspace: &mut PersistentSemanticWorkspace,
    ) -> Result<PersistentMapLineageMutationPlan, PersistentMapRejection> {
        match &self.store.order_lineage {
            PersistentMapOrderLineage::Flat(order) => {
                let target_len = order.len() - usize::from(removed.is_some());
                let mut slots = Self::reserve_lineage_slots(
                    target_len,
                    "persistent remove retained-flat order-lineage transition",
                )?;
                let removed = removed.map(|entry| core::ptr::from_ref(entry).addr());
                for physical in order {
                    let entry = self.physical_entry(*physical)?;
                    let address = core::ptr::from_ref(entry).addr();
                    if removed != Some(address) {
                        slots.push(address);
                    }
                }
                Ok(PersistentMapLineageMutationPlan::Flat(slots))
            }
            PersistentMapOrderLineage::HamtDynamic
                if self.store.len() == PERSISTENT_FLAT_MAP_LIMIT + 1 && removed.is_some() =>
            {
                let target_len = PERSISTENT_FLAT_MAP_LIMIT;
                let removed = core::ptr::from_ref(removed.expect("guarded above")).addr();
                let mut physical = Self::reserve_lineage_slots(
                    target_len,
                    "persistent HAMT demotion order-lineage ordinals",
                )?;
                for (ordinal, entry) in self.store.map.iter().enumerate() {
                    if core::ptr::from_ref(entry).addr() != removed {
                        physical.push(ordinal);
                    }
                }
                let mut scratch = Self::reserve_lineage_slots(
                    target_len,
                    "persistent HAMT demotion order-lineage scratch",
                )?;
                scratch.resize(target_len, 0);
                stable_sort_indices(&mut physical, &mut scratch, |left, right| {
                    workspace.compare_roots(
                        self.physical_entry(left)?.key(),
                        self.physical_entry(right)?.key(),
                    )
                })?;
                for ordinal in &mut physical {
                    *ordinal = core::ptr::from_ref(self.physical_entry(*ordinal)?).addr();
                }
                Ok(PersistentMapLineageMutationPlan::Flat(physical))
            }
            PersistentMapOrderLineage::HamtDynamic => {
                Ok(PersistentMapLineageMutationPlan::HamtDynamic)
            }
        }
    }

    fn finish_lineage_mutation(
        &self,
        map: &OtpHamtMap<PersistentRoot, PersistentRoot>,
        plan: PersistentMapLineageMutationPlan,
    ) -> PersistentMapOrderLineage {
        let PersistentMapLineageMutationPlan::Flat(mut slots) = plan else {
            return PersistentMapOrderLineage::HamtDynamic;
        };
        let changed = map
            .iter()
            .enumerate()
            .find(|(_, candidate)| {
                let address = core::ptr::from_ref(*candidate).addr();
                !self
                    .store
                    .map
                    .iter()
                    .any(|old| core::ptr::from_ref(old).addr() == address)
            })
            .map(|(ordinal, _)| ordinal);
        for slot in &mut slots {
            if *slot == 0 {
                *slot = changed.expect("one changed lineage entry survives kernel commit");
                continue;
            }
            *slot = map
                .iter()
                .position(|entry| core::ptr::from_ref(entry).addr() == *slot)
                .expect("retained lineage entry survives kernel path copy");
        }
        PersistentMapOrderLineage::Flat(slots)
    }
}

#[derive(Clone, Copy)]
enum PersistentBorrowedOrderReserve {
    Materialization {
        entry_ordinal: usize,
        order_ordinal: usize,
    },
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "constructed only by test-gated constructors")
    )]
    ExactCompare {
        entry_ordinal: usize,
        order_ordinal: usize,
    },
}

impl PersistentBorrowedOrderReserve {
    fn reserve<T>(
        self,
        values: &mut Vec<T>,
        additional: usize,
        stage: &'static str,
        entry: bool,
    ) -> Result<(), PersistentMapRejection> {
        match self {
            Self::Materialization {
                entry_ordinal,
                order_ordinal,
            } => reserve_ordered_materialization(
                values,
                additional,
                stage,
                if entry { entry_ordinal } else { order_ordinal },
            ),
            Self::ExactCompare {
                entry_ordinal,
                order_ordinal,
            } => reserve_exact_compare(
                values,
                additional,
                stage,
                if entry { entry_ordinal } else { order_ordinal },
            ),
        }
    }
}

/// One borrowed key schedule over an immutable store version.
///
/// This helper owns only transient references and indices. It is the sole
/// authority that derives BEAM key order for both caller-owned materialization
/// and exact whole-store comparison.
struct PersistentMapBorrowedOrder<'store> {
    entries: Vec<&'store OtpHamtEntry<PersistentRoot, PersistentRoot>>,
    order: Vec<usize>,
    dynamic: bool,
}

impl<'store> PersistentMapBorrowedOrder<'store> {
    fn new(
        store: &'store PersistentMapStore,
        reserve: PersistentBorrowedOrderReserve,
        entry_stage: &'static str,
        order_stage: &'static str,
    ) -> Result<Self, PersistentMapRejection> {
        let len = store.len();
        let mut entries = Vec::new();
        reserve.reserve(&mut entries, len, entry_stage, true)?;
        entries.extend(store.map.iter());
        if entries.len() != len {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "borrowed order entry count differs from store length",
            });
        }
        let mut order = Vec::new();
        reserve.reserve(&mut order, len, order_stage, false)?;
        store.order_lineage.fill_indices(len, &mut order)?;
        Ok(Self {
            entries,
            order,
            dynamic: store.order_lineage.is_dynamic(),
        })
    }

    fn sort(
        &mut self,
        scratch: &mut [usize],
        workspace: &mut PersistentSemanticWorkspace,
    ) -> Result<u64, PersistentMapRejection> {
        if !self.dynamic {
            return Ok(0);
        }
        if scratch.len() < self.order.len() {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "borrowed order sort scratch is incomplete",
            });
        }
        let mut comparisons = 0_u64;
        stable_sort_indices(
            &mut self.order,
            &mut scratch[..self.entries.len()],
            |left, right| {
                comparisons = comparisons
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                workspace.compare_roots(self.entries[left].key(), self.entries[right].key())
            },
        )?;
        Ok(comparisons)
    }

    fn pair(
        &self,
        index: usize,
    ) -> Result<(&PersistentRoot, &PersistentRoot), PersistentMapRejection> {
        let source =
            *self
                .order
                .get(index)
                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                    message: "borrowed order pair index is outside the schedule",
                })?;
        let entry = self.entries.get(source).copied().ok_or(
            PersistentMapRejection::InvalidHamtInvariant {
                message: "borrowed order source index is outside the entry census",
            },
        )?;
        Ok((entry.key(), entry.value()))
    }

    fn entry_ref_capacity(&self) -> usize {
        self.entries.capacity()
    }

    fn order_capacity(&self) -> usize {
        self.order.capacity()
    }
}

impl PersistentMapScope<'_, '_> {
    #[cfg(test)]
    fn get(
        &self,
        key: &PersistentRoot,
    ) -> Result<(Option<PersistentMapLookup>, PersistentMapOperationReport), PersistentMapRejection>
    {
        if !key.belongs_to_vm(self.vm) {
            return Err(PersistentMapRejection::ForeignRoot);
        }
        let mut workspace = PersistentSemanticWorkspace::default();
        let hash = workspace.hash_root(&FixedMapKeyState, key)?;
        let lookup = self
            .store
            .map
            .get(
                MapKeyHash64::from_raw(hash),
                key,
                &PersistentSemantics,
                &mut workspace,
            )
            .map_err(map_hamt_error)?;
        let found = lookup.entry.map(|entry| PersistentMapLookup { entry });
        Ok((
            found,
            PersistentMapOperationReport {
                semantic_work: workspace.work(),
                path_depth: lookup.report.route_depth,
                ..PersistentMapOperationReport::default()
            },
        ))
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns both exact 40-byte candidate roots without boxing"
    )]
    fn put(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        self.put_with_policy(
            key,
            value,
            PutPolicy::LastWins,
            PersistentMapPointOwnership::Independent,
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns both exact 40-byte candidate roots without boxing"
    )]
    #[cfg(test)]
    fn put_reject_duplicate(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        self.put_with_policy(
            key,
            value,
            PutPolicy::RejectDuplicate,
            PersistentMapPointOwnership::Independent,
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns both exact 40-byte candidate roots without boxing"
    )]
    #[cfg(test)]
    fn update_existing(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        self.put_with_policy(
            key,
            value,
            PutPolicy::UpdateExisting,
            PersistentMapPointOwnership::Independent,
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns both exact 40-byte candidate roots without boxing"
    )]
    fn put_with_policy(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
        policy: PutPolicy,
        ownership: PersistentMapPointOwnership<'_>,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        let mut workspace = PersistentSemanticWorkspace::default();
        let preflight = (|| {
            if !key.belongs_to_vm(self.vm) || !value.belongs_to_vm(self.vm) {
                return Err(PersistentMapRejection::ForeignRoot);
            }
            let hash = workspace.hash_root(&FixedMapKeyState, &key)?;
            let lookup = self
                .store
                .map
                .get(
                    MapKeyHash64::from_raw(hash),
                    &key,
                    &PersistentSemantics,
                    &mut workspace,
                )
                .map_err(map_hamt_error)?;
            match (policy, lookup.entry.as_ref()) {
                (PutPolicy::RejectDuplicate, Some(_)) => {
                    return Err(PersistentMapRejection::DuplicateKey);
                }
                (PutPolicy::UpdateExisting, None) => {
                    return Err(PersistentMapRejection::MissingKey);
                }
                _ => {}
            }
            if let Some(stored) = lookup.entry.as_ref()
                && stored.value().same_storage(&value)
            {
                return Ok((
                    hash,
                    workspace.work(),
                    lookup.report.route_depth,
                    Some((
                        self.store.map.clone(),
                        self.store
                            .order_lineage
                            .copy_for_version("persistent no-op put order-lineage copy")?,
                    )),
                    None,
                    None,
                ));
            }
            if matches!(
                ownership,
                PersistentMapPointOwnership::Independent
                    | PersistentMapPointOwnership::PersistentTermIndependent { .. }
            ) && key.shares_fragment_backing_with(&value)
                && !(matches!(
                    ownership,
                    PersistentMapPointOwnership::PersistentTermIndependent { .. }
                ) && (key.persistent_term_source().is_some()
                    || value.persistent_term_source().is_some()))
            {
                return Err(PersistentMapRejection::AliasedIndependentCohorts);
            }
            let retained_flat_key = match lookup.entry.as_ref() {
                Some(stored) => {
                    if matches!(self.store.order_lineage, PersistentMapOrderLineage::Flat(_)) {
                        if matches!(
                            ownership,
                            PersistentMapPointOwnership::Independent
                                | PersistentMapPointOwnership::PersistentTermIndependent { .. }
                        ) {
                            ownership.ensure_independent_input(&value)?;
                        }
                        Some(stored.key().clone())
                    } else {
                        if matches!(
                            ownership,
                            PersistentMapPointOwnership::Independent
                                | PersistentMapPointOwnership::PersistentTermIndependent { .. }
                        ) && !stored.key().same_storage(&key)
                        {
                            ownership.ensure_independent_input(&key)?;
                        }
                        if matches!(
                            ownership,
                            PersistentMapPointOwnership::Independent
                                | PersistentMapPointOwnership::PersistentTermIndependent { .. }
                        ) {
                            ownership.ensure_independent_input(&value)?;
                        }
                        None
                    }
                }
                None => {
                    if matches!(
                        ownership,
                        PersistentMapPointOwnership::Independent
                            | PersistentMapPointOwnership::PersistentTermIndependent { .. }
                    ) {
                        ownership.ensure_independent_input(&key)?;
                        ownership.ensure_independent_input(&value)?;
                    }
                    None
                }
            };
            workspace.validate_point_value(&value, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)?;
            let lineage = self.prepare_put_lineage(lookup.entry.as_ref(), &key, &mut workspace)?;
            if let PersistentMapPointOwnership::PersistentTermCohort {
                identity,
                fragment_root_count,
                ..
            } = ownership
            {
                ensure_persistent_term_cohort_retention(
                    &key,
                    &value,
                    identity,
                    fragment_root_count,
                )?;
            }
            Ok((
                hash,
                workspace.work(),
                lookup.report.route_depth,
                None,
                Some(lineage),
                retained_flat_key,
            ))
        })();
        let (hash, semantic_work, lookup_depth, no_op_map, lineage_plan, retained_flat_key) =
            match preflight {
                Ok(prepared) => prepared,
                Err(cause) => return Err(PersistentMapMutationError { cause, key, value }),
            };
        if let Some((map, order_lineage)) = no_op_map {
            return Ok(PersistentMapMutation {
                store: PersistentMapStore {
                    vm: self.store.vm.clone(),
                    map,
                    order_lineage,
                },
                report: PersistentMapOperationReport {
                    semantic_work,
                    path_depth: lookup_depth,
                    ..PersistentMapOperationReport::default()
                },
                previous: None,
                removed: None,
                unused: Some((key, value)),
                unused_key: None,
                superseded_inputs: None,
                candidate_literal_area: None,
            });
        }
        #[cfg(test)]
        if let Err(cause) = inject_fault(PersistentMapFault::BeforeKernelMutation) {
            return Err(PersistentMapMutationError { cause, key, value });
        }
        let prepared = match ownership {
            PersistentMapPointOwnership::Independent => {
                super::persistent_term_store::PreparedPersistentBindingInputs {
                    key,
                    value,
                    area: None,
                    superseded_inputs: None,
                }
            }
            PersistentMapPointOwnership::PersistentTermIndependent { publication }
            | PersistentMapPointOwnership::PersistentTermCohort { publication, .. } => {
                super::persistent_term_store::prepare_persistent_binding_inputs(
                    publication,
                    key,
                    value,
                )?
            }
        };
        let super::persistent_term_store::PreparedPersistentBindingInputs {
            key,
            value,
            area: candidate_literal_area,
            mut superseded_inputs,
        } = prepared;
        let insert_policy = match policy {
            PutPolicy::LastWins => InsertPolicy::Put,
            PutPolicy::RejectDuplicate => InsertPolicy::RejectExisting,
            PutPolicy::UpdateExisting => InsertPolicy::UpdateExisting,
        };
        let (kernel_key, mut unused_key) = match retained_flat_key {
            Some(stored) => (stored, Some(key)),
            None => (key, None),
        };
        let mutation = self
            .store
            .map
            .insert(
                MapKeyHash64::from_raw(hash),
                kernel_key,
                value,
                insert_policy,
                &PersistentSemantics,
                &mut workspace,
                &PersistentValueIdentity,
            )
            .map_err(|error| {
                let (cause, key, value) = error.into_parts();
                let failed_key = unused_key.take().unwrap_or(key);
                let (key, value) = superseded_inputs.take().unwrap_or((failed_key, value));
                PersistentMapMutationError {
                    cause: map_hamt_error(cause),
                    key,
                    value,
                }
            })?;
        let parts = mutation.into_parts();
        let report = PersistentMapOperationReport {
            semantic_work: workspace.work(),
            path_depth: parts.report.route_depth,
            inserted: parts.inserted,
            replaced: parts.previous.is_some(),
            ..PersistentMapOperationReport::default()
        };
        let order_lineage = self.finish_lineage_mutation(
            &parts.map,
            lineage_plan.expect("one mutating put carries its lineage transition"),
        );
        Ok(PersistentMapMutation {
            store: PersistentMapStore {
                vm: self.store.vm.clone(),
                map: parts.map,
                order_lineage,
            },
            report,
            previous: parts.previous,
            removed: None,
            unused: parts.unused,
            unused_key,
            superseded_inputs,
            candidate_literal_area,
        })
    }

    fn remove(
        &self,
        key: &PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapRejection> {
        if !key.belongs_to_vm(self.vm) {
            return Err(PersistentMapRejection::ForeignRoot);
        }
        let mut workspace = PersistentSemanticWorkspace::default();
        let hash = workspace.hash_root(&FixedMapKeyState, key)?;
        let lookup = self
            .store
            .map
            .get_ref(
                MapKeyHash64::from_raw(hash),
                key,
                &PersistentSemantics,
                &mut workspace,
            )
            .map_err(map_hamt_error)?;
        let lineage_plan = self.prepare_remove_lineage(lookup.entry, &mut workspace)?;
        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeKernelMutation)?;
        let removal = self
            .store
            .map
            .remove(
                MapKeyHash64::from_raw(hash),
                key,
                &PersistentSemantics,
                &mut workspace,
            )
            .map_err(map_hamt_error)?;
        let report = PersistentMapOperationReport {
            semantic_work: workspace.work(),
            path_depth: removal.report.route_depth,
            removed: removal.removed.is_some(),
            ..PersistentMapOperationReport::default()
        };
        let order_lineage = self.finish_lineage_mutation(&removal.map, lineage_plan);
        Ok(PersistentMapMutation {
            store: PersistentMapStore {
                vm: self.store.vm.clone(),
                map: removal.map,
                order_lineage,
            },
            report,
            previous: None,
            removed: removal.removed,
            unused: None,
            unused_key: None,
            superseded_inputs: None,
            candidate_literal_area: None,
        })
    }

    /// Compare two immutable stores in DREAM's exact map total order.
    ///
    /// The right store is validated against this scope before its length or
    /// any faultable work is observed. Size decides first. Equal nonempty
    /// stores derive borrowed key schedules, compare the complete key sequence
    /// lexicographically, and examine values only when every key is equal. This
    /// follows the BEAM operator law; it does not reproduce OTP's exact-mode
    /// `cmp_term/2` flat-map atom-index shortcut, whose sign can differ.
    #[cfg(test)]
    fn compare_store_exact(
        &self,
        right_store: &PersistentMapStore,
    ) -> Result<(Ordering, PersistentMapExactCompareReport), PersistentMapRejection> {
        if !right_store.belongs_to_vm(self.vm) {
            return Err(PersistentMapRejection::ForeignStoreScope);
        }
        let mut progress = PersistentMapExactCompareProgress {
            left_len: self.store.len(),
            right_len: right_store.len(),
            ..PersistentMapExactCompareProgress::default()
        };
        let size_ordering = progress.left_len.cmp(&progress.right_len);
        if size_ordering != Ordering::Equal {
            return Ok((
                size_ordering,
                exact_compare_report(progress, None, None, SemanticWork::default())?,
            ));
        }
        if progress.left_len == 0 {
            return Ok((
                Ordering::Equal,
                exact_compare_report(progress, None, None, SemanticWork::default())?,
            ));
        }

        let mut left = PersistentMapBorrowedOrder::new(
            self.store,
            PersistentBorrowedOrderReserve::ExactCompare {
                entry_ordinal: 0,
                order_ordinal: 1,
            },
            "persistent exact compare left entry references",
            "persistent exact compare left order",
        )?;
        let mut right = PersistentMapBorrowedOrder::new(
            right_store,
            PersistentBorrowedOrderReserve::ExactCompare {
                entry_ordinal: 2,
                order_ordinal: 3,
            },
            "persistent exact compare right entry references",
            "persistent exact compare right order",
        )?;
        let mut scratch = Vec::<usize>::new();
        if left.dynamic || right.dynamic {
            reserve_exact_compare(
                &mut scratch,
                progress.left_len,
                "persistent exact compare shared sort scratch",
                4,
            )?;
            scratch.resize(progress.left_len, 0);
        }
        progress.shared_sort_scratch_capacity = scratch.capacity();
        let mut workspace = PersistentSemanticWorkspace::default();

        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeExactCompareSemantic {
            stage: PersistentMapExactCompareSemanticStage::LeftOrder,
        })?;
        progress.left_order_comparisons = left.sort(&mut scratch, &mut workspace)?;
        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeExactCompareSemantic {
            stage: PersistentMapExactCompareSemanticStage::RightOrder,
        })?;
        progress.right_order_comparisons = right.sort(&mut scratch, &mut workspace)?;

        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeExactCompareSemantic {
            stage: PersistentMapExactCompareSemanticStage::Keys,
        })?;
        for index in 0..progress.left_len {
            let (left_key, _) = left.pair(index)?;
            let (right_key, _) = right.pair(index)?;
            progress.key_comparisons = progress
                .key_comparisons
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let ordering = workspace.compare_roots(left_key, right_key)?;
            if ordering != Ordering::Equal {
                let report =
                    exact_compare_report(progress, Some(&left), Some(&right), workspace.work())?;
                return Ok((ordering, report));
            }
        }

        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeExactCompareSemantic {
            stage: PersistentMapExactCompareSemanticStage::Values,
        })?;
        for index in 0..progress.left_len {
            let (_, left_value) = left.pair(index)?;
            let (_, right_value) = right.pair(index)?;
            progress.value_comparisons = progress
                .value_comparisons
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let ordering = workspace.compare_roots(left_value, right_value)?;
            if ordering != Ordering::Equal {
                let report =
                    exact_compare_report(progress, Some(&left), Some(&right), workspace.work())?;
                return Ok((ordering, report));
            }
        }
        let report = exact_compare_report(progress, Some(&left), Some(&right), workspace.work())?;
        Ok((Ordering::Equal, report))
    }

    /// Materialize this exact VM's entries in BEAM key order for one caller.
    ///
    /// The immutable store retains only its typed representation lineage, not
    /// an operation-scoped sorted schedule or cache. All fallible storage and
    /// semantic comparison completes before the key and value roots are cloned
    /// into the caller-owned result.
    fn materialize_beam_key_order(
        &self,
    ) -> Result<
        (
            PersistentMapOrderedMaterialization,
            PersistentMapMaterializationReport,
        ),
        PersistentMapRejection,
    > {
        let len = self.store.len();
        let mut borrowed = PersistentMapBorrowedOrder::new(
            self.store,
            PersistentBorrowedOrderReserve::Materialization {
                entry_ordinal: 0,
                order_ordinal: 1,
            },
            "persistent ordered entry references",
            "persistent ordered indices",
        )?;
        let mut scratch = Vec::<usize>::new();
        if borrowed.dynamic {
            reserve_ordered_materialization(
                &mut scratch,
                len,
                "persistent ordered sort scratch",
                2,
            )?;
            scratch.resize(len, 0);
        }
        let mut rows = Vec::<(PersistentRoot, PersistentRoot)>::new();
        reserve_ordered_materialization(&mut rows, len, "persistent ordered result rows", 3)?;

        let mut workspace = PersistentSemanticWorkspace::default();
        let key_comparisons = borrowed.sort(&mut scratch, &mut workspace)?;
        let nested = PersistentMapObservation::measure_nested_roots(
            borrowed
                .entries
                .iter()
                .flat_map(|entry| [entry.key(), entry.value()]),
        )?;

        let mut cloned = 0_usize;
        let mut key_clones = 0_usize;
        let mut value_clones = 0_usize;
        for index in 0..len {
            let (source_key, source_value) = borrowed.pair(index)?;
            let key = source_key.clone();
            key_clones = key_clones
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            cloned = cloned
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            #[cfg(test)]
            inject_fault(PersistentMapFault::AfterOrderedMaterializationRootClone { cloned })?;
            let value = source_value.clone();
            value_clones = value_clones
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            cloned = cloned
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            #[cfg(test)]
            inject_fault(PersistentMapFault::AfterOrderedMaterializationRootClone { cloned })?;
            rows.push((key, value));
        }

        let semantic_work = workspace.work();
        let retained_known_payload_bytes = payload_bytes(
            rows.capacity(),
            size_of::<(PersistentRoot, PersistentRoot)>(),
        )?;
        let entry_ref_bytes = payload_bytes(
            borrowed.entry_ref_capacity(),
            size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
        )?;
        let order_bytes = payload_bytes(borrowed.order_capacity(), size_of::<usize>())?;
        let scratch_bytes = payload_bytes(scratch.capacity(), size_of::<usize>())?;
        let transient_known_payload_bytes = entry_ref_bytes
            .checked_add(order_bytes)
            .and_then(|bytes| bytes.checked_add(scratch_bytes))
            .and_then(|bytes| bytes.checked_add(semantic_work.scratch_peak_known_payload_bytes))
            .and_then(|bytes| bytes.checked_add(nested.transient_known_payload_bytes))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let known_simultaneous_peak_payload_bytes = retained_known_payload_bytes
            .checked_add(transient_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let mut report = PersistentMapMaterializationReport {
            len: rows.len(),
            row_capacity: rows.capacity(),
            materialization_inline_bytes: size_of::<PersistentMapOrderedMaterialization>(),
            retained_known_payload_bytes,
            key_comparisons,
            semantic_work,
            transient_entry_ref_capacity: borrowed.entry_ref_capacity(),
            transient_order_capacity: borrowed.order_capacity(),
            transient_sort_scratch_capacity: scratch.capacity(),
            transient_known_payload_bytes,
            root_clone_operations: usize_u64(cloned)?,
            key_root_clone_operations: usize_u64(key_clones)?,
            value_root_clone_operations: usize_u64(value_clones)?,
            known_simultaneous_peak_payload_bytes,
            allocator_header_bytes: None,
            hash_table_bucket_bytes: None,
            rss_bytes: None,
            ..PersistentMapMaterializationReport::default()
        };
        for (key, value) in &rows {
            report.record_root(key)?;
            report.record_root(value)?;
        }
        report.transitive_nested_store_count = nested.store_count;
        report.transitive_nested_entry_count = nested.entry_allocations;
        report.transitive_nested_hamt_arc_edges = nested.hamt_arc_edges;
        report.transitive_nested_store_arc_edges = nested.nested_store_arc_edges;
        report.transitive_nested_unique_fragment_backings = nested.unique_fragment_backings;
        report.transitive_nested_fragment_requested_bytes = nested.fragment_requested_bytes;
        report.transitive_nested_fragment_requested_allocations =
            nested.fragment_requested_allocations;
        report.transitive_nested_physical_walker_inline_bytes =
            nested.physical_event_walker_inline_bytes;
        report.transitive_nested_census_control_inline_bytes = nested.census_control_inline_bytes;
        report.transitive_nested_store_identity_capacity = nested.transient_store_identity_capacity;
        report.transitive_nested_fragment_identity_capacity =
            nested.transient_fragment_identity_capacity;
        report.transitive_nested_hamt_identity_capacity = nested.transient_hamt_identity_capacity;
        report.transitive_nested_store_worklist_capacity = nested.transient_store_worklist_capacity;
        report.transitive_nested_known_payload_bytes = usize_u64(
            nested
                .store_count
                .checked_mul(size_of::<PersistentMapStore>())
                .and_then(|bytes| {
                    nested
                        .entry_allocations
                        .checked_mul(size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>())
                        .and_then(|entries| bytes.checked_add(entries))
                })
                .and_then(|bytes| bytes.checked_add(nested.node_inline_bytes))
                .and_then(|bytes| bytes.checked_add(nested.child_slice_bytes))
                .and_then(|bytes| bytes.checked_add(nested.collision_slice_bytes))
                .and_then(|bytes| {
                    bytes.checked_add(
                        usize::try_from(nested.order_lineage_known_payload_bytes).ok()?,
                    )
                })
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        )?
        .checked_add(nested.fragment_requested_bytes)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
        debug_assert_eq!(report.retained_root_slots, cloned);
        debug_assert_eq!(report.key_root_clone_operations, usize_u64(report.len)?);
        debug_assert_eq!(report.value_root_clone_operations, usize_u64(report.len)?);
        debug_assert_eq!(
            report.root_clone_operations,
            report.key_root_clone_operations + report.value_root_clone_operations
        );
        debug_assert_eq!(
            report.root_clone_operations,
            report.fragment_root_clone_operations
                + report.nested_store_root_clone_operations
                + report.portable_atom_clone_operations
                + report.inert_immediate_clone_operations
        );
        Ok((PersistentMapOrderedMaterialization { rows }, report))
    }
}

/// One caller-owned root-pair sequence in exact BEAM key order.
#[must_use = "ordered map roots retain their Fragment and atom owners"]
struct PersistentMapOrderedMaterialization {
    rows: Vec<(PersistentRoot, PersistentRoot)>,
}

const _: () = {
    assert!(size_of::<PersistentMapOrderedMaterialization>() == 24);
    assert!(align_of::<PersistentMapOrderedMaterialization>() == 8);
};

impl PersistentMapOrderedMaterialization {
    #[cfg(test)]
    fn len(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[cfg(test)]
    fn rows(&self) -> &[(PersistentRoot, PersistentRoot)] {
        &self.rows
    }
}

/// Owning O(depth) traversal state over one immutable store version.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "evidence fields are read by tests; production consumers read only the outcome"
    )
)]
struct PersistentMapCursor {
    inner: OtpHamtCursor<PersistentRoot, PersistentRoot>,
}

const _: () = {
    assert!(size_of::<PersistentMapCursor>() == 968);
    assert!(align_of::<PersistentMapCursor>() == 8);
};

impl PersistentMapCursor {
    #[cfg(test)]
    fn current(&self) -> Option<(&PersistentRoot, &PersistentRoot)> {
        self.inner
            .current()
            .map(|entry| (entry.key(), entry.value()))
    }

    #[cfg(test)]
    fn advance(&mut self) -> Result<bool, PersistentMapRejection> {
        self.inner.advance().map_err(map_cursor_error)
    }

    #[cfg(test)]
    fn heap_reserved_bytes(&self) -> usize {
        self.inner.heap_reserved_bytes()
    }

    #[cfg(test)]
    fn inline_bytes(&self) -> usize {
        size_of::<Self>()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapObservation {
    // Table value sources are born per entry. Entry-allocation deduplication
    // counts this payload once even when immutable versions share the entry.
    table_value_source_requested_bytes: u64,
    store_count: usize,
    entries: usize,
    node_allocations: usize,
    node_slice_allocations: usize,
    entry_allocations: usize,
    node_inline_bytes: usize,
    child_slice_bytes: usize,
    collision_slice_bytes: usize,
    hamt_arc_edges: usize,
    vm_domain_arc_edges: usize,
    flat_order_lineage_stores: usize,
    dynamic_order_lineage_stores: usize,
    order_lineage_capacity: usize,
    order_lineage_known_payload_bytes: u64,
    order_lineage_known_allocations: u64,
    fragment_backing_arc_edges: usize,
    unique_fragment_backings: usize,
    nested_store_arc_edges: usize,
    portable_atom_arc_edges: usize,
    maximum_path_depth: usize,
    maximum_collision_width: usize,
    inline_roots: usize,
    fragment_roots: usize,
    nested_roots: usize,
    fragment_requested_bytes: u64,
    fragment_requested_allocations: u64,
    binary_lease_retained_words: usize,
    binary_lease_count: usize,
    cursor_heap_reserved_bytes: usize,
    cursor_inline_bytes: usize,
    physical_event_walker_inline_bytes: usize,
    census_control_inline_bytes: usize,
    physical_event_visits: usize,
    skipped_hamt_containers: usize,
    transient_store_identity_capacity: usize,
    transient_fragment_identity_capacity: usize,
    transient_hamt_identity_capacity: usize,
    transient_store_worklist_capacity: usize,
    transient_reserve_attempts: usize,
    transient_known_payload_bytes: u64,
    hash_table_bucket_bytes: Option<u64>,
    allocator_header_bytes: Option<u64>,
}

/// Closed external-lease result for one immutable persistent store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapExternalLeaseObservation {
    pub(super) retained_words: usize,
    pub(super) lease_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapCensusScratchReport {
    pub(super) physical_event_walker_inline_bytes: usize,
    pub(super) census_control_inline_bytes: usize,
    pub(super) physical_event_visits: usize,
    pub(super) skipped_hamt_containers: usize,
    pub(super) store_identity_capacity: usize,
    pub(super) fragment_identity_capacity: usize,
    pub(super) hamt_identity_capacity: usize,
    pub(super) store_worklist_capacity: usize,
    pub(super) reserve_attempts: usize,
    pub(super) known_payload_bytes: u64,
    pub(super) hash_table_bucket_bytes: Option<u64>,
    pub(super) allocator_header_bytes: Option<u64>,
    pub(super) rss_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapExternalLeaseCensus {
    pub(super) physical: PersistentMapObservation,
    pub(super) observation: PersistentMapExternalLeaseObservation,
    pub(super) scratch: PersistentMapCensusScratchReport,
}

impl PersistentMapObservation {
    #[cfg(test)]
    fn measure_store_roots<'store>(
        stores: impl IntoIterator<Item = &'store PersistentMapStore>,
    ) -> Result<Self, PersistentMapRejection> {
        let mut report = Self {
            cursor_heap_reserved_bytes: 0,
            cursor_inline_bytes: size_of::<PersistentMapCursor>(),
            ..Self::default()
        };
        let mut seen_stores = HashSet::<PersistentNestedStoreIdentity>::new();
        let mut seen_fragments = HashSet::<super::UniqueFragmentIdentity>::new();
        let mut seen_hamt_allocations = HashSet::<OtpHamtAllocationIdentity>::new();
        let mut pending = Vec::<&PersistentMapStore>::new();
        report.census_control_inline_bytes = size_of_val(&seen_stores)
            .checked_add(size_of_val(&seen_fragments))
            .and_then(|bytes| bytes.checked_add(size_of_val(&seen_hamt_allocations)))
            .and_then(|bytes| bytes.checked_add(size_of_val(&pending)))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for store in stores {
            let identity = PersistentNestedStoreIdentity::from_store(store);
            if seen_stores.contains(&identity) {
                continue;
            }
            report.before_census_reserve()?;
            seen_stores
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "module literal HAMT census Store identities",
                })?;
            check_transitive_census_payload_accounting(
                &seen_stores,
                &seen_fragments,
                &seen_hamt_allocations,
                &pending,
            )?;
            report.before_census_reserve()?;
            pending
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "module literal HAMT census Store worklist",
                })?;
            check_transitive_census_payload_accounting(
                &seen_stores,
                &seen_fragments,
                &seen_hamt_allocations,
                &pending,
            )?;
            seen_stores.insert(identity);
            pending.push(store);
        }
        while let Some(store) = pending.pop() {
            report.measure_store(
                store,
                &mut seen_stores,
                &mut seen_fragments,
                &mut seen_hamt_allocations,
                &mut pending,
            )?;
        }
        report.finish_transient_accounting(
            &seen_stores,
            &seen_fragments,
            &seen_hamt_allocations,
            &pending,
        )?;
        Ok(report)
    }

    #[cfg(test)]
    fn module_literal_hamt_store_census_report(
        &self,
    ) -> Result<ModuleLiteralHamtStoreCensusReport, PersistentMapRejection> {
        let retained_requested_payload_bytes = usize_u64(
            self.store_count
                .checked_mul(size_of::<PersistentMapStore>())
                .and_then(|bytes| bytes.checked_add(self.node_inline_bytes))
                .and_then(|bytes| {
                    self.entry_allocations
                        .checked_mul(size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>())
                        .and_then(|entries| bytes.checked_add(entries))
                })
                .and_then(|bytes| bytes.checked_add(self.child_slice_bytes))
                .and_then(|bytes| bytes.checked_add(self.collision_slice_bytes))
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        )?
        .checked_add(self.order_lineage_known_payload_bytes)
        .and_then(|bytes| bytes.checked_add(self.fragment_requested_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
        let retained_requested_allocations = usize_u64(self.store_count)?
            .checked_add(usize_u64(self.node_allocations)?)
            .and_then(|count| {
                usize_u64(self.node_slice_allocations)
                    .ok()?
                    .checked_add(count)
            })
            .and_then(|count| usize_u64(self.entry_allocations).ok()?.checked_add(count))
            .and_then(|count| count.checked_add(self.order_lineage_known_allocations))
            .and_then(|count| count.checked_add(self.fragment_requested_allocations))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let transient_census_known_allocations = [
            self.transient_store_identity_capacity,
            self.transient_fragment_identity_capacity,
            self.transient_hamt_identity_capacity,
            self.transient_store_worklist_capacity,
        ]
        .into_iter()
        .try_fold(0_u64, |count, capacity| {
            count
                .checked_add(u64::from(capacity != 0))
                .ok_or(PersistentMapRejection::CounterOverflow)
        })?;
        let simultaneous_known_payload_bytes = retained_requested_payload_bytes
            .checked_add(self.transient_known_payload_bytes)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        Ok(ModuleLiteralHamtStoreCensusReport {
            store_count: self.store_count,
            retained_requested_payload_bytes,
            retained_requested_allocations,
            transient_census_known_payload_bytes: self.transient_known_payload_bytes,
            transient_census_known_allocations,
            simultaneous_known_payload_bytes,
            physical_event_walker_inline_bytes: self.physical_event_walker_inline_bytes,
            census_control_inline_bytes: self.census_control_inline_bytes,
            hash_table_bucket_bytes: self.hash_table_bucket_bytes,
            allocator_header_bytes: self.allocator_header_bytes,
            rss_bytes: None,
        })
    }

    fn before_census_reserve(&mut self) -> Result<(), PersistentMapRejection> {
        let ordinal = self.transient_reserve_attempts;
        #[cfg(test)]
        inject_fault(PersistentMapFault::BeforeTransitiveCensusReserve { ordinal })?;
        self.transient_reserve_attempts = ordinal
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        Ok(())
    }

    fn census_scratch_report(&self) -> PersistentMapCensusScratchReport {
        PersistentMapCensusScratchReport {
            physical_event_walker_inline_bytes: self.physical_event_walker_inline_bytes,
            census_control_inline_bytes: self.census_control_inline_bytes,
            physical_event_visits: self.physical_event_visits,
            skipped_hamt_containers: self.skipped_hamt_containers,
            store_identity_capacity: self.transient_store_identity_capacity,
            fragment_identity_capacity: self.transient_fragment_identity_capacity,
            hamt_identity_capacity: self.transient_hamt_identity_capacity,
            store_worklist_capacity: self.transient_store_worklist_capacity,
            reserve_attempts: self.transient_reserve_attempts,
            known_payload_bytes: self.transient_known_payload_bytes,
            hash_table_bucket_bytes: self.hash_table_bucket_bytes,
            allocator_header_bytes: self.allocator_header_bytes,
            rss_bytes: None,
        }
    }

    fn measure(store: &PersistentMapStore) -> Result<Self, PersistentMapRejection> {
        let mut report = Self {
            cursor_heap_reserved_bytes: 0,
            cursor_inline_bytes: size_of::<PersistentMapCursor>(),
            ..Self::default()
        };
        let mut seen_stores = HashSet::<PersistentNestedStoreIdentity>::new();
        let mut seen_fragments = HashSet::<super::UniqueFragmentIdentity>::new();
        let mut seen_hamt_allocations = HashSet::<OtpHamtAllocationIdentity>::new();
        let mut pending = Vec::<&PersistentMapStore>::new();
        report.census_control_inline_bytes = size_of_val(&seen_stores)
            .checked_add(size_of_val(&seen_fragments))
            .and_then(|bytes| bytes.checked_add(size_of_val(&seen_hamt_allocations)))
            .and_then(|bytes| bytes.checked_add(size_of_val(&pending)))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        report.before_census_reserve()?;
        seen_stores
            .try_reserve(1)
            .map_err(|_| PersistentMapRejection::Storage {
                stage: "persistent observation Store identities",
            })?;
        check_transitive_census_payload_accounting(
            &seen_stores,
            &seen_fragments,
            &seen_hamt_allocations,
            &pending,
        )?;
        seen_stores.insert(PersistentNestedStoreIdentity::from_store(store));
        report.measure_store(
            store,
            &mut seen_stores,
            &mut seen_fragments,
            &mut seen_hamt_allocations,
            &mut pending,
        )?;
        while let Some(store) = pending.pop() {
            report.measure_store(
                store,
                &mut seen_stores,
                &mut seen_fragments,
                &mut seen_hamt_allocations,
                &mut pending,
            )?;
        }
        report.finish_transient_accounting(
            &seen_stores,
            &seen_fragments,
            &seen_hamt_allocations,
            &pending,
        )?;
        Ok(report)
    }

    fn measure_nested_roots<'root>(
        roots: impl IntoIterator<Item = &'root PersistentRoot>,
    ) -> Result<Self, PersistentMapRejection> {
        let mut report = Self::default();
        let mut seen_stores = HashSet::<PersistentNestedStoreIdentity>::new();
        let mut seen_fragments = HashSet::<super::UniqueFragmentIdentity>::new();
        let mut seen_hamt_allocations = HashSet::<OtpHamtAllocationIdentity>::new();
        let mut pending = Vec::<&PersistentMapStore>::new();
        report.census_control_inline_bytes = size_of_val(&seen_stores)
            .checked_add(size_of_val(&seen_fragments))
            .and_then(|bytes| bytes.checked_add(size_of_val(&seen_hamt_allocations)))
            .and_then(|bytes| bytes.checked_add(size_of_val(&pending)))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for root in roots {
            let Some(edge) = root.nested_store_edge() else {
                continue;
            };
            let identity = edge.identity();
            if seen_stores.contains(&identity) {
                continue;
            }
            report.before_census_reserve()?;
            seen_stores
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent materialization Store identities",
                })?;
            check_transitive_census_payload_accounting(
                &seen_stores,
                &seen_fragments,
                &seen_hamt_allocations,
                &pending,
            )?;
            report.before_census_reserve()?;
            pending
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent materialization Store worklist",
                })?;
            check_transitive_census_payload_accounting(
                &seen_stores,
                &seen_fragments,
                &seen_hamt_allocations,
                &pending,
            )?;
            seen_stores.insert(identity);
            pending.push(edge.store());
        }
        while let Some(store) = pending.pop() {
            report.measure_store(
                store,
                &mut seen_stores,
                &mut seen_fragments,
                &mut seen_hamt_allocations,
                &mut pending,
            )?;
        }
        report.finish_transient_accounting(
            &seen_stores,
            &seen_fragments,
            &seen_hamt_allocations,
            &pending,
        )?;
        Ok(report)
    }

    fn finish_transient_accounting(
        &mut self,
        stores: &HashSet<PersistentNestedStoreIdentity>,
        fragments: &HashSet<super::UniqueFragmentIdentity>,
        hamt: &HashSet<OtpHamtAllocationIdentity>,
        pending: &Vec<&PersistentMapStore>,
    ) -> Result<(), PersistentMapRejection> {
        self.transient_store_identity_capacity = stores.capacity();
        self.transient_fragment_identity_capacity = fragments.capacity();
        self.transient_hamt_identity_capacity = hamt.capacity();
        self.transient_store_worklist_capacity = pending.capacity();
        self.transient_known_payload_bytes =
            check_transitive_census_payload_accounting(stores, fragments, hamt, pending)?;
        self.hash_table_bucket_bytes = None;
        self.allocator_header_bytes = None;
        Ok(())
    }

    fn measure_store<'store>(
        &mut self,
        store: &'store PersistentMapStore,
        seen_stores: &mut HashSet<PersistentNestedStoreIdentity>,
        seen_fragments: &mut HashSet<super::UniqueFragmentIdentity>,
        seen_hamt_allocations: &mut HashSet<OtpHamtAllocationIdentity>,
        pending: &mut Vec<&'store PersistentMapStore>,
    ) -> Result<(), PersistentMapRejection> {
        self.store_count = self
            .store_count
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.entries = self
            .entries
            .checked_add(store.len())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        self.vm_domain_arc_edges = self
            .vm_domain_arc_edges
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        match &store.order_lineage {
            PersistentMapOrderLineage::Flat(order) => {
                self.flat_order_lineage_stores = self
                    .flat_order_lineage_stores
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.order_lineage_capacity = self
                    .order_lineage_capacity
                    .checked_add(order.capacity())
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.order_lineage_known_payload_bytes = self
                    .order_lineage_known_payload_bytes
                    .checked_add(payload_bytes(order.capacity(), size_of::<usize>())?)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.order_lineage_known_allocations = self
                    .order_lineage_known_allocations
                    .checked_add(u64::from(order.capacity() != 0))
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
            PersistentMapOrderLineage::HamtDynamic => {
                self.dynamic_order_lineage_stores = self
                    .dynamic_order_lineage_stores
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        }
        let mut depth = 0_usize;
        let mut events = store.map.physical_events();
        self.physical_event_walker_inline_bytes = self
            .physical_event_walker_inline_bytes
            .max(size_of_val(&events));
        while let Some(event) = events.next() {
            self.physical_event_visits = self
                .physical_event_visits
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let allocation_identity = event.allocation_identity();
            match event {
                OtpHamtPhysicalEvent::Empty => {}
                OtpHamtPhysicalEvent::HeadBitmapStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                }
                | OtpHamtPhysicalEvent::HeadArray16Start {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    self.hamt_arc_edges = self
                        .hamt_arc_edges
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    let identity = allocation_identity.expect("node start has allocation identity");
                    if insert_hamt_allocation_identity(
                        self,
                        seen_hamt_allocations,
                        identity,
                        "persistent observation HAMT allocation identities",
                    )? {
                        self.node_allocations = self
                            .node_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_slice_allocations = self
                            .node_slice_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.child_slice_bytes = self
                            .child_slice_bytes
                            .checked_add(child_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_inline_bytes = self
                            .node_inline_bytes
                            .checked_add(node_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.hamt_arc_edges = self
                            .hamt_arc_edges
                            .checked_add(child_count)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                    } else {
                        self.skipped_hamt_containers = self
                            .skipped_hamt_containers
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        events.skip_current_container();
                    }
                    depth = 1;
                    self.maximum_path_depth = self.maximum_path_depth.max(depth);
                }
                OtpHamtPhysicalEvent::BitmapStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    let identity = allocation_identity.expect("node start has allocation identity");
                    if insert_hamt_allocation_identity(
                        self,
                        seen_hamt_allocations,
                        identity,
                        "persistent observation HAMT allocation identities",
                    )? {
                        self.node_allocations = self
                            .node_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_slice_allocations = self
                            .node_slice_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.child_slice_bytes = self
                            .child_slice_bytes
                            .checked_add(child_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_inline_bytes = self
                            .node_inline_bytes
                            .checked_add(node_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.hamt_arc_edges = self
                            .hamt_arc_edges
                            .checked_add(child_count)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                    } else {
                        self.skipped_hamt_containers = self
                            .skipped_hamt_containers
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        events.skip_current_container();
                    }
                    depth = depth
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    self.maximum_path_depth = self.maximum_path_depth.max(depth);
                }
                OtpHamtPhysicalEvent::CollisionStart {
                    len, node_bytes, ..
                } => {
                    self.maximum_collision_width = self.maximum_collision_width.max(len);
                    let identity = allocation_identity.expect("node start has allocation identity");
                    if insert_hamt_allocation_identity(
                        self,
                        seen_hamt_allocations,
                        identity,
                        "persistent observation HAMT allocation identities",
                    )? {
                        self.node_allocations = self
                            .node_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_inline_bytes = self
                            .node_inline_bytes
                            .checked_add(node_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.hamt_arc_edges = self
                            .hamt_arc_edges
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                    } else {
                        self.skipped_hamt_containers = self
                            .skipped_hamt_containers
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart {
                    entry_count,
                    entry_bytes,
                    node_bytes,
                    ..
                } => {
                    let identity = allocation_identity.expect("node start has allocation identity");
                    if insert_hamt_allocation_identity(
                        self,
                        seen_hamt_allocations,
                        identity,
                        "persistent observation HAMT allocation identities",
                    )? {
                        self.node_allocations = self
                            .node_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_slice_allocations = self
                            .node_slice_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_inline_bytes = self
                            .node_inline_bytes
                            .checked_add(node_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.hamt_arc_edges = self
                            .hamt_arc_edges
                            .checked_add(entry_count)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.collision_slice_bytes = self
                            .collision_slice_bytes
                            .checked_add(entry_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                    } else {
                        self.skipped_hamt_containers = self
                            .skipped_hamt_containers
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::CollisionSequenceBranchStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    let identity = allocation_identity.expect("node start has allocation identity");
                    if insert_hamt_allocation_identity(
                        self,
                        seen_hamt_allocations,
                        identity,
                        "persistent observation HAMT allocation identities",
                    )? {
                        self.node_allocations = self
                            .node_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_slice_allocations = self
                            .node_slice_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.node_inline_bytes = self
                            .node_inline_bytes
                            .checked_add(node_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.child_slice_bytes = self
                            .child_slice_bytes
                            .checked_add(child_bytes)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.hamt_arc_edges = self
                            .hamt_arc_edges
                            .checked_add(child_count)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                    } else {
                        self.skipped_hamt_containers = self
                            .skipped_hamt_containers
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        events.skip_current_container();
                    }
                }
                OtpHamtPhysicalEvent::Entry(entry) => {
                    let identity = allocation_identity.expect("entry has allocation identity");
                    if insert_hamt_allocation_identity(
                        self,
                        seen_hamt_allocations,
                        identity,
                        "persistent observation HAMT allocation identities",
                    )? {
                        self.entry_allocations = self
                            .entry_allocations
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.measure_root(entry.key(), seen_stores, seen_fragments, pending)?;
                        self.measure_root(entry.value(), seen_stores, seen_fragments, pending)?;
                    }
                }
                OtpHamtPhysicalEvent::HeadEnd => depth = 0,
                OtpHamtPhysicalEvent::BitmapEnd => {
                    depth = depth.checked_sub(1).ok_or(
                        PersistentMapRejection::InvalidHamtInvariant {
                            message: "physical bitmap depth underflow",
                        },
                    )?;
                }
                OtpHamtPhysicalEvent::CollisionEnd => {}
                OtpHamtPhysicalEvent::CollisionSequenceEnd => {}
            }
        }
        Ok(())
    }

    fn measure_root<'store>(
        &mut self,
        root: &'store PersistentRoot,
        seen_stores: &mut HashSet<PersistentNestedStoreIdentity>,
        seen_fragments: &mut HashSet<super::UniqueFragmentIdentity>,
        pending: &mut Vec<&'store PersistentMapStore>,
    ) -> Result<(), PersistentMapRejection> {
        self.table_value_source_requested_bytes = self
            .table_value_source_requested_bytes
            .checked_add(usize_u64(
                root.retained_persistent_value_source_requested_bytes(),
            )?)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if root.as_inline().is_some() {
            self.inline_roots = self
                .inline_roots
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if root
                .as_inline()
                .is_some_and(|immediate| immediate.as_atom().is_some())
            {
                self.portable_atom_arc_edges = self
                    .portable_atom_arc_edges
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        } else if let Some(edge) = root.nested_store_edge() {
            self.nested_roots = self
                .nested_roots
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.nested_store_arc_edges = self
                .nested_store_arc_edges
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let identity = edge.identity();
            if !seen_stores.contains(&identity) {
                self.before_census_reserve()?;
                seen_stores
                    .try_reserve(1)
                    .map_err(|_| PersistentMapRejection::Storage {
                        stage: "persistent observation Store identities",
                    })?;
                self.before_census_reserve()?;
                pending
                    .try_reserve(1)
                    .map_err(|_| PersistentMapRejection::Storage {
                        stage: "persistent observation Store worklist",
                    })?;
                seen_stores.insert(identity);
                pending.push(edge.store());
            }
        } else {
            self.fragment_roots = self
                .fragment_roots
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            self.fragment_backing_arc_edges = self
                .fragment_backing_arc_edges
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            let identity = root
                .fragment_storage_identity()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if !seen_fragments.contains(&identity) {
                self.before_census_reserve()?;
                seen_fragments
                    .try_reserve(1)
                    .map_err(|_| PersistentMapRejection::Storage {
                        stage: "persistent observation Fragment identities",
                    })?;
                seen_fragments.insert(identity);
                self.unique_fragment_backings = self
                    .unique_fragment_backings
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.fragment_requested_bytes = self
                    .fragment_requested_bytes
                    .checked_add(root.retained_fragment_requested_bytes())
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.fragment_requested_allocations = self
                    .fragment_requested_allocations
                    .checked_add(root.retained_fragment_requested_allocations())
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                let binary =
                    root.retained_binary_lease_observation()
                        .map_err(|error| {
                            match error {
                        super::fragment_lifecycle::FragmentBuildRejection::AccountingOverflow => {
                            PersistentMapRejection::CounterOverflow
                        }
                        _ => PersistentMapRejection::InvalidFragmentProjection,
                    }
                        })?;
                self.binary_lease_retained_words = self
                    .binary_lease_retained_words
                    .checked_add(binary.retained_words)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                self.binary_lease_count = self
                    .binary_lease_count
                    .checked_add(binary.lease_count)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
