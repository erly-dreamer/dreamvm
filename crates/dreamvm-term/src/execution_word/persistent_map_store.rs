//! Detached persistent map for the currently portable root universe.
//!
//! This module is a private production precursor. It owns no process word and
//! exposes no runtime facade. The store admits only portable immediates and
//! sealed local Fragment roots for tuples, native records, dormant Fun values,
//! cons cells, finite floats, canonical bignums, legacy resources, ordinary
//! VM-local and manifest-joined External identities, manifest-joined local
//! MagicRef numeric shells, and validated binary or bit binary windows from one
//! exact VM. Structurally sealed Fragment flat-map and
//! raw-HAMT pair enumerations use the same representation-neutral iterative map
//! engine at any admitted graph depth. A consuming same-VM constructor
//! separately admits a direct nested Store root.
//! Immutable HAMT nodes path-copy across versions while each compound key or
//! value retains an independently retireable Fragment cohort or nested Store
//! edge.

use core::cmp::Ordering;
use core::convert::Infallible;
use core::fmt;
use core::hash::BuildHasherDefault;
use core::hash::{Hash, Hasher};
use core::mem::{align_of, size_of, size_of_val};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, Sign as NumBigIntSign};

use crate::VmIdentityDomain;
use crate::atom_registry;
use crate::otp_hamt::{
    BulkKeySemantics, Entry as OtpHamtEntry, InsertPolicy, KeySemantics, MapKeyHash64,
    MapKeyHasher64, OtpHamtAllocationIdentity, OtpHamtConsumingVisitor, OtpHamtCursor,
    OtpHamtCursorCheckpoint, OtpHamtError, OtpHamtMap, OtpHamtPhysicalEvent, OtpHamtResumeError,
    PreplannedRow, ValueIdentity,
};
use crate::vm_identity::ValidatedLocalIdentityPayload;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
use crate::{FunKind, ResourceRef};

use super::fragment_lifecycle::{
    FragmentHeapCopySource, JoinedFragmentBinarySemanticView,
    JoinedFragmentExternalIdentityNumericRef, JoinedFragmentExternalIdentitySemantic,
    JoinedFragmentLocalMagicIdentityRejection, JoinedFragmentResourceIdentity,
    LocalFragmentBuilding, ModuleLiteralInternalRootRejection, RootResolutionRejection,
};
use super::persistent_map::{
    PersistentFragmentSemanticEdge, PersistentMapPairRoot, PersistentRoot,
    PersistentRootProjection, PortableImmediate,
};
use super::structural_fragment::{
    FragmentBackingV1, FragmentBigIntLimbs, FragmentBigIntSign, FragmentNumericProjection,
    FragmentProjectionRejection, ResolvedFragmentRoot,
};
use super::{
    DecodedFragmentStorageWord, FragmentObjectShape, FragmentStorageWord, FragmentStorageWordError,
    LexicalFconvF64, LexicalFunctionArityArgument, LexicalTermClass, ObjectKind, OtpUtfSizingRole,
    SMALL_MAX, SMALL_MIN, UniqueFragmentIdentity,
};

mod semantic_kernel;
pub(in crate::execution_word) use semantic_kernel::SemanticEquality;
pub(in crate::execution_word) use semantic_kernel::scalar_equal_with;
#[cfg(test)]
use semantic_kernel::semantic_equal_with;

#[cfg(test)]
use super::BINARY_WINDOW_INLINE;

#[derive(Clone, Copy, Default)]
struct FixedMapKeyState;

impl FixedMapKeyState {
    fn build_hasher(self) -> MapKeyHasher64 {
        MapKeyHasher64::new()
    }
}

/// Closed family inventory used by persistent-map admission.
///
/// This enum carries no term or owner. Its exhaustive match keeps the admitted
/// universe explicit without depending on the temporary legacy family bridge.
/// `MagicRef` names the real term family; the live manifest projection still
/// rejects external identity provenance during complete semantic validation,
/// before hashing, comparison, or publication. Flat-map and raw-HAMT pair
/// enumerations use structurally sealed Fragment carriers. One semantic
/// schedule erases their enumeration and insertion order during rebuild; no
/// source HAMT topology is represented or retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapTermFamily {
    Small,
    Atom,
    Nil,
    NonValue,
    Cons,
    BigInt,
    Float,
    Ref,
    MagicRef,
    Fun,
    Port,
    Resource,
    Pid,
    Tuple,
    FlatMap,
    HamtMap,
    Binary,
    BitBinary,
    MatchContext,
    NativeRecord,
}

impl PersistentMapTermFamily {
    const ALL: [Self; 20] = [
        Self::Small,
        Self::Atom,
        Self::Nil,
        Self::NonValue,
        Self::Cons,
        Self::BigInt,
        Self::Float,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::Tuple,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapFamilyAdmission {
    PortableImmediate,
    FragmentScalar,
    FragmentCompound,
    Rejected(PersistentMapDeferredFamily),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentMapDeferredFamily {
    InternalSentinel,
    MatchCursorLease,
}

const fn persistent_map_family_admission(
    family: PersistentMapTermFamily,
) -> PersistentMapFamilyAdmission {
    match family {
        PersistentMapTermFamily::Small
        | PersistentMapTermFamily::Atom
        | PersistentMapTermFamily::Nil => PersistentMapFamilyAdmission::PortableImmediate,
        PersistentMapTermFamily::Cons
        | PersistentMapTermFamily::Fun
        | PersistentMapTermFamily::Tuple
        | PersistentMapTermFamily::NativeRecord
        | PersistentMapTermFamily::FlatMap
        | PersistentMapTermFamily::HamtMap => PersistentMapFamilyAdmission::FragmentCompound,
        PersistentMapTermFamily::NonValue => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::InternalSentinel)
        }
        PersistentMapTermFamily::BigInt
        | PersistentMapTermFamily::Float
        | PersistentMapTermFamily::Resource => PersistentMapFamilyAdmission::FragmentScalar,
        PersistentMapTermFamily::Ref
        | PersistentMapTermFamily::MagicRef
        | PersistentMapTermFamily::Port
        | PersistentMapTermFamily::Pid => PersistentMapFamilyAdmission::FragmentScalar,
        PersistentMapTermFamily::Binary | PersistentMapTermFamily::BitBinary => {
            PersistentMapFamilyAdmission::FragmentScalar
        }
        PersistentMapTermFamily::MatchContext => {
            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::MatchCursorLease)
        }
    }
}

/// Exact failure before publication of a new immutable map version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapRejection {
    ForeignStoreScope,
    ForeignRoot,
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
    CursorDepthExceeded,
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
                .write_str("persistent map semantic source exposed a non-i61 small integer"),
            Self::NonCanonicalBoxedInteger => formatter
                .write_str("persistent map semantic source exposed an i61 integer as a bignum"),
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
            Self::CursorDepthExceeded => {
                formatter.write_str("persistent map cursor exceeded its closed depth bound")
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapFault {
    BeforeExternalLeaseObservation,
    BeforeTransitiveCensusReserve {
        ordinal: usize,
    },
    BeforeKernelMutation,
    BeforeOrderedMaterializationReserve {
        ordinal: usize,
    },
    AfterOrderedMaterializationRootClone {
        cloned: usize,
    },
    BeforeExactCompareReserve {
        ordinal: usize,
    },
    BeforeExactCompareSemantic {
        stage: PersistentMapExactCompareSemanticStage,
    },
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapExactCompareSemanticStage {
    LeftOrder,
    RightOrder,
    Keys,
    Values,
}

#[cfg(test)]
std::thread_local! {
    static ARMED_FAULT: Cell<Option<PersistentMapFault>> = const { Cell::new(None) };
    static SEMANTIC_RESERVE_FAULT: Cell<(Option<usize>, usize)> = const {
        Cell::new((None, 0))
    };
    static LINEAGE_RESERVE_FAULT: Cell<(Option<usize>, usize)> = const {
        Cell::new((None, 0))
    };
    static FORCE_BULK_SEMANTIC_CONTRACT: Cell<bool> = const { Cell::new(false) };
    static PAIR_LATCH_RESERVE_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
fn arm_bulk_semantic_contract_fault() {
    FORCE_BULK_SEMANTIC_CONTRACT.with(|armed| {
        assert!(!armed.replace(true));
    });
}

#[cfg(test)]
pub(super) fn arm_semantic_reserve_fault(ordinal: usize) {
    SEMANTIC_RESERVE_FAULT.with(|control| {
        assert!(control.replace((Some(ordinal), 0)).0.is_none());
    });
}

#[cfg(test)]
pub(super) fn clear_semantic_reserve_fault() -> (bool, usize) {
    SEMANTIC_RESERVE_FAULT.with(|control| {
        let (armed, attempts) = control.replace((None, 0));
        (armed.is_some(), attempts)
    })
}

#[cfg(test)]
fn arm_lineage_reserve_fault(ordinal: usize) {
    LINEAGE_RESERVE_FAULT.with(|control| {
        assert!(control.replace((Some(ordinal), 0)).0.is_none());
    });
}

#[cfg(test)]
fn clear_lineage_reserve_fault() -> (bool, usize) {
    LINEAGE_RESERVE_FAULT.with(|control| {
        let (armed, attempts) = control.replace((None, 0));
        (armed.is_some(), attempts)
    })
}

#[cfg(test)]
fn lineage_reserve_attempt(stage: &'static str) -> Result<(), PersistentMapRejection> {
    LINEAGE_RESERVE_FAULT.with(|control| {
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

#[cfg(test)]
fn record_pair_latch_reserve_attempt() {
    PAIR_LATCH_RESERVE_ATTEMPTS.with(|attempts| {
        attempts.set(attempts.get().saturating_add(1));
    });
}

#[cfg(test)]
fn clear_pair_latch_reserve_attempts() -> usize {
    PAIR_LATCH_RESERVE_ATTEMPTS.with(|attempts| attempts.replace(0))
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

fn reserve_semantic_vec_with_budget<T>(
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

fn reserve_semantic_table_with_budget<K, V, S>(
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
    pub(super) fn prepared(&self) -> &P {
        &self.prepared
    }

    fn new(prepared: P) -> Self {
        Self::with_limit(prepared, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES)
    }

    fn with_limit(prepared: P, configured_known_payload_bytes: usize) -> Self {
        Self {
            prepared,
            budget: SemanticWorkspaceBudget::new(configured_known_payload_bytes),
        }
    }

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
pub(super) fn arm_fault(fault: PersistentMapFault) {
    ARMED_FAULT.with(|armed| {
        assert!(
            armed.replace(Some(fault)).is_none(),
            "persistent map fault already armed"
        );
    });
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
/// Construction revalidates the nonempty, high-nonzero, outside-i61 contract
/// before equality or routing can observe the value. This keeps the adapter
/// allocation-free and prevents source representation from entering key
/// identity.
#[derive(Clone, Copy)]
pub(super) enum CanonicalBigInt<'source> {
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
            return Some(if self.negative() {
                -converted
            } else {
                converted
            });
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

    fn from_validated(payload: ValidatedLocalIdentityPayload) -> Self {
        match payload {
            ValidatedLocalIdentityPayload::Reference { words, len } => Self::Ref { words, len },
            ValidatedLocalIdentityPayload::Port { id } => Self::Port { id },
            ValidatedLocalIdentityPayload::Pid { id, serial } => Self::Pid { id, serial },
        }
    }

    fn reference(words: &[u32]) -> Result<Self, PersistentMapRejection> {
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

    fn hash_numeric_shell<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Ref { .. } => self
                .normalized_reference_words()
                .expect("Ref exposes normalized words")
                .hash(state),
            Self::Port { id } => id.hash(state),
            Self::Pid { id, serial } => {
                serial.hash(state);
                id.hash(state);
            }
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

fn hash_external_numeric_shell<H: Hasher>(
    identity: &JoinedFragmentExternalIdentitySemantic<'_>,
    state: &mut H,
) {
    identity.with_parts(|kind, _, _, numeric| match (kind, numeric) {
        (ObjectKind::Ref, JoinedFragmentExternalIdentityNumericRef::Ref(words)) => {
            normalized_reference_words(words).hash(state);
        }
        (ObjectKind::Port, JoinedFragmentExternalIdentityNumericRef::Port(id)) => id.hash(state),
        (ObjectKind::Pid, JoinedFragmentExternalIdentityNumericRef::Pid { id, serial }) => {
            serial.hash(state);
            id.hash(state);
        }
        _ => unreachable!("ordinary identity kind is closed"),
    });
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
    Nil,
}

/// One live resident identity plus the current local node incarnation needed
/// to compare it with a detached Store's compact local identity shell.
#[derive(Clone)]
pub(super) struct SemanticCanonicalIdentity {
    value: SemanticLocalIdentity,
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
            Self::Borrowed { bit_len, .. } => bit_len,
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
            } => {
                if start >= bit_len {
                    return None;
                }
                let width = u8::try_from((bit_len - start).min(64)).ok()?;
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
        for offset in 0..u64::from(width) {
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

/// Project only the exact bit extent of one semantic binary.
///
/// Writable construction uses this during its sizing pass. No payload byte,
/// owner capability, or storage coordinate crosses the projection boundary.
pub(super) fn lexical_binary_bit_len<Source>(
    source: &Source,
) -> Result<Option<u64>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Binary(binary)) => Some(binary.bit_len()),
        _ => None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(super) fn lexical_push_binary<Source>(
    source: &Source,
    builder: &mut BinaryBuilder,
    size_bits: Option<usize>,
    unit: u32,
) -> Result<Result<u64, BuildError>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Scalar(SemanticScalar::Binary(binary)) = source.root_value()? else {
        return Ok(Err(BuildError::Badarg(ValueFail::Type)));
    };
    Ok(
        builder.push_selected_semantic_bitstring(binary.bit_len(), size_bits, unit, |start| {
            binary.chunk_bits(start)
        }),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(super) fn lexical_push_integer<Source>(
    source: &Source,
    builder: &mut BinaryBuilder,
    num_bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => builder.push_selected_integer_limbs(
            Some(value.value()),
            value.value() < 0,
            0,
            |_| None,
            num_bits,
            flags,
        ),
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => builder
            .push_selected_integer_limbs(
                None,
                value.negative(),
                value.limb_count(),
                |index| value.limb(index),
                num_bits,
                flags,
            ),
        _ => Err(BuildError::Badarg(ValueFail::Type)),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(super) fn lexical_push_float<Source>(
    source: &Source,
    builder: &mut BinaryBuilder,
    num_bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    if !matches!(num_bits, 16 | 32 | 64) {
        return Ok(Err(BuildError::Badarg(ValueFail::Invalid)));
    }
    let value = match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => value.value() as f64,
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => {
            let Some(value) = value.to_f64() else {
                return Ok(Err(BuildError::Badarg(ValueFail::NoFloat)));
            };
            value
        }
        SemanticValue::Scalar(SemanticScalar::Float(value)) => f64::from_bits(value.0),
        _ => return Ok(Err(BuildError::Badarg(ValueFail::Type))),
    };
    Ok(builder.push_selected_float_value(value, num_bits, flags))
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
    fn ptr_eq(self, other: Self) -> bool {
        match (self, other) {
            (Self::Fragment(left), Self::Fragment(right)) => left.ptr_eq(right),
            (Self::Fragment(left), Self::Borrowed(right)) => left.ptr_eq_resource(right),
            (Self::Borrowed(left), Self::Fragment(right)) => right.ptr_eq_resource(left),
            (Self::Borrowed(left), Self::Borrowed(right)) => left.ptr_eq(right),
        }
    }

    fn address(self) -> usize {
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
    match fun.kind {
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
/// oracle so current `Term` behavior cannot silently broaden this closed
/// universe.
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
}

pub(super) fn lexical_term_class<Source>(
    source: &Source,
) -> Result<LexicalTermClass, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(scalar) => match scalar {
            SemanticScalar::Small(_) | SemanticScalar::BigInt(_) => LexicalTermClass::Integer,
            SemanticScalar::Float(_) => LexicalTermClass::Float,
            SemanticScalar::Atom(_) => LexicalTermClass::Atom,
            SemanticScalar::LocalIdentity(identity) => match identity {
                SemanticLocalIdentity::Ref { .. } => LexicalTermClass::Reference,
                SemanticLocalIdentity::Port { .. } => LexicalTermClass::Port,
                SemanticLocalIdentity::Pid { .. } => LexicalTermClass::Pid,
            },
            SemanticScalar::ExternalIdentity(identity) => match identity.kind() {
                ObjectKind::Ref => LexicalTermClass::Reference,
                ObjectKind::Port => LexicalTermClass::Port,
                ObjectKind::Pid => LexicalTermClass::Pid,
                _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
            },
            SemanticScalar::CanonicalIdentity(identity) => match identity.value {
                SemanticLocalIdentity::Ref { .. } => LexicalTermClass::Reference,
                SemanticLocalIdentity::Port { .. } => LexicalTermClass::Port,
                SemanticLocalIdentity::Pid { .. } => LexicalTermClass::Pid,
            },
            SemanticScalar::Resource(_) => LexicalTermClass::Resource,
            SemanticScalar::Binary(binary) => LexicalTermClass::Binary {
                bit_len: binary.bit_len(),
            },
            SemanticScalar::Nil => LexicalTermClass::Nil,
        },
        SemanticValue::Object(object) => match source.object_header(object)? {
            SemanticObjectHeader::FunLocal { .. } | SemanticObjectHeader::FunExternal { .. } => {
                LexicalTermClass::Function
            }
            SemanticObjectHeader::Tuple { arity } => LexicalTermClass::Tuple { arity },
            SemanticObjectHeader::NativeRecord { field_count, .. } => {
                LexicalTermClass::NativeRecord {
                    fields: field_count,
                }
            }
            SemanticObjectHeader::Cons => LexicalTermClass::ListCell,
            SemanticObjectHeader::Map { pair_count, .. } => {
                LexicalTermClass::Map { pairs: pair_count }
            }
        },
    })
}

pub(super) fn lexical_otp_utf_sizing_role<Source>(
    source: &Source,
) -> Result<OtpUtfSizingRole, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let scalar = match source.root_value()? {
        SemanticValue::Scalar(scalar) => scalar,
        SemanticValue::Object(_) => return Ok(OtpUtfSizingRole::High),
    };
    Ok(match scalar {
        SemanticScalar::Small(value) => OtpUtfSizingRole::Small(value.value()),
        SemanticScalar::Atom(name) => OtpUtfSizingRole::Atom(
            Atom::from_utf8(name.as_bytes())
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
        ),
        SemanticScalar::Nil => OtpUtfSizingRole::Nil,
        SemanticScalar::LocalIdentity(identity) => match identity {
            SemanticLocalIdentity::Pid { id, serial } => {
                OtpUtfSizingRole::InternalPid { id, serial }
            }
            SemanticLocalIdentity::Port { id } => OtpUtfSizingRole::InternalPort { id },
            SemanticLocalIdentity::Ref { .. } => OtpUtfSizingRole::High,
        },
        SemanticScalar::CanonicalIdentity(identity) if identity.internal => match identity.value {
            SemanticLocalIdentity::Pid { id, serial } => {
                OtpUtfSizingRole::InternalPid { id, serial }
            }
            SemanticLocalIdentity::Port { id } => OtpUtfSizingRole::InternalPort { id },
            SemanticLocalIdentity::Ref { .. } => OtpUtfSizingRole::High,
        },
        SemanticScalar::BigInt(_)
        | SemanticScalar::Float(_)
        | SemanticScalar::ExternalIdentity(_)
        | SemanticScalar::CanonicalIdentity(_)
        | SemanticScalar::Resource(_)
        | SemanticScalar::Binary(_) => OtpUtfSizingRole::High,
    })
}

/// Project one atom-keyed map value into the scalar families needed by a
/// bounded lexical admission parser.
///
/// Map fields are stored as every key followed by every value. The caller
/// supplies a hard pair limit before this helper inspects a key, so a
/// purpose-specific admission path cannot turn an arbitrary caller map into
/// unbounded scheduler work. `Some((Some(atom), None))` is an atom value,
/// `Some((None, Some(small)))` is a small integer, and
/// `Some((None, None))` is every other value family. `None` means the source
/// is not a map, exceeds the bound, or has no exact atom key.
pub(super) fn lexical_atom_map_scalar<Source>(
    source: &Source,
    key: &str,
    pair_limit: usize,
) -> Result<Option<(Option<Atom>, Option<i64>)>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Object(map) = source.root_value()? else {
        return Ok(None);
    };
    let SemanticObjectHeader::Map { pair_count, .. } = source.object_header(map)? else {
        return Ok(None);
    };
    if pair_count > pair_limit {
        return Ok(None);
    }
    for index in 0..pair_count {
        let matches = matches!(
            source.object_field_value(map, index)?,
            SemanticValue::Scalar(SemanticScalar::Atom(candidate)) if candidate == key
        );
        if !matches {
            continue;
        }
        return Ok(Some(
            match source.object_field_value(map, pair_count + index)? {
                SemanticValue::Scalar(SemanticScalar::Atom(value)) => (
                    Some(
                        Atom::from_utf8(value.as_bytes())
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                    ),
                    None,
                ),
                SemanticValue::Scalar(SemanticScalar::Small(value)) => (None, Some(value.value())),
                _ => (None, None),
            },
        ));
    }
    Ok(None)
}

pub(super) fn lexical_is_tagged_tuple<Source>(
    source: &Source,
    expected_arity: usize,
    expected_tag: &str,
) -> Result<bool, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Object(object) = source.root_value()? else {
        return Ok(false);
    };
    let SemanticObjectHeader::Tuple { arity } = source.object_header(object)? else {
        return Ok(false);
    };
    if arity != expected_arity || arity == 0 {
        return Ok(false);
    }
    Ok(matches!(
        source.object_field_value(object, 0)?,
        SemanticValue::Scalar(SemanticScalar::Atom(tag)) if tag == expected_tag
    ))
}

pub(super) fn lexical_exact_f64<Source>(
    source: &Source,
) -> Result<Option<f64>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Float(value)) => Some(f64::from_bits(value.0)),
        _ => None,
    })
}

pub(super) fn lexical_fconv_f64<Source>(
    source: &Source,
) -> Result<LexicalFconvF64, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) => {
            LexicalFconvF64::Value(value.value() as f64)
        }
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) => value
            .to_f64()
            .map_or(LexicalFconvF64::Badarith, LexicalFconvF64::Value),
        SemanticValue::Scalar(SemanticScalar::Float(value)) => {
            LexicalFconvF64::Value(f64::from_bits(value.0))
        }
        _ => LexicalFconvF64::Badarith,
    })
}

pub(super) fn lexical_callable_arity<Source>(
    source: &Source,
) -> Result<Option<u32>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let SemanticValue::Object(object) = source.root_value()? else {
        return Ok(None);
    };
    Ok(match source.object_header(object)? {
        SemanticObjectHeader::FunLocal { arity, .. }
        | SemanticObjectHeader::FunExternal { arity, .. } => Some(arity),
        _ => None,
    })
}

pub(super) fn lexical_function_arity_argument<Source>(
    source: &Source,
) -> Result<LexicalFunctionArityArgument, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    Ok(match source.root_value()? {
        SemanticValue::Scalar(SemanticScalar::Small(value)) if value.value() >= 0 => {
            u32::try_from(value.value()).map_or(
                LexicalFunctionArityArgument::NeverMatches,
                LexicalFunctionArityArgument::Exact,
            )
        }
        SemanticValue::Scalar(SemanticScalar::BigInt(value)) if !value.negative() => {
            if value.limb_count() == 1 {
                value
                    .limb(0)
                    .and_then(|limb| u32::try_from(limb).ok())
                    .map_or(
                        LexicalFunctionArityArgument::NeverMatches,
                        LexicalFunctionArityArgument::Exact,
                    )
            } else {
                LexicalFunctionArityArgument::NeverMatches
            }
        }
        SemanticValue::Scalar(SemanticScalar::Small(_) | SemanticScalar::BigInt(_)) => {
            LexicalFunctionArityArgument::Invalid
        }
        _ => LexicalFunctionArityArgument::Invalid,
    })
}

fn immediate_value<Object>(immediate: &PortableImmediate) -> SemanticValue<'_, Object> {
    if let Some(value) = immediate.as_small() {
        SemanticValue::Scalar(SemanticScalar::Small(
            CanonicalSmall::new(value).expect("PortableImmediate small is canonical i61"),
        ))
    } else if let Some(atom) = immediate.as_atom() {
        SemanticValue::Scalar(SemanticScalar::Atom(atom.as_str()))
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
    transient_sort_scratch_capacity: usize,
    transient_validation_task_capacity: usize,
    transient_validation_digest_capacity: usize,
    transient_validation_memo_capacity: usize,
    transient_validation_seen_capacity: usize,
    transient_known_payload_bytes: u64,
    simultaneous_peak_known_payload_bytes: u64,
    hash_table_bucket_bytes: Option<u64>,
    allocator_header_bytes: Option<u64>,
    rss_bytes: Option<u64>,
}

/// One consumer-validated semantic schedule for every reachable Fragment map
/// in one exact backing. The plan owns only object loci and pair indices. It
/// retains no Fragment, manifest, Store, lease, or payload owner.
pub(super) struct CanonicalFragmentMapSchedule {
    identity: UniqueFragmentIdentity,
    maps: Box<[ResolvedFragmentRoot]>,
    map_indices: SemanticTable<ResolvedFragmentRoot, usize>,
    orders: Box<[CanonicalFragmentMapOrder]>,
    pair_indices: Box<[usize]>,
    postorder: Box<[usize]>,
    report: CanonicalFragmentMapScheduleReport,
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

pub(super) struct ModuleLiteralMapLineage {
    identity: UniqueFragmentIdentity,
    declared_root_count: usize,
    public_root_count: usize,
    maps: Box<[ModuleLiteralMapLineageEntry]>,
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
    pub(super) fn report(&self) -> CanonicalFragmentMapScheduleReport {
        self.report
    }

    pub(super) fn belongs_to(&self, identity: UniqueFragmentIdentity) -> bool {
        self.identity == identity
    }

    pub(super) fn requires_module_literal_lineage(&self) -> bool {
        !self.maps.is_empty()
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
                flat_pair_indices.extend_from_slice(
                    self.pair_indices
                        .get(order.order_start..end)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                );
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
            for pair in 0..projection.pair_count() {
                let (key, value) = projection
                    .pair(pair)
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
                        | DecodedFragmentStorageWord::Nil => {}
                        DecodedFragmentStorageWord::Header(_) => {
                            return Err(PersistentMapRejection::InvalidFragmentWord);
                        }
                    }
                }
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

    pub(super) fn ordered_copy_pair(
        &self,
        source: &FragmentHeapCopySource,
        object: ResolvedFragmentRoot,
        index: usize,
    ) -> Result<(FragmentStorageWord, FragmentStorageWord), PersistentMapRejection> {
        self.ordered_pair(source, object, index)
    }
}

impl CanonicalFragmentMapScheduleReport {
    pub(super) const fn retained_known_payload_bytes(self) -> u64 {
        self.retained_known_payload_bytes
    }

    pub(super) const fn retained_known_allocations(self) -> u64 {
        self.retained_known_allocations
    }
}

#[cfg(test)]
impl CanonicalFragmentMapScheduleReport {
    pub(super) const fn schedule_inline_bytes(self) -> usize {
        self.schedule_inline_bytes
    }

    pub(super) const fn builder_control_inline_bytes(self) -> usize {
        self.builder_control_inline_bytes
    }

    pub(super) const fn map_count(self) -> usize {
        self.map_count
    }

    pub(super) const fn pair_count(self) -> usize {
        self.pair_count
    }

    pub(super) const fn simultaneous_peak_known_payload_bytes(self) -> u64 {
        self.simultaneous_peak_known_payload_bytes
    }

    pub(super) const fn builder_map_capacity(self) -> usize {
        self.builder_map_capacity
    }

    pub(super) const fn transient_validation_task_capacity(self) -> usize {
        self.transient_validation_task_capacity
    }

    pub(super) const fn transient_validation_digest_capacity(self) -> usize {
        self.transient_validation_digest_capacity
    }

    pub(super) const fn transient_validation_memo_capacity(self) -> usize {
        self.transient_validation_memo_capacity
    }

    pub(super) const fn unavailable_axes_are_explicit(self) -> bool {
        self.hash_table_bucket_bytes.is_none()
            && self.allocator_header_bytes.is_none()
            && self.rss_bytes.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FragmentPlanObject {
    Object(ResolvedFragmentRoot),
    Map(usize),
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
    plan: &'owner CanonicalFragmentMapSchedule,
    root: FragmentPlanRoot,
}

impl<'owner, Owner> FragmentMapSemanticSource<'owner, Owner>
where
    Owner: FragmentSemanticOwner,
{
    fn new(
        owner: &'owner Owner,
        plan: &'owner CanonicalFragmentMapSchedule,
        root: FragmentPlanRoot,
    ) -> Result<Self, PersistentMapRejection> {
        if owner.fragment_identity() != plan.identity {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        Ok(Self { owner, plan, root })
    }

    fn object_value(
        &self,
        object: ResolvedFragmentRoot,
    ) -> Result<SemanticValue<'_, FragmentPlanObject>, PersistentMapRejection> {
        if matches!(
            object.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) {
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
            FragmentPlanObject::Map(map) => {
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
                let physical_pair = *self
                    .plan
                    .pair_indices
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
}

enum FragmentSemanticValidationTask<'source> {
    Value(SemanticValue<'source, FragmentPlanObject>),
    Finish(FragmentPlanObject),
}

fn validate_fragment_semantic_roots<'source, Owner>(
    source: &'source FragmentMapSemanticSource<'source, Owner>,
    roots: &[ResolvedFragmentRoot],
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<SemanticWork, PersistentMapRejection>
where
    Owner: FragmentSemanticOwner,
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
    for &root in roots.iter().rev() {
        tasks.push(FragmentSemanticValidationTask::Value(
            source.value_for_root(FragmentPlanRoot::Object(root))?,
        ));
    }
    let mut seen = SemanticTable::<FragmentPlanObject, EqualityVisit>::default();
    let mut task_peak = tasks.len();
    let mut seen_peak = 0_usize;
    let mut work = SemanticWork::default();
    while let Some(task) = tasks.pop() {
        match task {
            FragmentSemanticValidationTask::Finish(object) => {
                seen.insert(object, EqualityVisit::Done);
            }
            FragmentSemanticValidationTask::Value(SemanticValue::Scalar(_)) => {
                work.exact_comparisons = work
                    .exact_comparisons
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
            FragmentSemanticValidationTask::Value(SemanticValue::Object(object)) => {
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
                tasks.push(FragmentSemanticValidationTask::Finish(object));
                for index in (0..field_count).rev() {
                    tasks.push(FragmentSemanticValidationTask::Value(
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
        size_of::<FragmentSemanticValidationTask<'_>>(),
    )?
    .checked_add(payload_bytes(
        seen.capacity(),
        size_of::<(FragmentPlanObject, EqualityVisit)>(),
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

struct PreparedSemanticSource<'source> {
    root: PreparedSemanticRoot<'source>,
    fragment_edges: &'source [PersistentFragmentSemanticEdge],
    fragment_edge_indices: &'source SemanticTable<UniqueFragmentIdentity, usize>,
    fragment_owner_schedule_indices: &'source [Option<usize>],
    fragment_schedules: &'source [CanonicalFragmentMapSchedule],
    fragment_map_store_overrides:
        &'source SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
    nested_stores: &'source [PersistentNestedStoreEdge],
    nested_store_indices: &'source SemanticTable<PersistentNestedStoreIdentity, usize>,
    nested_orders: &'source [Option<NestedMapOrder>],
    nested_entry_checkpoints: &'source [OtpHamtCursorCheckpoint],
    nested_order_indices: &'source [usize],
}

impl<'source> PreparedSemanticSource<'source> {
    fn fragment_edge(
        &self,
        owner: SemanticFragmentOwnerLocus,
    ) -> Result<&'source PersistentFragmentSemanticEdge, PersistentMapRejection> {
        self.fragment_edges
            .get(owner.0)
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)
    }

    fn fragment_plan(
        &self,
        owner: SemanticFragmentOwnerLocus,
    ) -> Result<&'source CanonicalFragmentMapSchedule, PersistentMapRejection> {
        let schedule = self
            .fragment_owner_schedule_indices
            .get(owner.0)
            .copied()
            .flatten()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        let plan = self
            .fragment_schedules
            .get(schedule)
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
                .get(&(owner, object))
                .copied()
            {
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

    fn nested_order(&self, store: usize) -> Result<NestedMapOrder, PersistentMapRejection> {
        self.nested_orders
            .get(store)
            .and_then(|order| *order)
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
        let physical = *self
            .nested_order_indices
            .get(order.order_start + index)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map physical index is absent",
            })?;
        let checkpoint = *self
            .nested_entry_checkpoints
            .get(order.checkpoint_start + physical)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "prepared semantic Store map checkpoint is absent",
            })?;
        let edge =
            self.nested_stores
                .get(store)
                .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                    message: "prepared semantic Store map owner is absent",
                })?;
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
                    .copied()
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
                Ok(SemanticValue::Object(PreparedSemanticObject::Map(
                    SemanticMapLocation::Store(store),
                )))
            }
        }
    }

    fn root_value_borrowed(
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

    fn object_header_borrowed(
        &self,
        object: PreparedSemanticObject,
    ) -> Result<SemanticObjectHeader<'source>, PersistentMapRejection> {
        match object {
            PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => {
                let len = self.nested_order(store)?.len;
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

    fn native_record_field_name_borrowed(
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

    fn object_field_value_borrowed(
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
                    DecodedFragmentStorageWord::Nil => {
                        Ok(PersistentMapPairRoot::Inline(PortableImmediate::nil()))
                    }
                    DecodedFragmentStorageWord::Local(reference) => {
                        let resolved = self
                            .fragment_edge(owner)?
                            .fragment_backing()?
                            .resolve_reference(reference)?;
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

    fn backing(&self) -> Result<&FragmentBackingV1, PersistentMapRejection> {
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
    ) -> Result<SemanticValue<'_, ResolvedFragmentRoot>, PersistentMapRejection> {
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
        (SemanticScalar::Nil, SemanticScalar::Nil) => true,
        _ => false,
    }
}

fn compare_object_headers<Left, Right>(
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

#[derive(Clone, Copy)]
enum SemanticHashHeader {
    Fun(u64),
    Tuple,
    NativeRecord(u64),
    Cons,
    Map(usize),
}

fn hash_object_header<Source>(
    routing: &FixedMapKeyState,
    source: &Source,
    object: Source::Object,
    header: SemanticObjectHeader<'_>,
    work: &mut SemanticWork,
) -> Result<SemanticHashHeader, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    match header {
        SemanticObjectHeader::FunLocal {
            module,
            index,
            old_uniq,
            arity: _,
            env_count,
        } => {
            let mut hasher = routing.build_hasher();
            0_u8.hash(&mut hasher);
            module.hash(&mut hasher);
            index.hash(&mut hasher);
            old_uniq.hash(&mut hasher);
            env_count.hash(&mut hasher);
            work.mixer_finishes = work
                .mixer_finishes
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            Ok(SemanticHashHeader::Fun(hasher.finish()))
        }
        SemanticObjectHeader::FunExternal {
            module,
            function,
            arity,
        } => {
            let mut hasher = routing.build_hasher();
            1_u8.hash(&mut hasher);
            module.hash(&mut hasher);
            function.hash(&mut hasher);
            arity.hash(&mut hasher);
            work.mixer_finishes = work
                .mixer_finishes
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            Ok(SemanticHashHeader::Fun(hasher.finish()))
        }
        SemanticObjectHeader::Tuple { .. } => Ok(SemanticHashHeader::Tuple),
        SemanticObjectHeader::Cons => Ok(SemanticHashHeader::Cons),
        SemanticObjectHeader::Map { pair_count, .. } => Ok(SemanticHashHeader::Map(pair_count)),
        SemanticObjectHeader::NativeRecord {
            module,
            name,
            is_exported,
            field_count,
        } => {
            let mut hasher = routing.build_hasher();
            module.hash(&mut hasher);
            name.hash(&mut hasher);
            is_exported.hash(&mut hasher);
            field_count.hash(&mut hasher);
            for index in 0..field_count {
                source
                    .native_record_field_name(object, index)?
                    .hash(&mut hasher);
            }
            work.mixer_finishes = work
                .mixer_finishes
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            Ok(SemanticHashHeader::NativeRecord(hasher.finish()))
        }
    }
}

fn finish_semantic_object_hash(
    routing: &FixedMapKeyState,
    header: SemanticHashHeader,
    children: &[u64],
    work: &mut SemanticWork,
) -> Result<u64, PersistentMapRejection> {
    let mut hasher = routing.build_hasher();
    match header {
        SemanticHashHeader::Fun(metadata) => {
            8_u8.hash(&mut hasher);
            metadata.hash(&mut hasher);
            for digest in children {
                digest.hash(&mut hasher);
            }
        }
        SemanticHashHeader::Tuple => {
            5_u8.hash(&mut hasher);
            children.len().hash(&mut hasher);
            for digest in children {
                digest.hash(&mut hasher);
            }
        }
        SemanticHashHeader::Cons => {
            6_u8.hash(&mut hasher);
            children.len().hash(&mut hasher);
            for digest in children {
                digest.hash(&mut hasher);
            }
        }
        SemanticHashHeader::NativeRecord(metadata) => {
            7_u8.hash(&mut hasher);
            metadata.hash(&mut hasher);
            children.len().hash(&mut hasher);
            for digest in children {
                digest.hash(&mut hasher);
            }
        }
        SemanticHashHeader::Map(pair_count) => {
            if children.len()
                != pair_count
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?
            {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            let mut unordered = 0_u64;
            for pair in children.chunks_exact(2) {
                let mut pair_hasher = routing.build_hasher();
                11_u8.hash(&mut pair_hasher);
                pair[0].hash(&mut pair_hasher);
                pair[1].hash(&mut pair_hasher);
                unordered ^= pair_hasher.finish();
            }
            work.mixer_finishes = work
                .mixer_finishes
                .checked_add(
                    u64::try_from(pair_count)
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            10_u8.hash(&mut hasher);
            pair_count.hash(&mut hasher);
            unordered.hash(&mut hasher);
        }
    }
    work.mixer_finishes = work
        .mixer_finishes
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok(hasher.finish())
}

fn hash_scalar(
    routing: &FixedMapKeyState,
    scalar: &SemanticScalar<'_>,
    work: &mut SemanticWork,
) -> Result<u64, PersistentMapRejection> {
    let mut hasher = routing.build_hasher();
    match scalar {
        SemanticScalar::Small(value) => {
            0_u8.hash(&mut hasher);
            value.value().hash(&mut hasher);
        }
        SemanticScalar::BigInt(value) => {
            1_u8.hash(&mut hasher);
            value.hash(&mut hasher);
        }
        SemanticScalar::Float(value) => {
            2_u8.hash(&mut hasher);
            value.hash(&mut hasher);
        }
        SemanticScalar::Atom(name) => {
            3_u8.hash(&mut hasher);
            name.hash(&mut hasher);
        }
        SemanticScalar::LocalIdentity(identity) => {
            match identity {
                SemanticLocalIdentity::Ref { .. } => 5_u8,
                SemanticLocalIdentity::Port { .. } => 6_u8,
                SemanticLocalIdentity::Pid { .. } => 7_u8,
            }
            .hash(&mut hasher);
            identity.hash_numeric_shell(&mut hasher);
        }
        SemanticScalar::ExternalIdentity(identity) => {
            match identity.kind() {
                ObjectKind::Ref => 5_u8,
                ObjectKind::Port => 6_u8,
                ObjectKind::Pid => 7_u8,
                _ => unreachable!("ordinary identity kind is closed"),
            }
            .hash(&mut hasher);
            hash_external_numeric_shell(identity, &mut hasher);
        }
        SemanticScalar::CanonicalIdentity(identity) => {
            match identity.value {
                SemanticLocalIdentity::Ref { .. } => 5_u8,
                SemanticLocalIdentity::Port { .. } => 6_u8,
                SemanticLocalIdentity::Pid { .. } => 7_u8,
            }
            .hash(&mut hasher);
            identity.value.hash_numeric_shell(&mut hasher);
        }
        SemanticScalar::Resource(resource) => {
            8_u8.hash(&mut hasher);
            resource.address().hash(&mut hasher);
        }
        SemanticScalar::Binary(binary) => {
            9_u8.hash(&mut hasher);
            binary.bit_len().hash(&mut hasher);
            let mut start = 0_u64;
            while let Some((chunk, width)) = binary.chunk_bits(start) {
                chunk.hash(&mut hasher);
                width.hash(&mut hasher);
                start = start
                    .checked_add(u64::from(width))
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            }
        }
        SemanticScalar::Nil => 4_u8.hash(&mut hasher),
    }
    work.mixer_finishes = work
        .mixer_finishes
        .checked_add(1)
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    Ok(hasher.finish())
}

#[derive(Clone, Copy)]
enum HashMemo {
    Visiting,
    Done(u64),
}

enum HashTask<Object> {
    Object(Object),
    Field {
        object: Object,
        index: usize,
    },
    Finish {
        object: Object,
        header: SemanticHashHeader,
        arity: usize,
    },
}

struct SemanticHashScratch<'budget, Object> {
    tasks: Vec<HashTask<Object>>,
    digests: Vec<u64>,
    memo: HashMap<Object, HashMemo>,
    budget: SemanticWorkspaceScratchBudget<'budget>,
}

impl<'budget, Object> SemanticHashScratch<'budget, Object>
where
    Object: Copy + Eq + Hash,
{
    fn new(budget: SemanticWorkspaceScratchBudget<'budget>) -> Self {
        Self {
            tasks: Vec::new(),
            digests: Vec::new(),
            memo: HashMap::new(),
            budget,
        }
    }

    fn reserve_tasks(
        &mut self,
        additional: usize,
        exact: bool,
    ) -> Result<(), PersistentMapRejection> {
        self.budget.reserve_vec(
            &mut self.tasks,
            additional,
            exact,
            "exact semantic hash tasks",
        )
    }

    fn reserve_digests(&mut self, additional: usize) -> Result<(), PersistentMapRejection> {
        self.budget.reserve_vec(
            &mut self.digests,
            additional,
            true,
            "exact semantic hash digests",
        )
    }

    fn reserve_memo(&mut self, additional: usize) -> Result<(), PersistentMapRejection> {
        self.budget
            .reserve_table(&mut self.memo, additional, "exact semantic hash memo")
    }
}

fn record_hash_scratch<Object>(
    work: &mut SemanticWork,
    tasks: &Vec<HashTask<Object>>,
    task_peak_len: usize,
    digests: &Vec<u64>,
    digest_peak_len: usize,
    memo: &HashMap<Object, HashMemo>,
    memo_peak_len: usize,
) -> Result<(), PersistentMapRejection> {
    work.task_peak_len = usize_u64(task_peak_len)?;
    work.task_capacity = usize_u64(tasks.capacity())?;
    work.digest_peak_len = usize_u64(digest_peak_len)?;
    work.digest_capacity = usize_u64(digests.capacity())?;
    work.memo_peak_len = usize_u64(memo_peak_len)?;
    work.memo_capacity = usize_u64(memo.capacity())?;
    let task_bytes = payload_bytes(tasks.capacity(), size_of::<HashTask<Object>>())?;
    let digest_bytes = payload_bytes(digests.capacity(), size_of::<u64>())?;
    let memo_bytes = payload_bytes(memo.capacity(), size_of::<(Object, HashMemo)>())?;
    work.scratch_peak_known_payload_bytes = task_bytes
        .checked_add(digest_bytes)
        .and_then(|bytes| bytes.checked_add(memo_bytes))
        .ok_or(PersistentMapRejection::CounterOverflow)?;
    work.hash_table_bucket_layout_unavailable = true;
    work.allocator_header_bytes_unavailable = true;
    Ok(())
}

enum EqualityTask<'left, 'right, LeftObject, RightObject> {
    Values(
        SemanticValue<'left, LeftObject>,
        SemanticValue<'right, RightObject>,
    ),
    Finish(LeftObject, RightObject),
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
    seen: &HashMap<(LeftObject, RightObject), EqualityVisit>,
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
        size_of::<((LeftObject, RightObject), EqualityVisit)>(),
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
    let mut work = SemanticWork::default();
    let root = source.root_value()?;
    let SemanticValue::Object(root) = root else {
        let SemanticValue::Scalar(scalar) = root else {
            unreachable!()
        };
        return Ok((hash_scalar(routing, &scalar, &mut work)?, work));
    };
    let mut scratch = SemanticHashScratch::<Source::Object>::new(budget.scratch());
    scratch.reserve_tasks(1, true)?;
    scratch.tasks.push(HashTask::Object(root));
    let mut task_peak_len = scratch.tasks.len();
    let mut digest_peak_len = 0;
    let mut memo_peak_len = 0;

    while let Some(task) = scratch.tasks.pop() {
        match task {
            HashTask::Object(object) => {
                match scratch.memo.get(&object).copied() {
                    Some(HashMemo::Visiting) => {
                        return Err(PersistentMapRejection::CyclicFragmentGraph);
                    }
                    Some(HashMemo::Done(digest)) => {
                        scratch.reserve_digests(1)?;
                        scratch.digests.push(digest);
                        continue;
                    }
                    None => {}
                }
                scratch.reserve_memo(1)?;
                scratch.memo.insert(object, HashMemo::Visiting);
                let object_header = source.object_header(object)?;
                let arity = object_header.value_count();
                work.maximum_object_arity = work.maximum_object_arity.max(usize_u64(arity)?);
                let header = hash_object_header(routing, source, object, object_header, &mut work)?;
                work.object_visits = work
                    .object_visits
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                work.field_visits = work
                    .field_visits
                    .checked_add(
                        u64::try_from(arity)
                            .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                    )
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                scratch.reserve_tasks(
                    arity
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    false,
                )?;
                scratch.tasks.push(HashTask::Finish {
                    object,
                    header,
                    arity,
                });
                match object_header {
                    SemanticObjectHeader::Map { pair_count, .. } => {
                        for index in (0..pair_count).rev() {
                            scratch.tasks.push(HashTask::Field {
                                object,
                                index: pair_count + index,
                            });
                            scratch.tasks.push(HashTask::Field { object, index });
                        }
                    }
                    _ => scratch.tasks.extend(
                        (0..arity)
                            .rev()
                            .map(|index| HashTask::Field { object, index }),
                    ),
                }
            }
            HashTask::Field { object, index } => match source.object_field_value(object, index)? {
                SemanticValue::Scalar(scalar) => {
                    scratch.reserve_digests(1)?;
                    scratch
                        .digests
                        .push(hash_scalar(routing, &scalar, &mut work)?);
                }
                SemanticValue::Object(object) => {
                    scratch.reserve_tasks(1, true)?;
                    scratch.tasks.push(HashTask::Object(object));
                }
            },
            HashTask::Finish {
                object,
                header,
                arity,
            } => {
                let first = scratch
                    .digests
                    .len()
                    .checked_sub(arity)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let digest = finish_semantic_object_hash(
                    routing,
                    header,
                    &scratch.digests[first..],
                    &mut work,
                )?;
                scratch.digests.truncate(first);
                scratch.memo.insert(object, HashMemo::Done(digest));
                scratch.reserve_digests(1)?;
                scratch.digests.push(digest);
            }
        }
        task_peak_len = task_peak_len.max(scratch.tasks.len());
        digest_peak_len = digest_peak_len.max(scratch.digests.len());
        memo_peak_len = memo_peak_len.max(scratch.memo.len());
    }

    if scratch.digests.len() != 1 {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    record_hash_scratch(
        &mut work,
        &scratch.tasks,
        task_peak_len,
        &scratch.digests,
        digest_peak_len,
        &scratch.memo,
        memo_peak_len,
    )?;
    Ok((scratch.digests[0], work))
}

#[cfg(test)]
fn exact_semantic_hash_with_limit<Source>(
    routing: &FixedMapKeyState,
    source: &Source,
    configured_known_payload_bytes: usize,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let mut operation =
        PreparedSemanticOperation::with_limit((routing, source), configured_known_payload_bytes);
    exact_semantic_hash_prepared(&mut operation)
}

pub(in crate::execution_word) fn semantic_hash_with<Source>(
    source: &Source,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    exact_semantic_hash(&FixedMapKeyState, source)
}

pub(in crate::execution_word) fn semantic_hash_prepared_operation<Source>(
    operation: &PreparedSemanticOperation<Source>,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    exact_semantic_hash_using_budget(&FixedMapKeyState, &operation.prepared, &operation.budget)
}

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

#[cfg(test)]
fn semantic_hash(
    routing: &FixedMapKeyState,
    root: &PersistentRoot,
) -> Result<(u64, SemanticWork), PersistentMapRejection> {
    exact_semantic_hash(routing, &PersistentRootSemanticSource::new(root)?)
}

#[cfg(test)]
fn exact_semantic_equal<Left, Right>(
    left_source: &Left,
    right_source: &Right,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    semantic_equal_with(left_source, right_source, SemanticEquality::Exact)
}

#[cfg(test)]
fn semantic_equal(
    left: &PersistentRoot,
    right: &PersistentRoot,
) -> Result<(bool, SemanticWork), PersistentMapRejection> {
    exact_semantic_equal(
        &PersistentRootSemanticSource::new(left)?,
        &PersistentRootSemanticSource::new(right)?,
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

pub(in crate::execution_word) fn scalar_rank(value: &SemanticScalar<'_>) -> u8 {
    match value {
        SemanticScalar::Small(_) | SemanticScalar::BigInt(_) => 0,
        SemanticScalar::Float(_) => 1,
        SemanticScalar::Atom(_) => 2,
        SemanticScalar::LocalIdentity(identity) => identity.rank(),
        SemanticScalar::ExternalIdentity(identity) => identity_rank(identity.kind()),
        SemanticScalar::CanonicalIdentity(identity) => identity.rank(),
        SemanticScalar::Resource(_) => 3,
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
        (SemanticScalar::Nil, SemanticScalar::Nil) => Ordering::Equal,
        _ => Ordering::Equal,
    }
}

fn exact_semantic_compare<Left, Right>(
    left_source: &Left,
    right_source: &Right,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    exact_semantic_compare_using_budget(left_source, right_source, None)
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
    stack.push(CompareTask::Values(
        left_source.root_value()?,
        right_source.root_value()?,
    ));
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

#[cfg(test)]
fn semantic_compare(
    left: &PersistentRoot,
    right: &PersistentRoot,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection> {
    exact_semantic_compare(
        &PersistentRootSemanticSource::new(left)?,
        &PersistentRootSemanticSource::new(right)?,
    )
}

type SemanticTable<K, V> = HashMap<K, V, BuildHasherDefault<MapKeyHasher64>>;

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

struct PersistentSemanticWorkspace {
    prepared_hash_tasks: Vec<HashTask<PreparedSemanticObject>>,
    prepared_hash_digests: Vec<u64>,
    prepared_hash_memo: SemanticTable<PreparedSemanticObject, HashMemo>,
    prepared_pair_tasks: Vec<PreparedPairTask>,
    prepared_pair_seen:
        SemanticTable<(PreparedSemanticObject, PreparedSemanticObject), EqualityVisit>,
    fragment_edges: Vec<PersistentFragmentSemanticEdge>,
    fragment_edge_indices: SemanticTable<UniqueFragmentIdentity, usize>,
    fragment_owner_schedule_indices: Vec<Option<usize>>,
    fragment_schedules: Vec<CanonicalFragmentMapSchedule>,
    fragment_schedule_indices: SemanticTable<UniqueFragmentIdentity, Option<usize>>,
    fragment_map_store_overrides:
        SemanticTable<(SemanticFragmentOwnerLocus, ResolvedFragmentRoot), usize>,
    fragment_signature_identities: Vec<UniqueFragmentIdentity>,
    fragment_edge_clone_operations: u64,
    fragment_edge_peak: usize,
    fragment_schedule_builder_peak: u64,
    retain_fragment_schedules: bool,
    nested_stores: Vec<PersistentNestedStoreEdge>,
    nested_store_indices: SemanticTable<PersistentNestedStoreIdentity, usize>,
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
            prepared_hash_digests: Vec::new(),
            prepared_hash_memo: SemanticTable::default(),
            prepared_pair_tasks: Vec::new(),
            prepared_pair_seen: SemanticTable::default(),
            fragment_edges: Vec::new(),
            fragment_edge_indices: SemanticTable::default(),
            fragment_owner_schedule_indices: Vec::new(),
            fragment_schedules: Vec::new(),
            fragment_schedule_indices: SemanticTable::default(),
            fragment_map_store_overrides: SemanticTable::default(),
            fragment_signature_identities: Vec::new(),
            fragment_edge_clone_operations: 0,
            fragment_edge_peak: 0,
            fragment_schedule_builder_peak: 0,
            retain_fragment_schedules: false,
            nested_stores: Vec::new(),
            nested_store_indices: SemanticTable::default(),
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

/// Immutable semantic plan retained beside activated or resident HAMT Stores.
///
/// One forest owns the exact Store cohort edges, canonical map order, and a
/// deduplicated topology census prepared before its descriptor can publish.
/// It exposes only the narrowed typed semantic source and cannot publish or
/// mutate a Store.
pub(super) struct PersistentSemanticForest {
    roots: Box<[PersistentRoot]>,
    cohort_census: PersistentSemanticRootCensus,
    workspace: PersistentSemanticWorkspace,
    retained_store_arc_edges: usize,
    retained_known_payload_bytes: usize,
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
    pub(super) fn from_module_literal_roots(
        roots: Vec<PersistentRoot>,
        stores: &[Arc<PersistentMapStore>],
    ) -> Result<Self, PersistentMapRejection> {
        let budget = SemanticWorkspaceBudget::new(usize::MAX);
        let preparation_scratch = budget.scratch();
        Self::finish_roots(roots, Some(stores), &budget, preparation_scratch)
    }

    pub(super) fn from_store_cohort(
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
        Self::finish_roots(roots, None, budget, preparation_scratch)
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
        let mut workspace = PersistentSemanticWorkspace::default();
        if let Some(stores) = module_literal_stores {
            workspace.prepare_module_literal_store_overrides(&root_refs, stores, Some(budget))?;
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
        let workspace_known_payload_bytes = workspace.bulk_latched_known_payload_bytes()?;
        let retained_store_arc_edges = roots
            .iter()
            .filter(|root| root.is_nested_map())
            .count()
            .checked_add(workspace.nested_stores.len())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let retained_known_payload_bytes = roots
            .len()
            .checked_mul(size_of::<PersistentRoot>())
            .and_then(|roots| roots.checked_add(workspace_known_payload_bytes))
            .and_then(|bytes| bytes.checked_add(size_of::<PersistentSemanticRootCensus>()))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        preparation_scratch.retain_known_payload_bytes(retained_known_payload_bytes)?;
        drop(preparation_scratch);
        Ok(Self {
            roots,
            cohort_census,
            workspace,
            retained_store_arc_edges,
            retained_known_payload_bytes,
        })
    }

    pub(super) fn retained_known_payload_bytes(&self) -> usize {
        self.retained_known_payload_bytes
    }

    pub(super) fn retained_store_arc_edges(&self) -> usize {
        self.retained_store_arc_edges
    }

    #[cfg(test)]
    pub(super) fn shares_store_for_test(&self, expected: &Arc<PersistentMapStore>) -> bool {
        self.workspace
            .nested_stores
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
        self.workspace.prepared_source(
            self.roots
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentRoot)?,
        )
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
}

impl PersistentSemanticForestRoot<'_> {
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
            let unreported = prepare_unreported_canonical_fragment_map_schedule(
                &edge,
                &[resolved],
                FragmentMapValidationPolicy::CompleteRoots,
                budget,
            )?;
            let mut plan = unreported.plan;
            plan.report = fragment_map_schedule_report(&plan, unreported.report)?;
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
                None
            } else {
                Self::reserve_vec(
                    &mut self.fragment_schedules,
                    1,
                    true,
                    "persistent Fragment semantic schedules",
                    budget,
                )?;
                let schedule = self.fragment_schedules.len();
                self.fragment_schedules.push(plan);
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
            self.fragment_edge_indices
                .insert(identity, self.fragment_edges.len() - 1);
            self.fragment_owner_schedule_indices.push(schedule);
            self.fragment_edge_peak = self.fragment_edge_peak.max(self.fragment_edges.len());
            return Ok(Some((self.fragment_edges.len() - 1, resolved)));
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

    fn prepare_module_literal_store_overrides(
        &mut self,
        roots: &[&PersistentRoot],
        stores: &[Arc<PersistentMapStore>],
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        for root in roots {
            self.register_fragment_root(root, budget)?;
        }
        if stores.is_empty() {
            return Ok(());
        }
        if self.fragment_edges.len() != 1 {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "activated module semantic roots must share one Fragment backing",
            });
        }
        let owner = SemanticFragmentOwnerLocus(0);
        let mut loci = Vec::new();
        Self::reserve_vec(
            &mut loci,
            stores.len(),
            true,
            "activated semantic HAMT lineage loci",
            budget,
        )?;
        {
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
        }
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
            fragment_edges: &self.fragment_edges,
            fragment_edge_indices: &self.fragment_edge_indices,
            fragment_owner_schedule_indices: &self.fragment_owner_schedule_indices,
            fragment_schedules: &self.fragment_schedules,
            fragment_map_store_overrides: &self.fragment_map_store_overrides,
            nested_stores: &self.nested_stores,
            nested_store_indices: &self.nested_store_indices,
            nested_orders: &self.nested_orders,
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
        for schedule in &self.fragment_schedules {
            payload = payload
                .checked_add(schedule.report.retained_known_payload_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            allocations = allocations
                .checked_add(schedule.report.retained_known_allocations)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        Ok((payload, allocations))
    }

    fn bulk_latched_known_payload_bytes(&self) -> Result<usize, PersistentMapRejection> {
        let mut bytes = 0_usize;
        for (capacity, element_bytes) in [
            (
                self.prepared_hash_tasks.capacity(),
                size_of::<HashTask<PreparedSemanticObject>>(),
            ),
            (self.prepared_hash_digests.capacity(), size_of::<u64>()),
            (
                self.prepared_hash_memo.capacity(),
                size_of::<(PreparedSemanticObject, HashMemo)>(),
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
            || !self.prepared_hash_digests.is_empty()
            || !self.prepared_hash_memo.is_empty()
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
        self.fragment_edge_clone_operations = 0;
        self.fragment_edge_peak = 0;
        self.fragment_schedule_builder_peak = 0;
        self.nested_stores.clear();
        self.nested_store_indices.clear();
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
        self.register_nested_edge(edge, budget).map(Some)
    }

    fn nested_store_index(
        &mut self,
        root: &PersistentRoot,
    ) -> Result<Option<usize>, PersistentMapRejection> {
        let Some(edge) = root.nested_store_edge() else {
            return Ok(None);
        };
        let identity = edge.identity();
        self.nested_store_indices
            .get(&identity)
            .copied()
            .map(Some)
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "nested semantic root is absent from the operation registry",
            })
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

    fn ordered_nested_location(
        &self,
        store: usize,
        index: usize,
        side: NestedRootSide,
    ) -> Result<NestedRootLocation, PersistentMapRejection> {
        let plan = self.nested_orders.get(store).and_then(|plan| *plan).ok_or(
            PersistentMapRejection::InvalidHamtInvariant {
                message: "nested semantic map order is not prepared",
            },
        )?;
        let physical_entry = *self
            .nested_order_indices
            .get(
                plan.order_start
                    .checked_add(index)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "nested semantic ordered entry is absent",
            })?;
        let checkpoint = *self
            .nested_entry_checkpoints
            .get(
                plan.checkpoint_start
                    .checked_add(physical_entry)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
            .ok_or(PersistentMapRejection::InvalidHamtInvariant {
                message: "nested semantic entry checkpoint is absent",
            })?;
        Ok(NestedRootLocation {
            store,
            checkpoint,
            side,
        })
    }

    fn prepare_nested_maps(
        &mut self,
        roots: &[&PersistentRoot],
        budget: Option<&SemanticWorkspaceBudget>,
    ) -> Result<(), PersistentMapRejection> {
        for root in roots {
            self.register_fragment_root(root, budget)?;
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
            if self.nested_entry_checkpoints.len()
                != checkpoint_start
                    .checked_add(len)
                    .ok_or(PersistentMapRejection::CounterOverflow)?
            {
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
                        let left_checkpoint =
                            self.nested_entry_checkpoints[checkpoint_start + left];
                        let right_checkpoint =
                            self.nested_entry_checkpoints[checkpoint_start + right];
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
        Ok(())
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
        routing: &FixedMapKeyState,
        source: &PreparedSemanticSource<'_>,
        tasks: &mut Vec<HashTask<PreparedSemanticObject>>,
        digests: &mut Vec<u64>,
        memo: &mut SemanticTable<PreparedSemanticObject, HashMemo>,
        allow_growth: bool,
    ) -> Result<(u64, SemanticWork), PersistentMapRejection> {
        tasks.clear();
        digests.clear();
        memo.clear();
        let root = source.root_value()?;
        let SemanticValue::Object(root) = root else {
            let SemanticValue::Scalar(scalar) = root else {
                unreachable!()
            };
            let mut work = SemanticWork::default();
            return Ok((hash_scalar(routing, &scalar, &mut work)?, work));
        };
        Self::reserve_vec(tasks, 1, allow_growth, "prepared semantic hash tasks", None)?;
        tasks.push(HashTask::Object(root));
        let mut work = SemanticWork::default();
        let mut task_peak = 1_usize;
        let mut digest_peak = 0_usize;
        let mut memo_peak = 0_usize;
        while let Some(task) = tasks.pop() {
            match task {
                HashTask::Object(object) => {
                    match memo.get(&object).copied() {
                        Some(HashMemo::Visiting) => {
                            return Err(match object {
                                PreparedSemanticObject::Map(SemanticMapLocation::Store(_)) => {
                                    PersistentMapRejection::CyclicNestedMapGraph
                                }
                                _ => PersistentMapRejection::CyclicFragmentGraph,
                            });
                        }
                        Some(HashMemo::Done(digest)) => {
                            Self::reserve_vec(
                                digests,
                                1,
                                allow_growth,
                                "prepared semantic hash digests",
                                None,
                            )?;
                            digests.push(digest);
                            continue;
                        }
                        None => {}
                    }
                    Self::reserve_table(
                        memo,
                        1,
                        allow_growth,
                        "prepared semantic hash memo",
                        None,
                    )?;
                    memo.insert(object, HashMemo::Visiting);
                    let object_header = source.object_header(object)?;
                    let arity = object_header.value_count();
                    work.maximum_object_arity = work.maximum_object_arity.max(usize_u64(arity)?);
                    let header =
                        hash_object_header(routing, source, object, object_header, &mut work)?;
                    Self::reserve_vec(
                        tasks,
                        arity
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                        allow_growth,
                        "prepared semantic hash tasks",
                        None,
                    )?;
                    tasks.push(HashTask::Finish {
                        object,
                        header,
                        arity,
                    });
                    match object_header {
                        SemanticObjectHeader::Map { pair_count, .. } => {
                            for index in (0..pair_count).rev() {
                                tasks.push(HashTask::Field {
                                    object,
                                    index: pair_count + index,
                                });
                                tasks.push(HashTask::Field { object, index });
                            }
                        }
                        _ => {
                            for index in (0..arity).rev() {
                                tasks.push(HashTask::Field { object, index });
                            }
                        }
                    }
                    work.object_visits = work
                        .object_visits
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    work.field_visits = work
                        .field_visits
                        .checked_add(usize_u64(arity)?)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                }
                HashTask::Field { object, index } => {
                    match source.object_field_value(object, index)? {
                        SemanticValue::Scalar(scalar) => {
                            let digest = hash_scalar(routing, &scalar, &mut work)?;
                            Self::reserve_vec(
                                digests,
                                1,
                                allow_growth,
                                "prepared semantic hash digests",
                                None,
                            )?;
                            digests.push(digest);
                        }
                        SemanticValue::Object(object) => {
                            Self::reserve_vec(
                                tasks,
                                1,
                                allow_growth,
                                "prepared semantic hash tasks",
                                None,
                            )?;
                            tasks.push(HashTask::Object(object));
                        }
                    }
                }
                HashTask::Finish {
                    object,
                    header,
                    arity,
                } => {
                    let first = digests
                        .len()
                        .checked_sub(arity)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    let digest =
                        finish_semantic_object_hash(routing, header, &digests[first..], &mut work)?;
                    digests.truncate(first);
                    Self::reserve_vec(
                        digests,
                        1,
                        allow_growth,
                        "prepared semantic hash digests",
                        None,
                    )?;
                    digests.push(digest);
                    memo.insert(object, HashMemo::Done(digest));
                }
            }
            task_peak = task_peak.max(tasks.len());
            digest_peak = digest_peak.max(digests.len());
            memo_peak = memo_peak.max(memo.len());
        }
        if digests.len() != 1 {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        work.task_peak_len = usize_u64(task_peak)?;
        work.task_capacity = usize_u64(tasks.capacity())?;
        work.digest_peak_len = usize_u64(digest_peak)?;
        work.digest_capacity = usize_u64(digests.capacity())?;
        work.memo_peak_len = usize_u64(memo_peak)?;
        work.memo_capacity = usize_u64(memo.capacity())?;
        work.scratch_peak_known_payload_bytes = payload_bytes(
            tasks.capacity(),
            size_of::<HashTask<PreparedSemanticObject>>(),
        )?
        .checked_add(payload_bytes(digests.capacity(), size_of::<u64>())?)
        .and_then(|bytes| {
            bytes.checked_add(
                payload_bytes(
                    memo.capacity(),
                    size_of::<(PreparedSemanticObject, HashMemo)>(),
                )
                .ok()?,
            )
        })
        .ok_or(PersistentMapRejection::CounterOverflow)?;
        work.hash_table_bucket_layout_unavailable = true;
        work.allocator_header_bytes_unavailable = true;
        Ok((digests[0], work))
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
        routing: &FixedMapKeyState,
        root: &PersistentRoot,
    ) -> Result<(u64, SemanticRootSignature), PersistentMapRejection> {
        self.prepare_nested_maps(&[root], None)?;
        let mut tasks = std::mem::take(&mut self.prepared_hash_tasks);
        let mut digests = std::mem::take(&mut self.prepared_hash_digests);
        let mut memo = std::mem::take(&mut self.prepared_hash_memo);
        let result = (|| {
            let source = self.prepared_source(root)?;
            Self::run_prepared_hash(
                routing,
                &source,
                &mut tasks,
                &mut digests,
                &mut memo,
                self.allow_growth,
            )
        })();
        tasks.clear();
        digests.clear();
        memo.clear();
        self.prepared_hash_tasks = tasks;
        self.prepared_hash_digests = digests;
        self.prepared_hash_memo = memo;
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
    if !root.has_exclusive_fragment_backing() {
        return Err(PersistentMapRejection::SharedFragmentCohort {
            strong_count: root.fragment_backing_strong_count().unwrap_or(0),
        });
    }
    Ok(())
}

fn ensure_exclusive(root: &PersistentRoot) -> Result<(), PersistentMapRejection> {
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
    UpdateExisting,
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

/// Detached accounting for one exact whole-store comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PersistentMapExactCompareReport {
    left_len: usize,
    right_len: usize,
    left_order_comparisons: u64,
    right_order_comparisons: u64,
    key_comparisons: u64,
    value_comparisons: u64,
    semantic_work: SemanticWork,
    left_entry_ref_capacity: usize,
    left_order_capacity: usize,
    right_entry_ref_capacity: usize,
    right_order_capacity: usize,
    shared_sort_scratch_capacity: usize,
    transient_known_payload_bytes: u64,
    known_simultaneous_peak_payload_bytes: u64,
    retained_known_payload_bytes: u64,
    retained_root_slots: usize,
    retained_store_edges: usize,
    retained_vm_edges: usize,
    root_clone_operations: u64,
    owner_clone_operations: u64,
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

struct PersistentMapMutation {
    store: PersistentMapStore,
    report: PersistentMapOperationReport,
    previous: Option<Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>>,
    removed: Option<Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>>,
    unused: Option<(PersistentRoot, PersistentRoot)>,
    unused_key: Option<PersistentRoot>,
}

#[derive(Debug)]
struct PersistentMapMutationError {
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
    maps: &mut Vec<ResolvedFragmentRoot>,
    indices: &mut SemanticTable<ResolvedFragmentRoot, usize>,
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
    reserve_semantic_vec_with_budget(maps, 1, false, "Fragment map semantic loci", budget)?;
    reserve_semantic_table_with_budget(indices, 1, "Fragment map semantic locus index", budget)?;
    let index = maps.len();
    maps.push(object);
    indices.insert(object, index);
    Ok(index)
}

#[derive(Clone, Copy)]
struct FragmentMapDiscoveryFrame {
    object: ResolvedFragmentRoot,
    next_field: usize,
    field_count: usize,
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
        FragmentObjectShape::HamtMap if owner.is_opaque_persistent_map(object)? => Ok(0),
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
            Ok(backing.structural_map_projection(object)?.fields().len())
        }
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
    let mut exact = Vec::new();
    reserve_semantic_vec_with_budget(&mut exact, expected, true, stage, budget)?;
    if exact.capacity() != expected {
        return Err(PersistentMapRejection::Storage { stage });
    }
    exact.extend(values);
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
    map_box_replaced: bool,
    order_box_replaced: bool,
    pair_index_box_replaced: bool,
    discovery_visit_capacity: usize,
    discovery_stack_capacity: usize,
    postorder_capacity: usize,
    comparison_scratch_peak: u64,
    comparison_task_capacity: usize,
    comparison_seen_capacity: usize,
    current_order_capacity: usize,
    sort_scratch_capacity: usize,
}

struct UnreportedCanonicalFragmentMapSchedule {
    plan: CanonicalFragmentMapSchedule,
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
    let retained_pair_index_bytes = payload_bytes(plan.pair_indices.len(), size_of::<usize>())?;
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
        size_of::<FragmentMapDiscoveryFrame>(),
    )?)
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    let phase_scratch_peak = inputs
        .comparison_scratch_peak
        .max(inputs.validation_work.scratch_peak_known_payload_bytes);
    let postbox_transient_bytes = payload_bytes(inputs.current_order_capacity, size_of::<usize>())?
        .checked_add(payload_bytes(
            inputs.sort_scratch_capacity,
            size_of::<usize>(),
        )?)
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
                .checked_add(retained_pair_index_bytes)
                .ok_or(PersistentMapRejection::CounterOverflow)?,
        );
        boxing_live_bytes = boxing_live_bytes
            .checked_sub(builder_pair_index_bytes)
            .and_then(|bytes| bytes.checked_add(retained_pair_index_bytes))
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
    let prebox_control_inline_bytes = size_of::<Vec<ResolvedFragmentRoot>>()
        + size_of::<SemanticTable<ResolvedFragmentRoot, usize>>()
        + size_of::<SemanticTable<ResolvedFragmentRoot, NestedVisitState>>()
        + size_of::<Vec<FragmentMapDiscoveryFrame>>()
        + size_of::<Vec<usize>>()
        + size_of::<Vec<CanonicalFragmentMapOrder>>()
        + size_of::<Vec<usize>>();
    let postbox_control_inline_bytes = size_of::<CanonicalFragmentMapSchedule>()
        + size_of::<SemanticTable<ResolvedFragmentRoot, NestedVisitState>>()
        + size_of::<Vec<FragmentMapDiscoveryFrame>>()
        + size_of::<Vec<usize>>()
        + size_of::<Vec<usize>>()
        + size_of::<Vec<usize>>();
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

fn prepare_unreported_canonical_fragment_map_schedule(
    owner: &impl FragmentSemanticOwner,
    roots: &[ResolvedFragmentRoot],
    validation: FragmentMapValidationPolicy,
    budget: Option<&SemanticWorkspaceBudget>,
) -> Result<UnreportedCanonicalFragmentMapSchedule, PersistentMapRejection> {
    let mut planner_scratch = budget.map(SemanticWorkspaceBudget::scratch);
    let planner_budget = planner_scratch.as_ref().map(|scratch| scratch.owner);
    let backing = owner.fragment_backing()?;
    let mut maps = Vec::new();
    let mut map_indices = SemanticTable::default();
    let mut visit_states = SemanticTable::default();
    let mut dfs = Vec::<FragmentMapDiscoveryFrame>::new();
    let mut postorder = Vec::new();
    for &root in roots {
        if visit_states.get(&root).copied() == Some(NestedVisitState::Done) {
            continue;
        }
        reserve_semantic_table_with_budget(
            &mut visit_states,
            1,
            "Fragment map discovery visits",
            planner_budget,
        )?;
        visit_states.insert(root, NestedVisitState::Visiting);
        if matches!(
            root.shape(),
            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
        ) && !owner.is_opaque_persistent_map(root)?
        {
            register_fragment_map(&mut maps, &mut map_indices, root, planner_budget)?;
        }
        reserve_semantic_vec_with_budget(
            &mut dfs,
            1,
            false,
            "Fragment map discovery stack",
            planner_budget,
        )?;
        dfs.push(FragmentMapDiscoveryFrame {
            object: root,
            next_field: 0,
            field_count: fragment_object_field_count(owner, backing, root)?,
        });
        while let Some(frame_index) = dfs.len().checked_sub(1) {
            let frame = dfs[frame_index];
            if frame.next_field < frame.field_count {
                dfs[frame_index].next_field += 1;
                let word = fragment_object_field(backing, frame.object, frame.next_field)?;
                match word.decode()? {
                    DecodedFragmentStorageWord::Local(reference) => {
                        let child = backing.resolve_reference(reference)?;
                        match visit_states.get(&child).copied() {
                            None => {
                                reserve_semantic_table_with_budget(
                                    &mut visit_states,
                                    1,
                                    "Fragment map discovery visits",
                                    planner_budget,
                                )?;
                                visit_states.insert(child, NestedVisitState::Visiting);
                                if matches!(
                                    child.shape(),
                                    FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
                                ) && !owner.is_opaque_persistent_map(child)?
                                {
                                    register_fragment_map(
                                        &mut maps,
                                        &mut map_indices,
                                        child,
                                        planner_budget,
                                    )?;
                                }
                                reserve_semantic_vec_with_budget(
                                    &mut dfs,
                                    1,
                                    false,
                                    "Fragment map discovery stack",
                                    planner_budget,
                                )?;
                                dfs.push(FragmentMapDiscoveryFrame {
                                    object: child,
                                    next_field: 0,
                                    field_count: fragment_object_field_count(
                                        owner, backing, child,
                                    )?,
                                });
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
                reserve_semantic_vec_with_budget(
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

    let mut orders = Vec::new();
    reserve_semantic_vec_with_budget(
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
    let mut pair_indices = Vec::new();
    reserve_semantic_vec_with_budget(
        &mut pair_indices,
        pair_total,
        true,
        "Fragment map pair indices",
        planner_budget,
    )?;
    pair_indices.resize(pair_total, 0);

    let builder_map_capacity = maps.capacity();
    let builder_order_capacity = orders.capacity();
    let builder_pair_index_capacity = pair_indices.capacity();
    let postorder_capacity = postorder.capacity();
    let map_box_replaced = builder_map_capacity != maps.len();
    let order_box_replaced = builder_order_capacity != orders.len();
    let pair_index_box_replaced = builder_pair_index_capacity != pair_indices.len();

    let mut plan = CanonicalFragmentMapSchedule {
        identity: owner.fragment_identity(),
        maps: finish_semantic_exact_box(maps, "Fragment map loci box", planner_budget)?,
        map_indices,
        orders: finish_semantic_exact_box(orders, "Fragment map order ranges box", planner_budget)?,
        pair_indices: finish_semantic_exact_box(
            pair_indices,
            "Fragment map pair indices box",
            planner_budget,
        )?,
        postorder: finish_semantic_exact_box(
            postorder,
            "Fragment map postorder box",
            planner_budget,
        )?,
        report: CanonicalFragmentMapScheduleReport::default(),
    };
    let mut current = Vec::new();
    reserve_semantic_vec_with_budget(
        &mut current,
        maximum_pair_count,
        true,
        "Fragment map current order",
        planner_budget,
    )?;
    let mut scratch = Vec::new();
    reserve_semantic_vec_with_budget(
        &mut scratch,
        maximum_pair_count,
        true,
        "Fragment map sort scratch",
        planner_budget,
    )?;
    scratch.resize(maximum_pair_count, 0);
    let mut comparison_scratch_peak = 0_u64;
    let mut comparison_task_capacity = 0_usize;
    let mut comparison_seen_capacity = 0_usize;
    let mut semantic_work = SemanticWork::default();
    for &map in plan.postorder.iter() {
        let order = plan.orders[map];
        current.clear();
        current.extend(0..order.pair_count);
        stable_sort_indices(
            &mut current,
            &mut scratch[..order.pair_count],
            |left, right| {
                let projection = backing.structural_map_projection(plan.maps[map])?;
                let left = projection
                    .pair(left)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .0;
                let right = projection
                    .pair(right)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                    .0;
                let left =
                    FragmentMapSemanticSource::new(owner, &plan, FragmentPlanRoot::Word(left))?;
                let right =
                    FragmentMapSemanticSource::new(owner, &plan, FragmentPlanRoot::Word(right))?;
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
            let projection = backing.structural_map_projection(plan.maps[map])?;
            let left = FragmentMapSemanticSource::new(
                owner,
                &plan,
                FragmentPlanRoot::Word(
                    projection
                        .pair(pair[0])
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .0,
                ),
            )?;
            let right = FragmentMapSemanticSource::new(
                owner,
                &plan,
                FragmentPlanRoot::Word(
                    projection
                        .pair(pair[1])
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .0,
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

    let validation_work = match validation {
        FragmentMapValidationPolicy::CompleteRoots => {
            if let Some(&root) = roots.first() {
                let source =
                    FragmentMapSemanticSource::new(owner, &plan, FragmentPlanRoot::Object(root))?;
                validate_fragment_semantic_roots(&source, roots, planner_budget)?
            } else {
                SemanticWork::default()
            }
        }
        FragmentMapValidationPolicy::CopyMapKeys if map_count == 0 => SemanticWork::default(),
        FragmentMapValidationPolicy::CopyMapKeys => {
            let mut work = SemanticWork::default();
            for map in 0..plan.maps.len() {
                let projection = backing.structural_map_projection(plan.maps[map])?;
                for index in 0..projection.pair_count() {
                    let key = projection
                        .pair(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .0;
                    let source =
                        FragmentMapSemanticSource::new(owner, &plan, FragmentPlanRoot::Word(key))?;
                    let (_, key_work) = match planner_budget {
                        Some(budget) => {
                            exact_semantic_hash_using_budget(&FixedMapKeyState, &source, budget)?
                        }
                        None => exact_semantic_hash(&FixedMapKeyState, &source)?,
                    };
                    work = work.checked_add(key_work)?;
                }
            }
            work
        }
    };
    semantic_work = semantic_work.checked_add(validation_work)?;

    let report = FragmentMapScheduleReportInputs {
        semantic_work,
        validation_work,
        map_count,
        pair_count: pair_total,
        builder_map_capacity,
        builder_order_capacity,
        builder_pair_index_capacity,
        map_box_replaced,
        order_box_replaced,
        pair_index_box_replaced,
        discovery_visit_capacity: visit_states.capacity(),
        discovery_stack_capacity: dfs.capacity(),
        postorder_capacity,
        comparison_scratch_peak,
        comparison_task_capacity,
        comparison_seen_capacity,
        current_order_capacity: current.capacity(),
        sort_scratch_capacity: scratch.capacity(),
    };
    if let Some(scratch) = planner_scratch.as_mut() {
        let retained = fragment_map_schedule_report(&plan, report)?.retained_known_payload_bytes;
        scratch.retain_known_payload_bytes(
            usize::try_from(retained).map_err(|_| PersistentMapRejection::CounterOverflow)?,
        )?;
    }
    Ok(UnreportedCanonicalFragmentMapSchedule { plan, report })
}

fn prepare_canonical_fragment_map_schedule(
    owner: &impl FragmentSemanticOwner,
    roots: &[ResolvedFragmentRoot],
    validation: FragmentMapValidationPolicy,
) -> Result<CanonicalFragmentMapSchedule, PersistentMapRejection> {
    let unreported =
        prepare_unreported_canonical_fragment_map_schedule(owner, roots, validation, None)?;
    let mut plan = unreported.plan;
    plan.report = fragment_map_schedule_report(&plan, unreported.report)?;
    Ok(plan)
}

pub(super) fn prepare_fragment_copy_map_schedule(
    source: &FragmentHeapCopySource,
    roots: &[ResolvedFragmentRoot],
) -> Result<CanonicalFragmentMapSchedule, PersistentMapRejection> {
    prepare_canonical_fragment_map_schedule(source, roots, FragmentMapValidationPolicy::CopyMapKeys)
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
    prepare_canonical_fragment_map_schedule(
        source,
        &roots,
        FragmentMapValidationPolicy::CopyMapKeys,
    )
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

pub(super) fn build_module_literal_hamt_store(
    source: &FragmentHeapCopySource,
    pairs: Vec<(PersistentRoot, PersistentRoot)>,
) -> Result<Arc<PersistentMapStore>, PersistentMapRejection> {
    let lineage = source
        .module_literal_map_lineage()
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    PersistentMapStore::from_pair_vec(
        source.vm().clone(),
        pairs,
        PutPolicy::RejectDuplicate,
        PersistentMapSourceOrder::HamtDynamic,
        PersistentMapBulkCohortPolicy::ModuleLiteralShared {
            identity: source.fragment_identity(),
            declared_root_count: lineage.declared_root_count(),
        },
        None,
        None,
    )
    .map(Arc::new)
    .map_err(|error| error.into_parts().0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ModuleLiteralHamtStoreCensusReport {
    pub(super) store_count: usize,
    pub(super) retained_requested_payload_bytes: u64,
    pub(super) retained_requested_allocations: u64,
    pub(super) transient_census_known_payload_bytes: u64,
    pub(super) transient_census_known_allocations: u64,
    pub(super) simultaneous_known_payload_bytes: u64,
    pub(super) physical_event_walker_inline_bytes: usize,
    pub(super) census_control_inline_bytes: usize,
    pub(super) hash_table_bucket_bytes: Option<u64>,
    pub(super) allocator_header_bytes: Option<u64>,
    pub(super) rss_bytes: Option<u64>,
}

pub(super) fn observe_module_literal_hamt_stores<'store>(
    stores: impl IntoIterator<Item = &'store Arc<PersistentMapStore>>,
) -> Result<ModuleLiteralHamtStoreCensusReport, PersistentMapRejection> {
    PersistentMapObservation::measure_store_roots(stores.into_iter().map(Arc::as_ref))?
        .module_literal_hamt_store_census_report()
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
    fn cause(&self) -> &PersistentMapRejection {
        &self.cause
    }

    fn into_parts(self) -> (PersistentMapRejection, PersistentRoot, PersistentRoot) {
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PersistentNestedStoreIdentity(usize);

impl PersistentNestedStoreIdentity {
    fn from_store(store: &PersistentMapStore) -> Self {
        Self((store as *const PersistentMapStore).addr())
    }
}

impl PersistentNestedStoreEdge {
    fn new(store: PersistentMapStore) -> Self {
        Self(Arc::new(store))
    }

    pub(super) fn from_shared(store: Arc<PersistentMapStore>) -> Self {
        Self(store)
    }

    fn store(&self) -> &PersistentMapStore {
        &self.0
    }

    fn clone_for_semantic_operation(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    fn into_unique_store(self) -> Option<PersistentMapStore> {
        Arc::into_inner(self.0)
    }

    fn identity(&self) -> PersistentNestedStoreIdentity {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PersistentMapSnapshotCheckpoint {
    Initial,
    Flat { expected_len: usize, visited: usize },
    Hamt(OtpHamtCursorCheckpoint),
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
pub(super) struct PersistentMapStore {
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
    ExclusiveIndependent,
    ModuleLiteralShared {
        identity: UniqueFragmentIdentity,
        declared_root_count: usize,
    },
}

const PERSISTENT_FLAT_MAP_LIMIT: usize = 32;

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

struct PersistentMapNestedRootError {
    store: PersistentMapStore,
}

impl fmt::Debug for PersistentMapNestedRootError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PersistentMapNestedRootError::ForeignStoreScope")
    }
}

impl PersistentMapNestedRootError {
    fn into_store(self) -> PersistentMapStore {
        self.store
    }
}

const _: () = {
    assert!(size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>() == 88);
    assert!(align_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>() == 8);
    assert!(size_of::<PersistentMapStore>() == 48);
    assert!(align_of::<PersistentMapStore>() == 8);
};

impl PersistentMapStore {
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

    fn new_hamt_dynamic(vm: VmIdentityDomain) -> Self {
        Self::new_with_source(vm, PersistentMapSourceOrder::HamtDynamic)
    }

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

    fn from_flat_pairs_last_wins(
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
                            PersistentMapBulkCohortPolicy::ModuleLiteralShared {
                                identity: expected,
                                declared_root_count,
                            } => {
                                if declared_root_count == 0 || identity != expected {
                                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                                }
                            }
                        }
                    }
                }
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

    fn is_empty(&self) -> bool {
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
                    | PersistentMapSnapshotCheckpoint::Hamt(_) => {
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

#[derive(Clone, Copy, Default)]
struct PersistentMapExactCompareProgress {
    left_len: usize,
    right_len: usize,
    shared_sort_scratch_capacity: usize,
    left_order_comparisons: u64,
    right_order_comparisons: u64,
    key_comparisons: u64,
    value_comparisons: u64,
}

fn exact_compare_report(
    progress: PersistentMapExactCompareProgress,
    left: Option<&PersistentMapBorrowedOrder<'_>>,
    right: Option<&PersistentMapBorrowedOrder<'_>>,
    semantic_work: SemanticWork,
) -> Result<PersistentMapExactCompareReport, PersistentMapRejection> {
    let left_entry_ref_capacity = left.map_or(0, PersistentMapBorrowedOrder::entry_ref_capacity);
    let left_order_capacity = left.map_or(0, PersistentMapBorrowedOrder::order_capacity);
    let right_entry_ref_capacity = right.map_or(0, PersistentMapBorrowedOrder::entry_ref_capacity);
    let right_order_capacity = right.map_or(0, PersistentMapBorrowedOrder::order_capacity);
    let transient_known_payload_bytes = payload_bytes(
        left_entry_ref_capacity,
        size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
    )?
    .checked_add(payload_bytes(left_order_capacity, size_of::<usize>())?)
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(
                right_entry_ref_capacity,
                size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
            )
            .ok()?,
        )
    })
    .and_then(|bytes| {
        bytes.checked_add(payload_bytes(right_order_capacity, size_of::<usize>()).ok()?)
    })
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(progress.shared_sort_scratch_capacity, size_of::<usize>()).ok()?,
        )
    })
    .and_then(|bytes| bytes.checked_add(semantic_work.scratch_peak_known_payload_bytes))
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    let report = PersistentMapExactCompareReport {
        left_len: progress.left_len,
        right_len: progress.right_len,
        left_order_comparisons: progress.left_order_comparisons,
        right_order_comparisons: progress.right_order_comparisons,
        key_comparisons: progress.key_comparisons,
        value_comparisons: progress.value_comparisons,
        semantic_work,
        left_entry_ref_capacity,
        left_order_capacity,
        right_entry_ref_capacity,
        right_order_capacity,
        shared_sort_scratch_capacity: progress.shared_sort_scratch_capacity,
        transient_known_payload_bytes,
        known_simultaneous_peak_payload_bytes: transient_known_payload_bytes,
        retained_known_payload_bytes: 0,
        retained_root_slots: 0,
        retained_store_edges: 0,
        retained_vm_edges: 0,
        root_clone_operations: 0,
        owner_clone_operations: 0,
        allocator_header_bytes: None,
        hash_table_bucket_bytes: None,
        rss_bytes: None,
    };
    Ok(report)
}

struct PersistentMapLookup {
    entry: Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>,
}

impl PersistentMapLookup {
    fn key(&self) -> &PersistentRoot {
        self.entry.key()
    }

    fn value(&self) -> &PersistentRoot {
        self.entry.value()
    }
}

impl PersistentMapScope<'_, '_> {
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
        self.put_with_policy(key, value, PutPolicy::LastWins)
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns both exact 40-byte candidate roots without boxing"
    )]
    fn put_reject_duplicate(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        self.put_with_policy(key, value, PutPolicy::RejectDuplicate)
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns both exact 40-byte candidate roots without boxing"
    )]
    fn update_existing(
        &self,
        key: PersistentRoot,
        value: PersistentRoot,
    ) -> Result<PersistentMapMutation, PersistentMapMutationError> {
        self.put_with_policy(key, value, PutPolicy::UpdateExisting)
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
            if key.shares_fragment_backing_with(&value) {
                return Err(PersistentMapRejection::AliasedIndependentCohorts);
            }
            let retained_flat_key = match lookup.entry.as_ref() {
                Some(stored) => {
                    if matches!(self.store.order_lineage, PersistentMapOrderLineage::Flat(_)) {
                        ensure_exclusive(&value)?;
                        Some(stored.key().clone())
                    } else {
                        if !stored.key().same_storage(&key) {
                            ensure_exclusive(&key)?;
                        }
                        ensure_exclusive(&value)?;
                        None
                    }
                }
                None => {
                    ensure_exclusive(&key)?;
                    ensure_exclusive(&value)?;
                    None
                }
            };
            workspace.hash_root(&FixedMapKeyState, &value)?;
            let lineage = self.prepare_put_lineage(lookup.entry.as_ref(), &key, &mut workspace)?;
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
            });
        }
        #[cfg(test)]
        if let Err(cause) = inject_fault(PersistentMapFault::BeforeKernelMutation) {
            return Err(PersistentMapMutationError { cause, key, value });
        }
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
                PersistentMapMutationError {
                    cause: map_hamt_error(cause),
                    key: unused_key.take().unwrap_or(key),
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
    fn len(&self) -> usize {
        self.rows.len()
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn rows(&self) -> &[(PersistentRoot, PersistentRoot)] {
        &self.rows
    }
}

/// Owning O(depth) traversal state over one immutable store version.
struct PersistentMapCursor {
    inner: OtpHamtCursor<PersistentRoot, PersistentRoot>,
}

const _: () = {
    assert!(size_of::<PersistentMapCursor>() == 584);
    assert!(align_of::<PersistentMapCursor>() == 8);
};

impl PersistentMapCursor {
    fn current(&self) -> Option<(&PersistentRoot, &PersistentRoot)> {
        self.inner
            .current()
            .map(|entry| (entry.key(), entry.value()))
    }

    fn advance(&mut self) -> Result<bool, PersistentMapRejection> {
        self.inner.advance().map_err(map_cursor_error)
    }

    fn heap_reserved_bytes(&self) -> usize {
        self.inner.heap_reserved_bytes()
    }

    fn inline_bytes(&self) -> usize {
        size_of::<Self>()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PersistentMapObservation {
    store_count: usize,
    entries: usize,
    node_allocations: usize,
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
            .checked_add(
                usize_u64(self.node_allocations)?
                    .checked_mul(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            )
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
                            .checked_add(len)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        self.collision_slice_bytes = self
                            .collision_slice_bytes
                            .checked_add(
                                len.checked_mul(size_of::<
                                    Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>,
                                >())
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                            )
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
mod tests {
    use core::mem::{align_of, size_of};
    use std::any::Any;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::{Arc, Barrier, Weak};

    use erly_symbols::Atom;
    use proptest::prelude::*;

    use crate::binary_storage::BinaryStorage;
    use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
    use crate::{
        ErasedResource, ExternalNodeLease, MagicPayload, NativeRecord, NodeIdentityReservation,
        NodeName, Pid, Port, Ref, ReprView, ResourceRef, Term, VmIdentityRuntimeOwner,
    };

    use super::super::fragment_lifecycle::{
        FragmentExternalIdentitySourceGroup, FragmentMagicSourceRejection,
    };
    use super::super::structural_fragment::{
        FRAGMENT_FUN_METADATA_WORDS, cyclic_tuple_fragment_test_projection,
    };
    use super::super::{
        FragmentObjectShape, FragmentObjectStart, FragmentReferenceKind, FragmentRootLocation,
        FragmentRootShape, FragmentStorageWord, FragmentVmDomain, FragmentVmOwner, ObjectKind,
        SegmentId, StructuralFragmentSealRejection, StructuralFragmentSegment, WordCount,
        WordOffset, execution_word_proof,
    };
    use super::*;

    struct TestBinaryAllocation {
        bytes: Box<[u8]>,
        reference: crate::Ref,
        drops: Arc<AtomicUsize>,
    }

    impl crate::NativeResourceAllocationManifest for TestBinaryAllocation {
        fn reference(&self) -> &crate::Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl Drop for TestBinaryAllocation {
        fn drop(&mut self) {
            self.drops.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    fn native_binary_storage(bytes: Vec<u8>, drops: Arc<AtomicUsize>) -> BinaryStorage {
        let allocation =
            crate::NativeResourceAllocationLease::from_manifest(Arc::new(TestBinaryAllocation {
                bytes: bytes.into_boxed_slice(),
                reference: crate::Ref::external(
                    erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[91, 0, 0]).unwrap(),
                ),
                drops,
            }));
        let lease = crate::NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<TestBinaryAllocation>()
                .expect("test binary allocation")
                .bytes
        });
        BinaryStorage::native_resource(lease)
    }

    enum IndependentNode {
        Small(i64),
        BigInt(NumBigInt),
        Float(f64),
        Atom(Atom),
        LocalIdentity(SemanticLocalIdentity),
        Binary {
            data: Vec<u8>,
            bit_start: u64,
            bit_len: u64,
        },
        Nil,
        Tuple(Vec<usize>),
        NativeRecord {
            module: Atom,
            name: Atom,
            is_exported: bool,
            field_names: Vec<Atom>,
            values: Vec<usize>,
        },
        Cons([usize; 2]),
    }

    /// Independent typed oracle for representation-neutral evidence.
    ///
    /// This deliberately does not use Fragment words or PersistentRoot. It
    /// exercises a second source representation independently of the reusable
    /// production workspace while the production legacy-Term and
    /// scoped-execution adapters remain open integration work.
    struct IndependentSemanticSource {
        nodes: Vec<IndependentNode>,
        root: usize,
    }

    impl IndependentSemanticSource {
        fn value(&self, index: usize) -> Result<SemanticValue<'_, usize>, PersistentMapRejection> {
            match self
                .nodes
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            {
                IndependentNode::Small(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                    CanonicalSmall::new(*value)?,
                ))),
                IndependentNode::BigInt(value) => Ok(SemanticValue::Scalar(
                    SemanticScalar::BigInt(CanonicalBigInt::new(value)?),
                )),
                IndependentNode::Float(value) => Ok(SemanticValue::Scalar(SemanticScalar::Float(
                    ExactFiniteFloat::new(*value)?,
                ))),
                IndependentNode::Atom(atom) => {
                    Ok(SemanticValue::Scalar(SemanticScalar::Atom(atom.as_str())))
                }
                IndependentNode::LocalIdentity(identity) => Ok(SemanticValue::Scalar(
                    SemanticScalar::LocalIdentity(*identity),
                )),
                IndependentNode::Binary {
                    data,
                    bit_start,
                    bit_len,
                } => Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Borrowed {
                        data,
                        bit_start: *bit_start,
                        bit_len: *bit_len,
                    },
                ))),
                IndependentNode::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
                IndependentNode::Tuple(_)
                | IndependentNode::NativeRecord { .. }
                | IndependentNode::Cons(_) => Ok(SemanticValue::Object(index)),
            }
        }

        fn dag_tuple(shared: bool) -> Self {
            let mut nodes = vec![
                IndependentNode::Small(7),
                IndependentNode::Nil,
                IndependentNode::Cons([0, 1]),
            ];
            let right = if shared {
                2
            } else {
                nodes.push(IndependentNode::Cons([0, 1]));
                3
            };
            let root = nodes.len();
            nodes.push(IndependentNode::Tuple(vec![2, right]));
            Self { nodes, root }
        }
    }

    impl ExactMapKeySemanticSource for IndependentSemanticSource {
        type Object = usize;

        fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            self.value(self.root)
        }

        fn object_header(
            &self,
            object: Self::Object,
        ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
            match self.nodes.get(object) {
                Some(IndependentNode::Tuple(fields)) => Ok(SemanticObjectHeader::Tuple {
                    arity: fields.len(),
                }),
                Some(IndependentNode::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                    values,
                }) if field_names.len() == values.len() => Ok(SemanticObjectHeader::NativeRecord {
                    module: module.as_str(),
                    name: name.as_str(),
                    is_exported: *is_exported,
                    field_count: field_names.len(),
                }),
                Some(IndependentNode::Cons(_)) => Ok(SemanticObjectHeader::Cons),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn native_record_field_name(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<&str, PersistentMapRejection> {
            match self.nodes.get(object) {
                Some(IndependentNode::NativeRecord { field_names, .. }) => field_names
                    .get(index)
                    .map(Atom::as_str)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn object_field_value(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            let field = match self.nodes.get(object) {
                Some(IndependentNode::Tuple(fields)) => fields.get(index).copied(),
                Some(IndependentNode::NativeRecord { values, .. }) => values.get(index).copied(),
                Some(IndependentNode::Cons(fields)) => fields.get(index).copied(),
                _ => None,
            }
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            self.value(field)
        }
    }

    #[derive(Clone, Copy)]
    struct BorrowedTermObject<'term>(&'term Term);

    impl PartialEq for BorrowedTermObject<'_> {
        fn eq(&self, other: &Self) -> bool {
            core::ptr::eq(self.0, other.0)
        }
    }

    impl Eq for BorrowedTermObject<'_> {}

    impl Hash for BorrowedTermObject<'_> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            core::ptr::from_ref(self.0).hash(state);
        }
    }

    /// Test-only allocation-free adapter over the current owning Term.
    ///
    /// Borrowed object identity is used only for traversal memoization. Exact
    /// equality still comes from the shared scalar/shape/field walker.
    struct CurrentTermSemanticSource<'term> {
        root: &'term Term,
    }

    /// Independent borrowed resource oracle with no Fragment or Term storage.
    struct IndependentResourceSemanticSource<'resource> {
        resource: &'resource ResourceRef,
    }

    impl ExactMapKeySemanticSource for IndependentResourceSemanticSource<'_> {
        type Object = Infallible;

        fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            Ok(SemanticValue::Scalar(SemanticScalar::Resource(
                SemanticResourceIdentity::Borrowed(self.resource),
            )))
        }

        fn object_header(
            &self,
            _object: Self::Object,
        ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
            unreachable!("resource source has no compound object")
        }

        fn native_record_field_name(
            &self,
            _object: Self::Object,
            _index: usize,
        ) -> Result<&str, PersistentMapRejection> {
            unreachable!("resource source has no record metadata")
        }

        fn object_field_value(
            &self,
            _object: Self::Object,
            _index: usize,
        ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            unreachable!("resource source has no compound value")
        }
    }

    impl<'term> CurrentTermSemanticSource<'term> {
        fn value(
            &self,
            term: &'term Term,
        ) -> Result<SemanticValue<'term, BorrowedTermObject<'term>>, PersistentMapRejection>
        {
            match term.view() {
                ReprView::Int(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                    CanonicalSmall::new(value)?,
                ))),
                ReprView::BigInt(value) => Ok(SemanticValue::Scalar(SemanticScalar::BigInt(
                    CanonicalBigInt::new(value)?,
                ))),
                ReprView::Float(value) => Ok(SemanticValue::Scalar(SemanticScalar::Float(
                    ExactFiniteFloat::new(value)?,
                ))),
                ReprView::Atom(atom) => Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                    atom.atom().as_str(),
                ))),
                ReprView::Resource(resource) => Ok(SemanticValue::Scalar(
                    SemanticScalar::Resource(SemanticResourceIdentity::Borrowed(resource)),
                )),
                ReprView::Binary(binary) => Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Borrowed {
                        data: binary,
                        bit_start: 0,
                        bit_len: u64::try_from(binary.len())
                            .ok()
                            .and_then(|bytes| bytes.checked_mul(8))
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                    },
                ))),
                ReprView::BitBinary(binary) => Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Borrowed {
                        data: binary.data(),
                        bit_start: binary.bit_offset(),
                        bit_len: binary.bit_len(),
                    },
                ))),
                ReprView::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
                ReprView::Fun(_)
                | ReprView::Tuple(_)
                | ReprView::NativeRecord(_)
                | ReprView::Cons(_, _) => Ok(SemanticValue::Object(BorrowedTermObject(term))),
                ReprView::Ref(_)
                | ReprView::Port(_)
                | ReprView::Pid(_)
                | ReprView::Map(_)
                | ReprView::HamtMap(_)
                | ReprView::NonValue
                | ReprView::MatchContext(_) => {
                    Err(PersistentMapRejection::InvalidFragmentProjection)
                }
            }
        }
    }

    impl<'term> ExactMapKeySemanticSource for CurrentTermSemanticSource<'term> {
        type Object = BorrowedTermObject<'term>;

        fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            self.value(self.root)
        }

        fn object_header(
            &self,
            object: Self::Object,
        ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
            match object.0.view() {
                ReprView::Fun(fun) => match fun.kind {
                    FunKind::Local => Ok(SemanticObjectHeader::FunLocal {
                        module: fun.module.atom().as_str(),
                        index: fun.index,
                        old_uniq: fun.old_uniq,
                        arity: fun.arity,
                        env_count: fun.env.len(),
                    }),
                    FunKind::External => Ok(SemanticObjectHeader::FunExternal {
                        module: fun.module.atom().as_str(),
                        function: fun.function.atom().as_str(),
                        arity: fun.arity,
                    }),
                },
                ReprView::Tuple(fields) => Ok(SemanticObjectHeader::Tuple {
                    arity: fields.len(),
                }),
                ReprView::NativeRecord(record) => Ok(SemanticObjectHeader::NativeRecord {
                    module: record.module.atom().as_str(),
                    name: record.name.atom().as_str(),
                    is_exported: record.is_exported,
                    field_count: record.fields.len(),
                }),
                ReprView::Cons(_, _) => Ok(SemanticObjectHeader::Cons),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn native_record_field_name(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<&str, PersistentMapRejection> {
            match object.0.view() {
                ReprView::NativeRecord(record) => record
                    .fields
                    .get(index)
                    .map(|(name, _)| name.atom().as_str())
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection),
                _ => Err(PersistentMapRejection::InvalidFragmentProjection),
            }
        }

        fn object_field_value(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            let field = match object.0.view() {
                ReprView::Fun(fun) if fun.kind == FunKind::Local => fun.env.get(index),
                ReprView::Tuple(fields) => fields.get(index),
                ReprView::NativeRecord(record) => record.fields.get(index).map(|(_, value)| value),
                ReprView::Cons(head, _) if index == 0 => Some(head),
                ReprView::Cons(_, tail) if index == 1 => Some(tail),
                _ => None,
            }
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            self.value(field)
        }
    }

    /// Test-only adapter that opens VM-local identity leaves for one exact VM.
    ///
    /// External and foreign identities remain rejected. This mirrors the
    /// production store boundary, where every Fragment root is validated
    /// against the store scope before hashing, comparison, or publication.
    struct SameVmCurrentTermSemanticSource<'term, 'vm> {
        current: CurrentTermSemanticSource<'term>,
        vm: &'vm VmIdentityDomain,
    }

    impl<'term, 'vm> SameVmCurrentTermSemanticSource<'term, 'vm> {
        fn new(root: &'term Term, vm: &'vm VmIdentityDomain) -> Self {
            Self {
                current: CurrentTermSemanticSource { root },
                vm,
            }
        }

        fn value(
            &self,
            term: &'term Term,
        ) -> Result<SemanticValue<'term, BorrowedTermObject<'term>>, PersistentMapRejection>
        {
            let identity = match term.view() {
                ReprView::Ref(reference) => {
                    let same_vm = reference
                        .internal_domain()
                        .is_some_and(|owner| owner.same_vm(self.vm));
                    same_vm
                        .then(|| SemanticLocalIdentity::reference(reference.ids()))
                        .transpose()?
                }
                ReprView::Port(port) => port
                    .internal_domain()
                    .is_some_and(|owner| owner.same_vm(self.vm))
                    .then_some(SemanticLocalIdentity::Port { id: port.id() }),
                ReprView::Pid(pid) => pid
                    .internal_domain()
                    .is_some_and(|owner| owner.same_vm(self.vm))
                    .then_some(SemanticLocalIdentity::Pid {
                        id: pid.id(),
                        serial: pid.serial(),
                    }),
                _ => None,
            };
            match identity {
                Some(identity) => Ok(SemanticValue::Scalar(SemanticScalar::LocalIdentity(
                    identity,
                ))),
                None => self.current.value(term),
            }
        }
    }

    impl<'term, 'vm> ExactMapKeySemanticSource for SameVmCurrentTermSemanticSource<'term, 'vm> {
        type Object = BorrowedTermObject<'term>;

        fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            self.value(self.current.root)
        }

        fn object_header(
            &self,
            object: Self::Object,
        ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
            self.current.object_header(object)
        }

        fn native_record_field_name(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<&str, PersistentMapRejection> {
            self.current.native_record_field_name(object, index)
        }

        fn object_field_value(
            &self,
            object: Self::Object,
            index: usize,
        ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
            let field = match object.0.view() {
                ReprView::Fun(fun) if fun.kind == FunKind::Local => fun.env.get(index),
                ReprView::Tuple(fields) => fields.get(index),
                ReprView::NativeRecord(record) => record.fields.get(index).map(|(_, value)| value),
                ReprView::Cons(head, _) if index == 0 => Some(head),
                ReprView::Cons(_, tail) if index == 1 => Some(tail),
                _ => None,
            }
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            self.value(field)
        }
    }

    struct TestDomains {
        vm: VmIdentityDomain,
        _manifest_owner: ExternalManifestVmOwner,
        _manifest_domain: ExternalManifestDomain,
        _fragment_owner: FragmentVmOwner,
        fragment_domain: FragmentVmDomain,
    }

    impl TestDomains {
        fn new() -> Self {
            let vm = VmIdentityDomain::new();
            let (manifest_owner, manifest_domain) =
                ExternalManifestVmOwner::new(vm.clone()).unwrap();
            let (fragment_owner, fragment_domain) =
                FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
            Self {
                vm,
                _manifest_owner: manifest_owner,
                _manifest_domain: manifest_domain,
                _fragment_owner: fragment_owner,
                fragment_domain,
            }
        }

        fn root(
            &self,
            words: Vec<FragmentStorageWord>,
            starts: Vec<FragmentObjectStart>,
            root_shape: FragmentRootShape,
        ) -> (PersistentRoot, Weak<()>) {
            let manifest = self.fragment_domain.empty_local_manifest().unwrap();
            self.root_with_manifest(words, starts, root_shape, manifest)
        }

        fn root_with_manifest(
            &self,
            words: Vec<FragmentStorageWord>,
            starts: Vec<FragmentObjectStart>,
            root_shape: FragmentRootShape,
            manifest: super::super::fragment_lifecycle::LocalFragmentManifest,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
            let structural: StructuralFragmentSegment =
                proof.structural_fragment_segment(segment, extent, words, starts);
            let root: FragmentRootLocation =
                proof.fragment_root_location(root_shape, segment, WordOffset::new(0).unwrap());
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest)
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            let root = PersistentRoot::from_fragment_group(group, 0).unwrap();
            (root, weak)
        }

        fn module_literal_nested_map_building(
            &self,
        ) -> (
            LocalFragmentBuilding,
            ResolvedFragmentRoot,
            ResolvedFragmentRoot,
            ResolvedFragmentRoot,
        ) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = Vec::new();
            words.push(proof.fragment_header(ObjectKind::HamtMap, 66).unwrap());
            for key in 0_i64..33 {
                words.push(proof.fragment_small(key).unwrap());
                words.push(if key == 0 {
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(67).unwrap(),
                    )
                } else {
                    proof.fragment_small(100 + key).unwrap()
                });
            }
            words.extend([
                proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                proof.fragment_small(91).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(70).unwrap(),
                ),
                proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            ]);
            let starts = vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::HamtMap,
                ),
                proof.fragment_object_start(
                    WordOffset::new(67).unwrap(),
                    FragmentObjectShape::FlatMap,
                ),
                proof.fragment_object_start(
                    WordOffset::new(70).unwrap(),
                    FragmentObjectShape::Tuple,
                ),
            ];
            let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
            let structural = proof.structural_fragment_segment(segment, extent, words, starts);
            let roots = vec![
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(67).unwrap(),
                ),
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(70).unwrap(),
                ),
            ];
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let building = self
                .fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap();
            let top = building.module_literal_resolve_root(0).unwrap();
            let nested = building.module_literal_resolve_root(1).unwrap();
            let leaf = building.module_literal_resolve_root(2).unwrap();
            (building, top, nested, leaf)
        }

        fn external_identity_root(
            &self,
            kind: ObjectKind,
            source: &FragmentExternalIdentitySourceGroup,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut builder = self.fragment_domain.begin_manifest().unwrap();
            let lease_id = builder
                .acquire_external_identity(source, segment, WordOffset::new(2).unwrap())
                .unwrap();
            let shape = match kind {
                ObjectKind::Ref => FragmentObjectShape::Ref,
                ObjectKind::Port => FragmentObjectShape::Port,
                ObjectKind::Pid => FragmentObjectShape::Pid,
                _ => panic!("ordinary external identity kind is closed"),
            };
            self.root_with_manifest(
                vec![
                    proof.fragment_header(kind, 2).unwrap(),
                    proof.fragment_bigint_limb(
                        super::super::structural_fragment::FRAGMENT_EXTERNAL_IDENTITY_MARKER,
                    ),
                    proof.fragment_bigint_limb(u64::from(lease_id.get().get())),
                ],
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
                FragmentRootShape::Boxed,
                builder.seal(),
            )
        }

        fn external_ref(&self, identity: Ref) -> (PersistentRoot, Weak<()>) {
            let source = self
                .fragment_domain
                .begin_external_ref_source(identity)
                .unwrap();
            self.external_identity_root(ObjectKind::Ref, &source)
        }

        fn external_port(&self, identity: Port) -> (PersistentRoot, Weak<()>) {
            let source = self
                .fragment_domain
                .begin_external_port_source(identity)
                .unwrap();
            self.external_identity_root(ObjectKind::Port, &source)
        }

        fn external_pid(&self, identity: Pid) -> (PersistentRoot, Weak<()>) {
            let source = self
                .fragment_domain
                .begin_external_pid_source(identity)
                .unwrap();
            self.external_identity_root(ObjectKind::Pid, &source)
        }

        fn leased_binary(
            &self,
            storage: BinaryStorage,
            kind: ObjectKind,
            bit_len: u64,
            bit_start: u64,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let shape = match kind {
                ObjectKind::Binary => FragmentObjectShape::Binary,
                ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                _ => panic!("leased binary fixture requires a binary family"),
            };
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire(&source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(5).unwrap(),
                vec![
                    proof.fragment_header(kind, 4).unwrap(),
                    proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
                    proof.fragment_bigint_limb(bit_len),
                    proof.fragment_bigint_limb(bit_start),
                    proof.fragment_bigint_limb(u64::from(id.get().get())),
                ],
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
        }

        fn binary_alias(
            &self,
            storage: BinaryStorage,
            kind: ObjectKind,
            bit_len: u64,
            bit_start: u64,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let shape = match kind {
                ObjectKind::Binary => FragmentObjectShape::Binary,
                ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                _ => panic!("binary alias fixture requires a binary family"),
            };
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire(&source, segment, WordOffset::new(9).unwrap())
                .unwrap();
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(10).unwrap(),
                vec![
                    proof.fragment_header(kind, 4).unwrap(),
                    proof.fragment_bigint_limb(super::super::BINARY_WINDOW_ALIAS),
                    proof.fragment_bigint_limb(bit_len),
                    proof.fragment_bigint_limb(bit_start),
                    proof.fragment_local(
                        super::super::FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(5).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                    proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
                    proof.fragment_bigint_limb(520),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(u64::from(id.get().get())),
                ],
                vec![
                    proof.fragment_object_start(WordOffset::new(0).unwrap(), shape),
                    proof.fragment_object_start(
                        WordOffset::new(5).unwrap(),
                        FragmentObjectShape::Binary,
                    ),
                ],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
        }

        fn inline_binary(&self, bytes: &[u8], bit_len: u64) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let kind = if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            };
            let shape = if bit_len.is_multiple_of(8) {
                FragmentObjectShape::Binary
            } else {
                FragmentObjectShape::BitBinary
            };
            let word_count = usize::try_from(bit_len.div_ceil(64)).unwrap();
            let mut words = vec![
                proof
                    .fragment_header(kind, u64::try_from(word_count + 2).unwrap())
                    .unwrap(),
                proof.fragment_bigint_limb(super::super::BINARY_WINDOW_INLINE),
                proof.fragment_bigint_limb(bit_len),
            ];
            for word_index in 0..word_count {
                let mut word = 0_u64;
                for offset in 0..64_u64 {
                    let index = u64::try_from(word_index).unwrap() * 64 + offset;
                    if index >= bit_len {
                        break;
                    }
                    let byte = bytes[usize::try_from(index / 8).unwrap()];
                    let bit = u64::from((byte >> (7 - (index % 8))) & 1);
                    word |= bit << (63 - offset);
                }
                words.push(proof.fragment_bigint_limb(word));
            }
            self.root(
                words,
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
                FragmentRootShape::Boxed,
            )
        }

        fn tuple_with_leased_binary_sibling(
            &self,
            storage: BinaryStorage,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire(&source, segment, WordOffset::new(6).unwrap())
                .unwrap();
            drop(source);
            let words = vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_small(17).unwrap(),
                proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(520),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(u64::from(id.get().get())),
            ];
            let starts = vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::Binary,
                ),
            ];
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(7).unwrap(),
                words,
                starts,
            );
            let roots = [
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
            ];
            let mut candidate =
                proof.fragment_storage_seal_candidate(vec![structural], roots.into());
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
        }

        fn tuple_with_inline_binary(&self, byte: u8) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::Binary, 3).unwrap(),
                    proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
                    proof.fragment_bigint_limb(8),
                    proof.fragment_bigint_limb(u64::from(byte) << 56),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Binary,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn resource(&self, resource: ResourceRef) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.resource_graph(
                resource,
                vec![
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                )],
                FragmentRootShape::Boxed,
                1,
            )
        }

        fn magic_ref(
            &self,
            identity: crate::Ref,
            payload: MagicPayload,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.magic_graph(
                identity,
                payload,
                vec![
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::MagicRef,
                )],
                FragmentRootShape::Boxed,
                1,
            )
        }

        fn magic_graph(
            &self,
            identity: crate::Ref,
            payload: MagicPayload,
            mut words: Vec<FragmentStorageWord>,
            starts: Vec<FragmentObjectStart>,
            root_shape: FragmentRootShape,
            magic_payload_offset: u64,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_magic_source(identity, payload)
                .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire_magic(
                    &source,
                    segment,
                    WordOffset::new(magic_payload_offset).unwrap(),
                )
                .unwrap();
            drop(source);
            words[usize::try_from(magic_payload_offset).unwrap()] =
                proof.fragment_magic_lease_id(id.get()).unwrap();
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
                words,
                starts,
            );
            let root =
                proof.fragment_root_location(root_shape, segment, WordOffset::new(0).unwrap());
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
        }

        fn tuple_with_magic_ref(
            &self,
            identity: crate::Ref,
            payload: MagicPayload,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            self.magic_graph(
                identity,
                payload,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::MagicRef,
                    ),
                ],
                FragmentRootShape::Boxed,
                3,
            )
        }

        fn cons_with_magic_ref(
            &self,
            identity: crate::Ref,
            payload: MagicPayload,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            self.magic_graph(
                identity,
                payload,
                vec![
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_nil(),
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::MagicRef,
                    ),
                ],
                FragmentRootShape::Cons,
                3,
            )
        }

        fn native_record_with_magic_ref(
            &self,
            identity: crate::Ref,
            payload: MagicPayload,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("magic_record_module"));
            let name = atom_registry::intern_atom(&Atom::known("magic_record"));
            let field = atom_registry::intern_atom(&Atom::known("magic"));
            self.magic_graph(
                identity,
                payload,
                vec![
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(name.index()).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_atom(field.index()).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(6).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(6).unwrap(),
                        FragmentObjectShape::MagicRef,
                    ),
                ],
                FragmentRootShape::Boxed,
                7,
            )
        }

        fn resource_graph(
            &self,
            resource: ResourceRef,
            mut words: Vec<FragmentStorageWord>,
            starts: Vec<FragmentObjectStart>,
            root_shape: FragmentRootShape,
            resource_payload_offset: u64,
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_resource_source(resource)
                .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire_resource(
                    &source,
                    segment,
                    WordOffset::new(resource_payload_offset).unwrap(),
                )
                .unwrap();
            drop(source);
            words[usize::try_from(resource_payload_offset).unwrap()] =
                proof.fragment_resource_lease_id(id.get()).unwrap();
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
                words,
                starts,
            );
            let root =
                proof.fragment_root_location(root_shape, segment, WordOffset::new(0).unwrap());
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            (PersistentRoot::from_fragment_group(group, 0).unwrap(), weak)
        }

        fn tuple_with_resource(&self, resource: ResourceRef) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            self.resource_graph(
                resource,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Resource,
                    ),
                ],
                FragmentRootShape::Boxed,
                3,
            )
        }

        fn cons_with_resource(&self, resource: ResourceRef) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            self.resource_graph(
                resource,
                vec![
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_nil(),
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Resource,
                    ),
                ],
                FragmentRootShape::Cons,
                3,
            )
        }

        fn native_record_with_resource(&self, resource: ResourceRef) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("resource_record_module"));
            let name = atom_registry::intern_atom(&Atom::known("resource_record"));
            let field = atom_registry::intern_atom(&Atom::known("resource"));
            self.resource_graph(
                resource,
                vec![
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(name.index()).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_atom(field.index()).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(6).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(6).unwrap(),
                        FragmentObjectShape::Resource,
                    ),
                ],
                FragmentRootShape::Boxed,
                7,
            )
        }

        fn tuple_of_smalls(&self, values: &[i64]) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::Tuple, u64::try_from(values.len()).unwrap())
                    .unwrap(),
            ];
            words.extend(
                values
                    .iter()
                    .map(|value| proof.fragment_small(*value).unwrap()),
            );
            self.root(
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
                FragmentRootShape::Boxed,
            )
        }

        fn flat_map_of_small_pairs(&self, pairs: &[(i64, i64)]) -> (PersistentRoot, Weak<()>) {
            self.structural_map_of_small_pairs(FragmentObjectShape::FlatMap, pairs)
        }

        fn hamt_map_of_small_pairs(&self, pairs: &[(i64, i64)]) -> (PersistentRoot, Weak<()>) {
            self.structural_map_of_small_pairs(FragmentObjectShape::HamtMap, pairs)
        }

        fn structural_map_of_small_pairs(
            &self,
            shape: FragmentObjectShape,
            pairs: &[(i64, i64)],
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let field_count = pairs.len().checked_mul(2).unwrap();
            let kind = match shape {
                FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
                FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
                _ => panic!("structural map fixture requires a map shape"),
            };
            let mut words = vec![
                proof
                    .fragment_header(kind, u64::try_from(field_count).unwrap())
                    .unwrap(),
            ];
            for (key, value) in pairs {
                words.push(proof.fragment_small(*key).unwrap());
                words.push(proof.fragment_small(*value).unwrap());
            }
            self.root(
                words,
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
                FragmentRootShape::Boxed,
            )
        }

        #[allow(
            clippy::too_many_arguments,
            reason = "the fixture spells every BEAM fun metadata field explicitly"
        )]
        fn fun_of_smalls(
            &self,
            kind: FunKind,
            module_name: &str,
            function_name: &str,
            arity: u32,
            fun_label: u32,
            index: u32,
            old_index: i32,
            old_uniq: u32,
            new_uniq: Option<[u8; 16]>,
            creator: bool,
            env: &[i64],
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let module = atom_registry::intern_atom(&Atom::known(module_name));
            let function = atom_registry::intern_atom(&Atom::known(function_name));
            let mut words = Vec::with_capacity(1 + FRAGMENT_FUN_METADATA_WORDS + env.len());
            words.push(
                proof
                    .fragment_header(
                        ObjectKind::Fun,
                        u64::try_from(FRAGMENT_FUN_METADATA_WORDS + env.len()).unwrap(),
                    )
                    .unwrap(),
            );
            words.push(proof.fragment_bigint_limb(match kind {
                FunKind::Local => 0,
                FunKind::External => 1,
            }));
            words.push(proof.fragment_atom(module.index()).unwrap());
            words.push(proof.fragment_atom(function.index()).unwrap());
            words.push(proof.fragment_bigint_limb(u64::from(arity)));
            words.push(proof.fragment_bigint_limb(u64::from(fun_label)));
            words.push(proof.fragment_bigint_limb(u64::from(index)));
            words.push(proof.fragment_bigint_limb(u64::from(old_index as u32)));
            words.push(proof.fragment_bigint_limb(u64::from(old_uniq)));
            let (present, low, high) = match new_uniq {
                Some(bytes) => (
                    1,
                    u64::from_le_bytes(bytes[..8].try_into().unwrap()),
                    u64::from_le_bytes(bytes[8..].try_into().unwrap()),
                ),
                None => (0, 0, 0),
            };
            words.push(proof.fragment_bigint_limb(present));
            words.push(proof.fragment_bigint_limb(low));
            words.push(proof.fragment_bigint_limb(high));
            words.push(proof.fragment_bigint_limb(u64::from(creator)));
            words.push(proof.fragment_bigint_limb(0));
            words.push(proof.fragment_bigint_limb(0));
            words.extend(
                env.iter()
                    .map(|value| proof.fragment_small(*value).unwrap()),
            );
            self.root(
                words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Fun,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn nested_fun_chain(&self, depth: usize) -> (PersistentRoot, Weak<()>) {
            assert!(depth > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("deep_fragment_fun_module"));
            let function = atom_registry::intern_atom(&Atom::known("deep_fragment_fun_function"));
            let words_per_fun = 1 + FRAGMENT_FUN_METADATA_WORDS + 1;
            let mut words = Vec::with_capacity(depth * words_per_fun);
            let mut starts = Vec::with_capacity(depth);
            for index in 0..depth {
                let offset = index * words_per_fun;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    FragmentObjectShape::Fun,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::Fun, 15).unwrap(),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(function.index()).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_bigint_limb(17),
                    proof.fragment_bigint_limb(3),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(91),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                ]);
                words.push(if index + 1 == depth {
                    proof.fragment_small(91).unwrap()
                } else {
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(u64::try_from(offset + words_per_fun).unwrap()).unwrap(),
                    )
                });
            }
            self.root(words, starts, FragmentRootShape::Boxed)
        }

        fn compound_with_flat_map(
            &self,
            container: FragmentObjectShape,
            pairs: &[(i64, i64)],
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let field_count = pairs.len().checked_mul(2).unwrap();
            let mut map_words = vec![
                proof
                    .fragment_header(ObjectKind::FlatMap, u64::try_from(field_count).unwrap())
                    .unwrap(),
            ];
            for (key, value) in pairs {
                map_words.push(proof.fragment_small(*key).unwrap());
                map_words.push(proof.fragment_small(*value).unwrap());
            }
            let (mut words, map_offset, root_shape) = match container {
                FragmentObjectShape::Tuple => (
                    vec![
                        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(2).unwrap(),
                        ),
                    ],
                    2,
                    FragmentRootShape::Boxed,
                ),
                FragmentObjectShape::Cons => (
                    vec![
                        proof.fragment_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new(2).unwrap(),
                        ),
                        proof.fragment_nil(),
                    ],
                    2,
                    FragmentRootShape::Cons,
                ),
                FragmentObjectShape::NativeRecord => {
                    let module =
                        atom_registry::intern_atom(&Atom::known("fragment_map_container_module"));
                    let name =
                        atom_registry::intern_atom(&Atom::known("fragment_map_container_record"));
                    let field = atom_registry::intern_atom(&Atom::known("map"));
                    (
                        vec![
                            proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                            proof.fragment_atom(module.index()).unwrap(),
                            proof.fragment_atom(name.index()).unwrap(),
                            proof.fragment_bigint_limb(1),
                            proof.fragment_atom(field.index()).unwrap(),
                            proof.fragment_local(
                                FragmentReferenceKind::Boxed,
                                segment,
                                WordOffset::new(6).unwrap(),
                            ),
                        ],
                        6,
                        FragmentRootShape::Boxed,
                    )
                }
                _ => panic!("fixture container must be tuple, cons, or native record"),
            };
            words.extend(map_words);
            self.root(
                words,
                vec![
                    proof.fragment_object_start(WordOffset::new(0).unwrap(), container),
                    proof.fragment_object_start(
                        WordOffset::new(map_offset).unwrap(),
                        FragmentObjectShape::FlatMap,
                    ),
                ],
                root_shape,
            )
        }

        fn nested_structural_map_chain(
            &self,
            shape: FragmentObjectShape,
            depth: usize,
        ) -> (PersistentRoot, Weak<()>) {
            assert!(depth > 0);
            let kind = match shape {
                FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
                FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
                _ => panic!("nested structural-map fixture requires a map shape"),
            };
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = Vec::with_capacity(depth * 3);
            let mut starts = Vec::with_capacity(depth);
            for index in 0..depth {
                let offset = index * 3;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    shape,
                ));
                words.push(proof.fragment_header(kind, 2).unwrap());
                words.push(proof.fragment_small(0).unwrap());
                if index + 1 == depth {
                    words.push(proof.fragment_small(91).unwrap());
                } else {
                    words.push(proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(u64::try_from(offset + 3).unwrap()).unwrap(),
                    ));
                }
            }
            self.root(words, starts, FragmentRootShape::Boxed)
        }

        fn boxed_float(&self, value: f64) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::Float, 1).unwrap(),
                    proof.fragment_float_payload(value).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Float,
                )],
                FragmentRootShape::Boxed,
            )
        }

        fn boxed_bigint(&self, value: &NumBigInt) -> (PersistentRoot, Weak<()>) {
            CanonicalBigInt::new(value).expect("test bignum must be canonical boxed integer");
            let proof = execution_word_proof();
            let sign = match value.sign() {
                NumBigIntSign::Minus => FragmentBigIntSign::Negative,
                NumBigIntSign::Plus => FragmentBigIntSign::Positive,
                NumBigIntSign::NoSign => unreachable!("zero is not a boxed integer"),
            };
            let limbs: Vec<_> = value.iter_u64_digits().collect();
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::BigInt, u64::try_from(limbs.len() + 1).unwrap())
                    .unwrap(),
                proof.fragment_bigint_sign(sign),
            ];
            words.extend(
                limbs
                    .into_iter()
                    .map(|limb| proof.fragment_bigint_limb(limb)),
            );
            self.root(
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::BigInt,
                )],
                FragmentRootShape::Boxed,
            )
        }

        fn local_ref(&self, words: &[u32]) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let payload: Vec<_> = words
                .iter()
                .copied()
                .map(|word| proof.fragment_bigint_limb(u64::from(word)))
                .collect();
            let mut encoded = vec![
                proof
                    .fragment_header(ObjectKind::Ref, u64::try_from(payload.len()).unwrap())
                    .unwrap(),
            ];
            encoded.extend(payload);
            self.root(
                encoded,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Ref,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn local_port(&self, id: u64) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::Port, 1).unwrap(),
                    proof.fragment_bigint_limb(id),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Port,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn local_pid(&self, id: u32, serial: u32) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
                    proof.fragment_bigint_limb(u64::from(id)),
                    proof.fragment_bigint_limb(u64::from(serial)),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Pid,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn tuple_with_local_ref(&self, words: &[u32]) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut encoded = vec![
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(2).unwrap(),
                ),
                proof
                    .fragment_header(ObjectKind::Ref, u64::try_from(words.len()).unwrap())
                    .unwrap(),
            ];
            encoded.extend(
                words
                    .iter()
                    .copied()
                    .map(|word| proof.fragment_bigint_limb(u64::from(word))),
            );
            self.root(
                encoded,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Ref,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn cons_with_local_port(&self, id: u64) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            self.root(
                vec![
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(2).unwrap(),
                    ),
                    proof.fragment_nil(),
                    proof.fragment_header(ObjectKind::Port, 1).unwrap(),
                    proof.fragment_bigint_limb(id),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Port,
                    ),
                ],
                FragmentRootShape::Cons,
            )
        }

        fn native_record_with_local_pid(&self, id: u32, serial: u32) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("identity_record_module"));
            let name = atom_registry::intern_atom(&Atom::known("identity_record"));
            let field = atom_registry::intern_atom(&Atom::known("pid"));
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(name.index()).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_atom(field.index()).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(6).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
                    proof.fragment_bigint_limb(u64::from(id)),
                    proof.fragment_bigint_limb(u64::from(serial)),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(6).unwrap(),
                        FragmentObjectShape::Pid,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn numeric_dag_tuple(
            &self,
            integer: &NumBigInt,
            float: f64,
            shared_integer: bool,
        ) -> (PersistentRoot, Weak<()>) {
            CanonicalBigInt::new(integer).expect("test bignum must be canonical boxed integer");
            assert!(float.is_finite());
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let sign = match integer.sign() {
                NumBigIntSign::Minus => FragmentBigIntSign::Negative,
                NumBigIntSign::Plus => FragmentBigIntSign::Positive,
                NumBigIntSign::NoSign => unreachable!("zero is not a boxed integer"),
            };
            let limbs: Vec<_> = integer.iter_u64_digits().collect();
            let bigint_words = u64::try_from(limbs.len() + 2).unwrap();
            let first_bigint_offset = 4_u64;
            let second_bigint_offset = if shared_integer {
                first_bigint_offset
            } else {
                first_bigint_offset + bigint_words
            };
            let float_offset = second_bigint_offset + bigint_words;
            let mut words = vec![
                proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(first_bigint_offset).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(second_bigint_offset).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(float_offset).unwrap(),
                ),
            ];
            let append_bigint = |words: &mut Vec<FragmentStorageWord>| {
                words.push(
                    proof
                        .fragment_header(
                            ObjectKind::BigInt,
                            u64::try_from(limbs.len() + 1).unwrap(),
                        )
                        .unwrap(),
                );
                words.push(proof.fragment_bigint_sign(sign));
                words.extend(
                    limbs
                        .iter()
                        .copied()
                        .map(|limb| proof.fragment_bigint_limb(limb)),
                );
            };
            append_bigint(&mut words);
            if !shared_integer {
                append_bigint(&mut words);
            }
            words.extend([
                proof.fragment_header(ObjectKind::Float, 1).unwrap(),
                proof.fragment_float_payload(float).unwrap(),
            ]);

            let mut starts = vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(
                    WordOffset::new(first_bigint_offset).unwrap(),
                    FragmentObjectShape::BigInt,
                ),
            ];
            if !shared_integer {
                starts.push(proof.fragment_object_start(
                    WordOffset::new(second_bigint_offset).unwrap(),
                    FragmentObjectShape::BigInt,
                ));
            }
            starts.push(proof.fragment_object_start(
                WordOffset::new(float_offset).unwrap(),
                FragmentObjectShape::Float,
            ));
            self.root(words, starts, FragmentRootShape::Boxed)
        }

        fn atom_tuple(&self, atom: &Atom) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let atom_index = atom_registry::intern_atom(atom).index();
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_atom(atom_index).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
                FragmentRootShape::Boxed,
            )
        }

        fn native_record_of_smalls(
            &self,
            module: &str,
            name: &str,
            is_exported: bool,
            fields: &[(&str, i64)],
        ) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let module = atom_registry::intern_atom(&Atom::known(module));
            let name = atom_registry::intern_atom(&Atom::known(name));
            let mut words = vec![
                proof
                    .fragment_header(
                        ObjectKind::NativeRecord,
                        u64::try_from(3 + fields.len() * 2).unwrap(),
                    )
                    .unwrap(),
                proof.fragment_atom(module.index()).unwrap(),
                proof.fragment_atom(name.index()).unwrap(),
                proof.fragment_bigint_limb(u64::from(is_exported)),
            ];
            words.extend(fields.iter().map(|(field, _)| {
                proof
                    .fragment_atom(atom_registry::intern_atom(&Atom::known(field)).index())
                    .unwrap()
            }));
            words.extend(
                fields
                    .iter()
                    .map(|(_, value)| proof.fragment_small(*value).unwrap()),
            );
            self.root(
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::NativeRecord,
                )],
                FragmentRootShape::Boxed,
            )
        }

        fn native_record_dag(&self, shared: bool) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("record_dag_module"));
            let name = atom_registry::intern_atom(&Atom::known("record_dag_name"));
            let left = atom_registry::intern_atom(&Atom::known("left"));
            let right = atom_registry::intern_atom(&Atom::known("right"));
            let second_cons = if shared { 8 } else { 10 };
            let mut words = vec![
                proof.fragment_header(ObjectKind::NativeRecord, 7).unwrap(),
                proof.fragment_atom(module.index()).unwrap(),
                proof.fragment_atom(name.index()).unwrap(),
                proof.fragment_bigint_limb(1),
                proof.fragment_atom(left.index()).unwrap(),
                proof.fragment_atom(right.index()).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(8).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(second_cons).unwrap(),
                ),
                proof.fragment_small(7).unwrap(),
                proof.fragment_nil(),
            ];
            let mut starts = vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::NativeRecord,
                ),
                proof.fragment_object_start(WordOffset::new(8).unwrap(), FragmentObjectShape::Cons),
            ];
            if !shared {
                words.extend([proof.fragment_small(7).unwrap(), proof.fragment_nil()]);
                starts.push(proof.fragment_object_start(
                    WordOffset::new(10).unwrap(),
                    FragmentObjectShape::Cons,
                ));
            }
            self.root(words, starts, FragmentRootShape::Boxed)
        }

        fn native_record_with_binary_value(&self) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("record_binary_module"));
            let name = atom_registry::intern_atom(&Atom::known("record_binary_name"));
            let field = atom_registry::intern_atom(&Atom::known("payload"));
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(name.index()).unwrap(),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_atom(field.index()).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(6).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::Binary, 2).unwrap(),
                    proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(6).unwrap(),
                        FragmentObjectShape::Binary,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn nested_native_record(&self) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let outer_module = atom_registry::intern_atom(&Atom::known("outer_record_module"));
            let outer_name = atom_registry::intern_atom(&Atom::known("outer_record"));
            let child = atom_registry::intern_atom(&Atom::known("child"));
            let inner_module = atom_registry::intern_atom(&Atom::known("inner_record_module"));
            let inner_name = atom_registry::intern_atom(&Atom::known("inner_record"));
            let value = atom_registry::intern_atom(&Atom::known("value"));
            self.root(
                vec![
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(outer_module.index()).unwrap(),
                    proof.fragment_atom(outer_name.index()).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_atom(child.index()).unwrap(),
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(6).unwrap(),
                    ),
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(inner_module.index()).unwrap(),
                    proof.fragment_atom(inner_name.index()).unwrap(),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_atom(value.index()).unwrap(),
                    proof.fragment_small(9).unwrap(),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(6).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                ],
                FragmentRootShape::Boxed,
            )
        }

        fn proper_list(&self, values: &[i64]) -> (PersistentRoot, Weak<()>) {
            assert!(!values.is_empty());
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = Vec::with_capacity(values.len() * 2);
            let mut starts = Vec::with_capacity(values.len());
            for (index, value) in values.iter().enumerate() {
                let offset = u64::try_from(index * 2).unwrap();
                starts.push(proof.fragment_object_start(
                    WordOffset::new(offset).unwrap(),
                    FragmentObjectShape::Cons,
                ));
                words.push(proof.fragment_small(*value).unwrap());
                if index + 1 == values.len() {
                    words.push(proof.fragment_nil());
                } else {
                    words.push(proof.fragment_local(
                        FragmentReferenceKind::Cons,
                        segment,
                        WordOffset::new(offset + 2).unwrap(),
                    ));
                }
            }
            self.root(words, starts, FragmentRootShape::Cons)
        }

        fn improper_list(&self, head: i64, tail: i64) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            self.root(
                vec![
                    proof.fragment_small(head).unwrap(),
                    proof.fragment_small(tail).unwrap(),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                ],
                FragmentRootShape::Cons,
            )
        }

        fn dag_tuple(&self, shared: bool) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let second_cons = if shared { 3 } else { 5 };
            let mut words = vec![
                proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(3).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(second_cons).unwrap(),
                ),
                proof.fragment_small(7).unwrap(),
                proof.fragment_nil(),
            ];
            let mut starts = vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(3).unwrap(), FragmentObjectShape::Cons),
            ];
            if !shared {
                words.extend([proof.fragment_small(7).unwrap(), proof.fragment_nil()]);
                starts.push(
                    proof.fragment_object_start(
                        WordOffset::new(5).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                );
            }
            self.root(words, starts, FragmentRootShape::Boxed)
        }
    }

    struct PersistentMapTestResource {
        closed: AtomicBool,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for PersistentMapTestResource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    impl ErasedResource for PersistentMapTestResource {
        fn is_closed(&self) -> bool {
            self.closed.load(AtomicOrdering::Relaxed)
        }

        fn force_close(&self) {
            self.closed.store(true, AtomicOrdering::Relaxed);
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn counted_resource(drops: Arc<AtomicUsize>) -> ResourceRef {
        ResourceRef::from_erased(
            Arc::new(PersistentMapTestResource {
                closed: AtomicBool::new(false),
                drops,
            }),
            "persistent-map-test-resource",
        )
    }

    struct TrackedPersistentMapMagic {
        drops: Arc<AtomicUsize>,
        saves: Arc<AtomicUsize>,
    }

    impl Drop for TrackedPersistentMapMagic {
        fn drop(&mut self) {
            self.drops.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    fn track_persistent_map_magic_save(
        opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &crate::Ref,
    ) -> Result<(), crate::MagicReferenceSaveError> {
        opaque
            .downcast_ref::<TrackedPersistentMapMagic>()
            .expect("persistent-map Magic save probe type")
            .saves
            .fetch_add(1, AtomicOrdering::Relaxed);
        Ok(())
    }

    fn tracked_magic_payload(
        drops: Arc<AtomicUsize>,
        saves: Arc<AtomicUsize>,
    ) -> (MagicPayload, Weak<TrackedPersistentMapMagic>) {
        let program = Arc::new(TrackedPersistentMapMagic { drops, saves });
        let weak = Arc::downgrade(&program);
        (
            MagicPayload::with_save_hook(program, track_persistent_map_magic_save),
            weak,
        )
    }

    struct HostilePersistentMapMagic(Arc<AtomicUsize>);

    impl Drop for HostilePersistentMapMagic {
        fn drop(&mut self) {
            self.0.fetch_add(1, AtomicOrdering::Relaxed);
            panic!("hostile persistent-map Magic destructor");
        }
    }

    struct HostilePersistentMapResource {
        drops: Arc<AtomicUsize>,
    }

    impl Drop for HostilePersistentMapResource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, AtomicOrdering::Relaxed);
            panic!("hostile persistent-map resource destructor");
        }
    }

    impl ErasedResource for HostilePersistentMapResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn hostile_resource(drops: Arc<AtomicUsize>) -> ResourceRef {
        ResourceRef::from_erased(
            Arc::new(HostilePersistentMapResource { drops }),
            "hostile-persistent-map-resource",
        )
    }

    fn small(value: i64) -> PersistentRoot {
        PersistentRoot::inline(PortableImmediate::small(value).unwrap())
    }

    fn raw_hamt_order_lineage() -> PersistentMapOrderLineage {
        PersistentMapOrderLineage::HamtDynamic
    }

    fn terminal_store_with_value(
        vm: &VmIdentityDomain,
        value: PersistentRoot,
    ) -> PersistentMapStore {
        let key = small(0);
        let mut workspace = PersistentSemanticWorkspace::default();
        let hash = workspace.hash_root(&FixedMapKeyState, &key).unwrap();
        let map = match OtpHamtMap::build_preplanned(
            vec![PreplannedRow::new(MapKeyHash64::from_raw(hash), key, value)],
            &PersistentSemantics,
            &mut workspace,
        ) {
            Ok(map) => map,
            Err(_) => panic!("single terminal Store row must build"),
        };
        PersistentMapStore {
            vm: vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        }
    }

    fn terminal_store_with_sorted_pair(
        vm: &VmIdentityDomain,
        nested_value: PersistentRoot,
    ) -> PersistentMapStore {
        let mut workspace = PersistentSemanticWorkspace::default();
        let mut rows = vec![(small(0), nested_value), (small(1), small(-1))]
            .into_iter()
            .map(|(key, value)| {
                let hash = workspace.hash_root(&FixedMapKeyState, &key).unwrap();
                (hash, key, value)
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(hash, _, _)| *hash);
        let rows = rows
            .into_iter()
            .map(|(hash, key, value)| PreplannedRow::new(MapKeyHash64::from_raw(hash), key, value))
            .collect();
        let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
            Ok(map) => map,
            Err(_) => panic!("two-row terminal Store must build"),
        };
        PersistentMapStore {
            vm: vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        }
    }

    fn forced_collision_store(
        vm: &VmIdentityDomain,
        pairs: Vec<(PersistentRoot, PersistentRoot)>,
    ) -> PersistentMapStore {
        let rows = pairs
            .into_iter()
            .map(|(key, value)| PreplannedRow::new(MapKeyHash64::from_raw(37), key, value))
            .collect();
        let mut workspace = PersistentSemanticWorkspace::default();
        let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
            Ok(map) => map,
            Err(_) => panic!("sorted forced-collision rows must build"),
        };
        PersistentMapStore {
            vm: vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        }
    }

    fn nil() -> PersistentRoot {
        PersistentRoot::inline(PortableImmediate::nil())
    }

    fn atom(name: &str) -> PersistentRoot {
        PersistentRoot::inline(PortableImmediate::atom(Atom::known(name)))
    }

    fn native_record_term(
        module: &str,
        name: &str,
        is_exported: bool,
        fields: &[(&str, i64)],
    ) -> Term {
        Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known(module)),
            name: atom_registry::intern_atom(&Atom::known(name)),
            is_exported,
            fields: fields
                .iter()
                .map(|(field, value)| {
                    (
                        atom_registry::intern_atom(&Atom::known(field)),
                        Term::int(*value),
                    )
                })
                .collect(),
        })
    }

    type ExactCompareAdmittedRows = (
        Vec<(PersistentRoot, PersistentRoot)>,
        Vec<(Term, Term)>,
        Vec<Weak<()>>,
    );

    fn exact_compare_admitted_rows(
        domains: &TestDomains,
        resource: &ResourceRef,
    ) -> ExactCompareAdmittedRows {
        let bigint = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(17_u8);
        let (bigint_root, bigint_probe) = domains.boxed_bigint(&bigint);
        let (float_root, float_probe) = domains.boxed_float(-0.0);
        let (reference_root, reference_probe) = domains.local_ref(&[13, 17, 19]);
        let (resource_root, resource_probe) = domains.resource(resource.clone());
        let (port_root, port_probe) = domains.local_port(23);
        let (pid_root, pid_probe) = domains.local_pid(29, 31);
        let (tuple_root, tuple_probe) = domains.tuple_of_smalls(&[37, 41]);
        let (record_root, record_probe) = domains.nested_native_record();
        let (cons_root, cons_probe) = domains.proper_list(&[43, 47]);
        let nested_record_term = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("outer_record_module")),
            name: atom_registry::intern_atom(&Atom::known("outer_record")),
            is_exported: true,
            fields: vec![(
                atom_registry::intern_atom(&Atom::known("child")),
                Term::native_record(NativeRecord {
                    module: atom_registry::intern_atom(&Atom::known("inner_record_module")),
                    name: atom_registry::intern_atom(&Atom::known("inner_record")),
                    is_exported: false,
                    fields: vec![(
                        atom_registry::intern_atom(&Atom::known("value")),
                        Term::int(9),
                    )],
                }),
            )],
        });
        let roots = vec![
            (small(-5), small(0)),
            (bigint_root, small(1)),
            (float_root, small(2)),
            (atom("exact_compare_atom"), small(3)),
            (reference_root, small(4)),
            (resource_root, small(5)),
            (port_root, small(6)),
            (pid_root, small(7)),
            (tuple_root, small(8)),
            (record_root, small(9)),
            (nil(), small(10)),
            (cons_root, small(11)),
        ];
        let terms = vec![
            (Term::int(-5), Term::int(0)),
            (Term::bigint(bigint), Term::int(1)),
            (Term::float(-0.0), Term::int(2)),
            (Term::atom(Atom::known("exact_compare_atom")), Term::int(3)),
            (
                Term::from(domains.vm.mint_ref_words(&[13, 17, 19]).unwrap()),
                Term::int(4),
            ),
            (Term::resource(resource.clone()), Term::int(5)),
            (Term::from(domains.vm.mint_port(23).unwrap()), Term::int(6)),
            (
                Term::from(domains.vm.mint_pid(29, 31).unwrap()),
                Term::int(7),
            ),
            (
                Term::tuple(vec![Term::int(37), Term::int(41)]),
                Term::int(8),
            ),
            (nested_record_term, Term::int(9)),
            (Term::nil(), Term::int(10)),
            (
                Term::cons(Term::int(43), Term::cons(Term::int(47), Term::nil())),
                Term::int(11),
            ),
        ];
        (
            roots,
            terms,
            vec![
                bigint_probe,
                float_probe,
                reference_probe,
                resource_probe,
                port_probe,
                pid_probe,
                tuple_probe,
                record_probe,
                cons_probe,
            ],
        )
    }

    fn assert_small(root: &PersistentRoot, expected: i64) {
        assert_eq!(
            root.as_inline().and_then(PortableImmediate::as_small),
            Some(expected)
        );
    }

    fn assert_root_matches_current_term(root: &PersistentRoot, term: &Term) {
        let persistent = PersistentRootSemanticSource::new(root).unwrap();
        let current = CurrentTermSemanticSource { root: term };
        assert!(exact_semantic_equal(&persistent, &current).unwrap().0);
        assert_eq!(
            exact_semantic_compare(&persistent, &current).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &persistent)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &current).unwrap().0
        );
    }

    fn assert_root_matches_same_vm_current_term(
        root: &PersistentRoot,
        term: &Term,
        vm: &VmIdentityDomain,
    ) {
        let persistent = PersistentRootSemanticSource::new(root).unwrap();
        let current = SameVmCurrentTermSemanticSource::new(term, vm);
        assert!(exact_semantic_equal(&persistent, &current).unwrap().0);
        assert_eq!(
            exact_semantic_compare(&persistent, &current).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &persistent)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &current).unwrap().0
        );
    }

    fn physical_small_values(store: &PersistentMapStore) -> Vec<i64> {
        let mut cursor = store.cursor().unwrap();
        let mut values = Vec::with_capacity(store.len());
        while let Some((_, value)) = cursor.current() {
            values.push(value.as_inline().unwrap().as_small().unwrap());
            cursor.advance().unwrap();
        }
        values
    }

    #[test]
    fn family_admission_is_exhaustive_and_closed() {
        let admitted: Vec<_> = PersistentMapTermFamily::ALL
            .into_iter()
            .map(persistent_map_family_admission)
            .collect();
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(
                    admission,
                    PersistentMapFamilyAdmission::PortableImmediate
                ))
                .count(),
            3
        );
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(
                    admission,
                    PersistentMapFamilyAdmission::FragmentScalar
                ))
                .count(),
            9
        );
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(
                    admission,
                    PersistentMapFamilyAdmission::FragmentCompound
                ))
                .count(),
            6
        );
        assert_eq!(
            admitted
                .iter()
                .filter(|admission| matches!(admission, PersistentMapFamilyAdmission::Rejected(_)))
                .count(),
            2
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::BigInt),
            PersistentMapFamilyAdmission::FragmentScalar
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::Float),
            PersistentMapFamilyAdmission::FragmentScalar
        );
        let admitted_families: Vec<_> = PersistentMapTermFamily::ALL
            .into_iter()
            .filter(|family| {
                !matches!(
                    persistent_map_family_admission(*family),
                    PersistentMapFamilyAdmission::Rejected(_)
                )
            })
            .collect();
        assert_eq!(
            admitted_families,
            vec![
                PersistentMapTermFamily::Small,
                PersistentMapTermFamily::Atom,
                PersistentMapTermFamily::Nil,
                PersistentMapTermFamily::Cons,
                PersistentMapTermFamily::BigInt,
                PersistentMapTermFamily::Float,
                PersistentMapTermFamily::Ref,
                PersistentMapTermFamily::MagicRef,
                PersistentMapTermFamily::Fun,
                PersistentMapTermFamily::Port,
                PersistentMapTermFamily::Resource,
                PersistentMapTermFamily::Pid,
                PersistentMapTermFamily::Tuple,
                PersistentMapTermFamily::FlatMap,
                PersistentMapTermFamily::HamtMap,
                PersistentMapTermFamily::Binary,
                PersistentMapTermFamily::BitBinary,
                PersistentMapTermFamily::NativeRecord,
            ]
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::MagicRef),
            PersistentMapFamilyAdmission::FragmentScalar
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::Fun),
            PersistentMapFamilyAdmission::FragmentCompound
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::Resource),
            PersistentMapFamilyAdmission::FragmentScalar
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::HamtMap),
            PersistentMapFamilyAdmission::FragmentCompound
        );
        assert_eq!(
            persistent_map_family_admission(PersistentMapTermFamily::NativeRecord),
            PersistentMapFamilyAdmission::FragmentCompound
        );
        for family in [
            PersistentMapTermFamily::Binary,
            PersistentMapTermFamily::BitBinary,
        ] {
            assert_eq!(
                persistent_map_family_admission(family),
                PersistentMapFamilyAdmission::FragmentScalar
            );
        }
    }

    #[test]
    fn persistent_map_fragment_fun_matches_current_term_hash_order_and_lookup() {
        let domains = TestDomains::new();
        let module = atom_registry::intern_atom(&Atom::known("fragment_fun_semantic_module"));
        let function = atom_registry::intern_atom(&Atom::known("fragment_fun_semantic_function"));
        let uniq = core::array::from_fn(|index| index as u8);
        let (local, local_probe) = domains.fun_of_smalls(
            FunKind::Local,
            module.atom().as_str(),
            function.atom().as_str(),
            2,
            17,
            3,
            -8,
            91,
            Some(uniq),
            true,
            &[41, 43],
        );
        let local_term = Term::fun(crate::FunClosure {
            module: module.clone(),
            function: function.clone(),
            arity: 2,
            fun_label: 999,
            env: vec![Term::int(41), Term::int(43)],
            index: 3,
            old_index: 77,
            old_uniq: 91,
            new_uniq: Some(Box::new([0xa5; 16])),
            kind: FunKind::Local,
            creator: Some(domains.vm.mint_pid(0, 0).unwrap()),
        });
        assert_root_matches_current_term(&local, &local_term);

        let (same_local, same_local_probe) = domains.fun_of_smalls(
            FunKind::Local,
            module.atom().as_str(),
            function.atom().as_str(),
            2,
            200,
            3,
            100,
            91,
            None,
            false,
            &[41, 43],
        );
        let (external, external_probe) = domains.fun_of_smalls(
            FunKind::External,
            module.atom().as_str(),
            function.atom().as_str(),
            300,
            u32::MAX,
            0,
            0,
            0,
            None,
            false,
            &[],
        );
        let external_term = Term::fun(crate::FunClosure {
            module: module.clone(),
            function: function.clone(),
            arity: 300,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        assert_root_matches_current_term(&external, &external_term);

        let (different_env, different_env_probe) = domains.fun_of_smalls(
            FunKind::Local,
            module.atom().as_str(),
            function.atom().as_str(),
            2,
            17,
            3,
            -8,
            91,
            Some(uniq),
            true,
            &[41, 44],
        );
        let different_env_term = Term::fun(crate::FunClosure {
            module: module.clone(),
            function: function.clone(),
            arity: 2,
            fun_label: 17,
            env: vec![Term::int(41), Term::int(44)],
            index: 3,
            old_index: -8,
            old_uniq: 91,
            new_uniq: Some(Box::new(uniq)),
            kind: FunKind::Local,
            creator: Some(domains.vm.mint_pid(0, 0).unwrap()),
        });
        assert_root_matches_current_term(&different_env, &different_env_term);

        let (longer_env, longer_env_probe) = domains.fun_of_smalls(
            FunKind::Local,
            module.atom().as_str(),
            function.atom().as_str(),
            2,
            17,
            3,
            -8,
            91,
            Some(uniq),
            true,
            &[41, 43, 0],
        );
        let longer_env_term = Term::fun(crate::FunClosure {
            module: module.clone(),
            function: function.clone(),
            arity: 2,
            fun_label: 17,
            env: vec![Term::int(41), Term::int(43), Term::int(0)],
            index: 3,
            old_index: -8,
            old_uniq: 91,
            new_uniq: Some(Box::new(uniq)),
            kind: FunKind::Local,
            creator: Some(domains.vm.mint_pid(0, 0).unwrap()),
        });
        assert_root_matches_current_term(&longer_env, &longer_env_term);

        let local_source = PersistentRootSemanticSource::new(&local).unwrap();
        let same_local_source = PersistentRootSemanticSource::new(&same_local).unwrap();
        let external_source = PersistentRootSemanticSource::new(&external).unwrap();
        let different_env_source = PersistentRootSemanticSource::new(&different_env).unwrap();
        let longer_env_source = PersistentRootSemanticSource::new(&longer_env).unwrap();
        assert!(
            exact_semantic_equal(&local_source, &same_local_source)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &local_source)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &same_local_source)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_compare(&local_source, &external_source)
                .unwrap()
                .0,
            local_term.cmp(&external_term)
        );
        assert_eq!(
            exact_semantic_compare(&external_source, &local_source)
                .unwrap()
                .0,
            external_term.cmp(&local_term)
        );
        assert_eq!(
            exact_semantic_compare(&local_source, &different_env_source)
                .unwrap()
                .0,
            local_term.cmp(&different_env_term)
        );
        assert_eq!(
            exact_semantic_compare(&local_source, &longer_env_source)
                .unwrap()
                .0,
            local_term.cmp(&longer_env_term)
        );

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(local, small(11)), (external, small(13))],
        )
        .unwrap();
        {
            let scope = store.scope(&domains.vm).unwrap();
            let (found, _) = scope.get(&same_local).unwrap();
            assert_small(found.unwrap().value(), 11);
        }
        drop(store);
        drop(same_local);
        drop((different_env, longer_env));
        for probe in [
            local_probe,
            same_local_probe,
            external_probe,
            different_env_probe,
            longer_env_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn layouts_pin_compact_nodes_entries_and_cursor_state() {
        assert_eq!(
            size_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
            88
        );
        assert_eq!(
            align_of::<OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
            8
        );
        assert_eq!(size_of::<PersistentMapCursor>(), 584);
        assert_eq!(size_of::<PersistentMapStore>(), 48);
    }

    #[test]
    fn immediate_put_lookup_replace_remove_and_old_versions_are_exact() {
        let vm = VmIdentityDomain::new();
        let empty = PersistentMapStore::new_hamt_dynamic(vm.clone());
        assert!(empty.is_empty());

        let first = empty.scope(&vm).unwrap().put(small(1), small(10)).unwrap();
        assert!(first.report.inserted);
        assert_eq!(first.store.len(), 1);
        let second = first
            .store
            .scope(&vm)
            .unwrap()
            .put(atom("k"), nil())
            .unwrap();
        assert_eq!(second.store.len(), 2);
        let replaced = second
            .store
            .scope(&vm)
            .unwrap()
            .put(small(1), small(11))
            .unwrap();
        assert!(replaced.report.replaced);
        assert_eq!(replaced.store.len(), 2);

        let (old, _) = second.store.scope(&vm).unwrap().get(&small(1)).unwrap();
        assert_small(old.unwrap().value(), 10);
        let (new, _) = replaced.store.scope(&vm).unwrap().get(&small(1)).unwrap();
        let new = new.unwrap();
        assert_small(new.key(), 1);
        assert_small(new.value(), 11);

        let removed = replaced
            .store
            .scope(&vm)
            .unwrap()
            .remove(&small(1))
            .unwrap();
        assert!(removed.report.removed);
        assert_eq!(removed.store.len(), 1);
        assert!(
            removed
                .store
                .scope(&vm)
                .unwrap()
                .get(&small(1))
                .unwrap()
                .0
                .is_none()
        );
        assert!(
            replaced
                .store
                .scope(&vm)
                .unwrap()
                .get(&small(1))
                .unwrap()
                .0
                .is_some()
        );
    }

    #[test]
    fn duplicate_policies_and_update_existing_are_atomic() {
        let vm = VmIdentityDomain::new();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(1), small(10)), (small(1), small(20))],
        )
        .unwrap();
        assert_eq!(
            store.external_lease_observation(),
            Ok(PersistentMapExternalLeaseObservation::default())
        );
        assert_eq!(store.len(), 1);
        let found = store.scope(&vm).unwrap().get(&small(1)).unwrap().0.unwrap();
        assert_small(found.value(), 20);

        assert_eq!(
            PersistentMapStore::from_hamt_pairs_reject_duplicates(
                vm.clone(),
                vec![(small(1), small(10)), (small(1), small(20))]
            )
            .err()
            .unwrap(),
            PersistentMapRejection::DuplicateKey
        );
        assert_eq!(
            store
                .scope(&vm)
                .unwrap()
                .update_existing(small(2), small(30))
                .err()
                .unwrap(),
            PersistentMapRejection::MissingKey
        );
        let updated = store
            .scope(&vm)
            .unwrap()
            .update_existing(small(1), small(30))
            .unwrap();
        assert_small(
            updated
                .store
                .scope(&vm)
                .unwrap()
                .get(&small(1))
                .unwrap()
                .0
                .unwrap()
                .value(),
            30,
        );
    }

    #[test]
    fn persistent_map_leased_binary_root_admission_matches_current_term() {
        let domains = TestDomains::new();
        let bytes = (0_u8..65).collect::<Vec<_>>();
        let (key, key_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(bytes.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        let (query, query_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(bytes.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        let expected = Term::binary(bytes);
        assert_root_matches_current_term(&key, &expected);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(7))],
        )
        .expect("manifest-joined leased Binary roots are admitted");
        assert_eq!(store.len(), 1);
        let found = store.scope(&domains.vm).unwrap().get(&query).unwrap().0;
        assert!(found.is_some());
        drop((found, query, store));
        assert!(key_probe.upgrade().is_none());
        assert!(query_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_binary_bit_forms_order_hash_and_observation_are_exact() {
        let domains = TestDomains::new();
        let backing = (0_u8..65).collect::<Vec<_>>();
        let routing = FixedMapKeyState;
        let mut roots = Vec::new();
        let mut probes = Vec::new();
        for bit_len in [0, 1, 7, 8, 63, 64, 511, 512] {
            let (root, probe) = domains.inline_binary(&backing, bit_len);
            let current = Term::bitstring(Arc::from(backing.clone()), 0, bit_len);
            assert_root_matches_current_term(&root, &current);
            roots.push((root, current));
            probes.push(probe);
        }
        let forced_byte = BinaryStorage::writable(1)
            .continue_writable(0, &backing[..1], 8, 8)
            .expect("fresh writable binary continues in place");
        let (leased_byte, leased_byte_probe) =
            domains.leased_binary(forced_byte, ObjectKind::Binary, 8, 0);
        let (inline_byte, inline_byte_probe) = domains.inline_binary(&backing, 8);
        assert!(semantic_equal(&leased_byte, &inline_byte).unwrap().0);
        assert_eq!(
            semantic_hash(&routing, &leased_byte).unwrap().0,
            semantic_hash(&routing, &inline_byte).unwrap().0
        );

        let (offset_bits, offset_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(backing.clone())),
            ObjectKind::BitBinary,
            513,
            3,
        );
        let offset_current = Term::bitstring(Arc::from(backing.clone()), 3, 513);
        assert_root_matches_current_term(&offset_bits, &offset_current);
        let independent = IndependentSemanticSource {
            nodes: vec![IndependentNode::Binary {
                data: backing.clone(),
                bit_start: 3,
                bit_len: 513,
            }],
            root: 0,
        };
        let persistent = PersistentRootSemanticSource::new(&offset_bits).unwrap();
        assert!(exact_semantic_equal(&persistent, &independent).unwrap().0);
        assert_eq!(
            exact_semantic_hash(&routing, &persistent).unwrap().0,
            exact_semantic_hash(&routing, &independent).unwrap().0
        );

        let (aliased_window, aliased_window_probe) = domains.binary_alias(
            BinaryStorage::ordinary(Arc::from(backing.clone())),
            ObjectKind::BitBinary,
            513,
            7,
        );
        let (direct_window, direct_window_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(backing.clone())),
            ObjectKind::BitBinary,
            513,
            7,
        );
        let (carrier_window, carrier_window_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(backing.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        assert!(semantic_equal(&aliased_window, &direct_window).unwrap().0);
        assert_eq!(
            semantic_compare(&aliased_window, &direct_window).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            semantic_hash(&routing, &aliased_window).unwrap().0,
            semantic_hash(&routing, &direct_window).unwrap().0
        );
        assert!(!semantic_equal(&aliased_window, &carrier_window).unwrap().0);
        assert_ne!(
            semantic_compare(&aliased_window, &carrier_window)
                .unwrap()
                .0,
            Ordering::Equal
        );
        drop((aliased_window, direct_window, carrier_window));
        for probe in [
            aliased_window_probe,
            direct_window_probe,
            carrier_window_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }

        let (lower_bits, lower_probe) = domains.inline_binary(&[0x40], 8);
        let (higher_bits, higher_probe) = domains.inline_binary(&[0x80], 8);
        assert_eq!(
            semantic_compare(&lower_bits, &higher_bits).unwrap().0,
            Ordering::Less
        );
        assert_eq!(
            semantic_compare(&lower_bits, &higher_bits).unwrap().0,
            Term::binary(vec![0x40]).cmp(&Term::binary(vec![0x80]))
        );
        drop((lower_bits, higher_bits));

        let (tuple_binary, tuple_binary_probe) = domains.tuple_with_inline_binary(0xa5);
        let tuple_current = Term::tuple(vec![Term::binary(vec![0xa5])]);
        assert_root_matches_current_term(&tuple_binary, &tuple_current);
        let tuple_store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(tuple_binary, small(101))],
        )
        .unwrap();
        let (tuple_query, tuple_query_probe) = domains.tuple_with_inline_binary(0xa5);
        assert!(
            tuple_store
                .scope(&domains.vm)
                .unwrap()
                .get(&tuple_query)
                .unwrap()
                .0
                .is_some()
        );
        drop((tuple_query, tuple_store, tuple_current));
        assert!(tuple_binary_probe.upgrade().is_none());
        assert!(tuple_query_probe.upgrade().is_none());

        for pair in roots.windows(2) {
            let left = PersistentRootSemanticSource::new(&pair[0].0).unwrap();
            let right = PersistentRootSemanticSource::new(&pair[1].0).unwrap();
            let current_order = pair[0].1.cmp(&pair[1].1);
            assert_eq!(
                exact_semantic_compare(&left, &right).unwrap().0,
                current_order
            );
        }

        let (sibling_only_root, sibling_only_probe) = domains
            .tuple_with_leased_binary_sibling(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])));
        let sibling_only = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(sibling_only_root, small(99))],
        )
        .unwrap();
        assert_eq!(
            sibling_only.external_lease_observation().unwrap(),
            PersistentMapExternalLeaseObservation {
                retained_words: 65 / size_of::<u64>(),
                lease_count: 1,
            }
        );
        drop(sibling_only);
        assert!(sibling_only_probe.upgrade().is_none());
        let (sibling, sibling_probe) = domains
            .tuple_with_leased_binary_sibling(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])));
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(sibling, offset_bits), (leased_byte, inline_byte)],
        )
        .unwrap();
        assert_eq!(
            store.external_lease_observation().unwrap(),
            PersistentMapExternalLeaseObservation {
                retained_words: (65 / size_of::<u64>()) * 2,
                lease_count: 3,
            }
        );
        let (materialized, _) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(materialized.len(), 2);
        drop((materialized, store, roots));
        for probe in probes.into_iter().chain([
            leased_byte_probe,
            inline_byte_probe,
            offset_probe,
            sibling_probe,
            lower_probe,
            higher_probe,
        ]) {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_binary_retained_storage_variants_and_faults_are_exact() {
        let domains = TestDomains::new();
        let visible = (0_u8..65).rev().collect::<Vec<_>>();
        let native_drops = Arc::new(AtomicUsize::new(0));
        let native_storage = native_binary_storage(visible.clone(), Arc::clone(&native_drops));
        let repacked_storage =
            BinaryStorage::ordinary(Arc::from(vec![0x7e; 71])).repacked(visible.clone());
        let (native, native_probe) =
            domains.leased_binary(native_storage, ObjectKind::Binary, 520, 0);
        let (native_query, native_query_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(visible.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        let (repacked, repacked_probe) =
            domains.leased_binary(repacked_storage, ObjectKind::Binary, 520, 0);
        let current = Term::binary(visible);
        assert_root_matches_current_term(&native, &current);
        assert_root_matches_current_term(&repacked, &current);
        assert!(semantic_equal(&native, &native_query).unwrap().0);

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), native), (small(2), repacked)],
        )
        .unwrap();
        assert_eq!(
            store.external_lease_observation().unwrap(),
            PersistentMapExternalLeaseObservation {
                retained_words: (65 / size_of::<u64>()) + (71 / size_of::<u64>()),
                lease_count: 2,
            }
        );
        let before = store.observe().unwrap();
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let failure = store
            .scope(&domains.vm)
            .unwrap()
            .put(native_query, small(99))
            .err()
            .unwrap();
        assert!(matches!(
            failure.cause,
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        ));
        assert_eq!(store.observe().unwrap(), before);
        let (_, returned_key, returned_value) = failure.into_parts();
        drop((returned_key, returned_value, store, current));
        assert_eq!(native_drops.load(AtomicOrdering::SeqCst), 1);
        for probe in [native_probe, native_query_probe, repacked_probe] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn lookup_precedence_and_same_storage_noop_preserve_exact_owners() {
        let domains = TestDomains::new();
        let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[1]);
        let (stored_value, stored_value_probe) = domains.tuple_of_smalls(&[2]);
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(stored_key, stored_value)
            .unwrap()
            .store;
        let stored = store
            .scope(&domains.vm)
            .unwrap()
            .get(&domains.tuple_of_smalls(&[1]).0)
            .unwrap()
            .0
            .unwrap();

        let incoming_key = stored.key().clone();
        let incoming_value = stored.value().clone();
        let no_op = store
            .scope(&domains.vm)
            .unwrap()
            .put(incoming_key, incoming_value)
            .unwrap();
        assert!(!no_op.report.inserted);
        assert!(!no_op.report.replaced);
        let unused = no_op.unused.as_ref().expect("same-storage pair is unused");
        assert!(unused.0.same_storage(stored.key()));
        assert!(unused.1.same_storage(stored.value()));
        let after = no_op
            .store
            .scope(&domains.vm)
            .unwrap()
            .get(stored.key())
            .unwrap()
            .0
            .unwrap();
        assert!(Arc::ptr_eq(&stored.entry, &after.entry));

        let duplicate = store
            .scope(&domains.vm)
            .unwrap()
            .put_reject_duplicate(stored.key().clone(), stored.value().clone())
            .err()
            .unwrap();
        let (cause, duplicate_key, duplicate_value) = duplicate.into_parts();
        assert_eq!(cause, PersistentMapRejection::DuplicateKey);
        assert!(duplicate_key.same_storage(stored.key()));
        assert!(duplicate_value.same_storage(stored.value()));

        let missing = store
            .scope(&domains.vm)
            .unwrap()
            .update_existing(small(99), stored.value().clone())
            .err()
            .unwrap();
        let (cause, missing_key, missing_value) = missing.into_parts();
        assert_eq!(cause, PersistentMapRejection::MissingKey);
        assert!(missing_key.same_storage(&small(99)));
        assert!(missing_value.same_storage(stored.value()));
        assert!(stored_key_probe.upgrade().is_some());
        assert!(stored_value_probe.upgrade().is_some());
    }

    #[test]
    fn point_replacement_installs_incoming_pair_and_preserves_precedence() {
        let domains = TestDomains::new();
        let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[7]);
        let (stored_value, stored_value_probe) = domains.tuple_of_smalls(&[70]);
        let source = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(stored_key, stored_value)
            .unwrap()
            .store;
        let stored = source
            .scope(&domains.vm)
            .unwrap()
            .get(&domains.tuple_of_smalls(&[7]).0)
            .unwrap()
            .0
            .unwrap();

        let same_storage_key = stored.key().clone();
        let (changed_value, changed_value_probe) = domains.tuple_of_smalls(&[71]);
        let same_key_change = source
            .scope(&domains.vm)
            .unwrap()
            .put(same_storage_key, changed_value)
            .unwrap();
        assert!(same_key_change.report.replaced);
        assert!(same_key_change.unused.is_none());
        assert!(same_key_change.previous.is_some());
        assert!(changed_value_probe.upgrade().is_some());
        drop(same_key_change);
        assert!(changed_value_probe.upgrade().is_none());

        let (incoming_key, incoming_key_probe) = domains.tuple_of_smalls(&[7]);
        let incoming_key_identity = incoming_key.fragment_storage_identity().unwrap();
        let (incoming_value, incoming_value_probe) = domains.tuple_of_smalls(&[72]);
        let replaced = source
            .scope(&domains.vm)
            .unwrap()
            .put(incoming_key, incoming_value)
            .unwrap();
        let replacement_entry = replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .get(&domains.tuple_of_smalls(&[7]).0)
            .unwrap()
            .0
            .unwrap();
        assert_eq!(
            replacement_entry.key().fragment_storage_identity(),
            Some(incoming_key_identity)
        );
        assert!(incoming_key_probe.upgrade().is_some());
        assert!(incoming_value_probe.upgrade().is_some());
        drop(source);
        drop(stored);
        assert!(stored_key_probe.upgrade().is_some());
        assert!(stored_value_probe.upgrade().is_some());
        drop(replaced.previous);
        assert!(stored_key_probe.upgrade().is_none());
        assert!(stored_value_probe.upgrade().is_none());
        drop(replacement_entry);
        drop(replaced.store);
        assert!(incoming_key_probe.upgrade().is_none());
        assert!(incoming_value_probe.upgrade().is_none());

        let base = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(domains.tuple_of_smalls(&[9]).0, small(90))
            .unwrap()
            .store;
        let (duplicate_key, _) = domains.tuple_of_smalls(&[9]);
        let duplicate_value = duplicate_key.clone();
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .put_reject_duplicate(duplicate_key, duplicate_value)
                .err()
                .unwrap()
                .cause(),
            &PersistentMapRejection::DuplicateKey
        );

        let (missing_key, _) = domains.tuple_of_smalls(&[10]);
        let missing_value = missing_key.clone();
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .update_existing(missing_key, missing_value)
                .err()
                .unwrap()
                .cause(),
            &PersistentMapRejection::MissingKey
        );

        let (aliased_key, _) = domains.tuple_of_smalls(&[9]);
        let aliased_value = aliased_key.clone();
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .put(aliased_key, aliased_value)
                .err()
                .unwrap()
                .cause(),
            &PersistentMapRejection::AliasedIndependentCohorts
        );

        let (shared_equal_key, _) = domains.tuple_of_smalls(&[9]);
        let retained_shared_key = shared_equal_key.clone();
        let (exclusive_value, _) = domains.tuple_of_smalls(&[91]);
        assert!(matches!(
            base.scope(&domains.vm)
                .unwrap()
                .put(shared_equal_key, exclusive_value)
                .err()
                .unwrap()
                .cause(),
            PersistentMapRejection::SharedFragmentCohort { strong_count: 2 }
        ));
        drop(retained_shared_key);
    }

    #[test]
    fn flat_replacement_retains_stored_key_and_returns_incoming_owner() {
        let domains = TestDomains::new();
        let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[17, 19]);
        let stored_key_identity = stored_key.fragment_storage_identity().unwrap();
        let (stored_value, stored_value_probe) = domains.tuple_of_smalls(&[23]);
        let source = PersistentMapStore::from_flat_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, stored_value)],
        )
        .unwrap();

        let (incoming_key, incoming_key_probe) = domains.tuple_of_smalls(&[17, 19]);
        let incoming_key_identity = incoming_key.fragment_storage_identity().unwrap();
        let incoming_witness = incoming_key.clone();
        let (incoming_value, incoming_value_probe) = domains.tuple_of_smalls(&[29]);
        let mutation = source
            .scope(&domains.vm)
            .unwrap()
            .put(incoming_key, incoming_value)
            .expect("flat replacement does not require the unused incoming key to be exclusive");
        let PersistentMapMutation {
            store,
            previous,
            unused,
            unused_key,
            ..
        } = mutation;
        assert!(unused.is_none());
        let unused_key = unused_key.expect("flat replacement returns the incoming key unused");
        assert_eq!(
            unused_key.fragment_storage_identity(),
            Some(incoming_key_identity)
        );

        let (query, query_probe) = domains.tuple_of_smalls(&[17, 19]);
        let entry = store
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap();
        assert_eq!(
            entry.key().fragment_storage_identity(),
            Some(stored_key_identity)
        );
        assert_ne!(
            entry.key().fragment_storage_identity(),
            Some(incoming_key_identity)
        );

        drop((query, entry, incoming_witness));
        assert!(query_probe.upgrade().is_none());
        assert!(incoming_key_probe.upgrade().is_some());
        drop(unused_key);
        assert!(incoming_key_probe.upgrade().is_none());
        drop((source, previous));
        assert!(stored_key_probe.upgrade().is_some());
        assert!(stored_value_probe.upgrade().is_none());
        drop(store);
        assert!(stored_key_probe.upgrade().is_none());
        assert!(incoming_value_probe.upgrade().is_none());
    }

    #[test]
    fn semantic_workspace_faults_return_exact_point_and_bulk_sources() {
        let domains = TestDomains::new();
        let mut point_finished = false;
        for ordinal in 0..32 {
            let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
            let (key, key_probe) = domains.tuple_of_smalls(&[1, 2, 3]);
            let (value, value_probe) = domains.tuple_of_smalls(&[4, 5, 6]);
            arm_semantic_reserve_fault(ordinal);
            match store.scope(&domains.vm).unwrap().put(key, value) {
                Err(error) => {
                    let (cause, key, value) = error.into_parts();
                    assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                    assert!(key_probe.upgrade().is_some());
                    assert!(value_probe.upgrade().is_some());
                    assert!(store.is_empty());
                    drop((key, value));
                    assert!(key_probe.upgrade().is_none());
                    assert!(value_probe.upgrade().is_none());
                    assert!(!clear_semantic_reserve_fault().0);
                }
                Ok(mutation) => {
                    let (armed, attempts) = clear_semantic_reserve_fault();
                    assert!(armed);
                    assert!(attempts <= ordinal);
                    drop(mutation);
                    point_finished = true;
                    break;
                }
            }
        }
        assert!(point_finished, "point workspace reserve census is bounded");

        let mut bulk_finished = false;
        for ordinal in 0..64 {
            let (key1, key1_probe) = domains.tuple_of_smalls(&[10, 11]);
            let (value1, value1_probe) = domains.tuple_of_smalls(&[12, 13]);
            let (key2, key2_probe) = domains.tuple_of_smalls(&[20, 21]);
            let (value2, value2_probe) = domains.tuple_of_smalls(&[22, 23]);
            let pairs = vec![(key1, value1), (key2, value2)];
            let source_ptr = pairs.as_ptr();
            let source_capacity = pairs.capacity();
            arm_semantic_reserve_fault(ordinal);
            match PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs) {
                Err(error) => {
                    let (cause, pairs) = error.into_parts();
                    assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                    assert_eq!(pairs.as_ptr(), source_ptr);
                    assert_eq!(pairs.capacity(), source_capacity);
                    for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                        assert!(probe.upgrade().is_some());
                    }
                    drop(pairs);
                    for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                        assert!(probe.upgrade().is_none());
                    }
                    assert!(!clear_semantic_reserve_fault().0);
                }
                Ok(store) => {
                    let (armed, attempts) = clear_semantic_reserve_fault();
                    assert!(armed);
                    assert!(attempts <= ordinal);
                    assert_eq!(store.len(), 2);
                    drop(store);
                    bulk_finished = true;
                    break;
                }
            }
        }
        assert!(bulk_finished, "bulk workspace reserve census is bounded");
    }

    #[test]
    fn order_lineage_reserve_faults_return_bulk_input_and_preserve_point_source() {
        let vm = VmIdentityDomain::new();
        for ordinal in 0..=2 {
            let pairs = vec![(small(2), small(20)), (small(1), small(10))];
            let pointer = pairs.as_ptr();
            let capacity = pairs.capacity();
            arm_lineage_reserve_fault(ordinal);
            match PersistentMapStore::from_flat_pairs_last_wins(vm.clone(), pairs) {
                Err(error) => {
                    let (cause, returned) = error.into_parts();
                    assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                    assert_eq!(returned.as_ptr(), pointer);
                    assert_eq!(returned.capacity(), capacity);
                    assert_eq!(clear_lineage_reserve_fault(), (false, ordinal + 1));
                }
                Ok(store) => {
                    assert_eq!(ordinal, 2);
                    assert_eq!(clear_lineage_reserve_fault(), (true, 2));
                    assert_eq!(store.len(), 2);
                }
            }
        }

        let flat = PersistentMapStore::from_flat_pairs_last_wins(
            vm.clone(),
            vec![(small(1), small(10)), (small(3), small(30))],
        )
        .unwrap();
        let before = flat.observe().unwrap();
        for (key, value) in [
            (small(2), small(20)),
            (small(3), small(300)),
            (small(3), small(30)),
        ] {
            arm_lineage_reserve_fault(0);
            let error = flat
                .scope(&vm)
                .unwrap()
                .put(key, value)
                .err()
                .expect("each Flat put lineage reserve is fallible");
            assert!(matches!(
                error.cause(),
                PersistentMapRejection::Storage { .. }
            ));
            assert_eq!(clear_lineage_reserve_fault(), (false, 1));
            assert_eq!(flat.observe().unwrap(), before);
        }
        arm_lineage_reserve_fault(0);
        assert!(matches!(
            flat.scope(&vm).unwrap().remove(&small(1)),
            Err(PersistentMapRejection::Storage { .. })
        ));
        assert_eq!(clear_lineage_reserve_fault(), (false, 1));
        assert_eq!(flat.observe().unwrap(), before);

        for ordinal in 0..=1 {
            let hamt = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                (0..33).map(|key| (small(key), small(key))).collect(),
            )
            .unwrap();
            let before = hamt.observe().unwrap();
            arm_lineage_reserve_fault(ordinal);
            assert!(matches!(
                hamt.scope(&vm).unwrap().remove(&small(32)),
                Err(PersistentMapRejection::Storage { .. })
            ));
            assert_eq!(clear_lineage_reserve_fault(), (false, ordinal + 1));
            assert_eq!(hamt.observe().unwrap(), before);
        }
    }

    #[test]
    fn empty_bulk_is_inert_and_leaves_fault_selectors_armed() {
        let vm = VmIdentityDomain::new();

        arm_semantic_reserve_fault(0);
        let empty = PersistentMapStore::from_hamt_pairs_last_wins(vm.clone(), Vec::new()).unwrap();
        assert!(empty.is_empty());
        let error = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(1), small(2)), (small(3), small(4))],
        )
        .err()
        .unwrap();
        assert!(matches!(
            error.cause(),
            PersistentMapRejection::Storage { .. }
        ));
        assert_eq!(clear_semantic_reserve_fault(), (false, 1));

        arm_bulk_semantic_contract_fault();
        let empty =
            PersistentMapStore::from_hamt_pairs_reject_duplicates(vm.clone(), Vec::new()).unwrap();
        assert!(empty.is_empty());
        let error = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(1), small(2)), (small(3), small(4))],
        )
        .err()
        .unwrap();
        assert!(matches!(
            error.cause(),
            PersistentMapRejection::SemanticContract { .. }
        ));
        assert_eq!(
            PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                vec![(small(5), small(6)), (small(7), small(8))],
            )
            .unwrap()
            .len(),
            2
        );

        let empty =
            PersistentMapStore::from_pairs_with_kernel_reserve_fault(vm.clone(), Vec::new(), 0)
                .unwrap();
        assert!(empty.is_empty());
        let error = PersistentMapStore::from_pairs_with_kernel_reserve_fault(
            vm,
            vec![(small(1), small(2)), (small(3), small(4))],
            0,
        )
        .err()
        .unwrap();
        assert!(matches!(
            error.cause(),
            PersistentMapRejection::Storage { .. }
        ));
    }

    #[test]
    fn bulk_kernel_failures_return_the_exact_source_vec_and_owners() {
        let domains = TestDomains::new();
        let mut reached_success = false;
        for ordinal in 0..64 {
            let (key1, key1_probe) = domains.tuple_of_smalls(&[1]);
            let (value1, value1_probe) = domains.tuple_of_smalls(&[11]);
            let (key2, key2_probe) = domains.tuple_of_smalls(&[2]);
            let (value2, value2_probe) = domains.tuple_of_smalls(&[22]);
            let key1_identity = key1.fragment_storage_identity().unwrap();
            let value1_identity = value1.fragment_storage_identity().unwrap();
            let key2_identity = key2.fragment_storage_identity().unwrap();
            let value2_identity = value2.fragment_storage_identity().unwrap();
            let pairs = vec![(key1, value1), (key2, value2)];
            let source_ptr = pairs.as_ptr();
            let source_capacity = pairs.capacity();
            match PersistentMapStore::from_pairs_with_kernel_reserve_fault(
                domains.vm.clone(),
                pairs,
                ordinal,
            ) {
                Err(error) => {
                    let (cause, pairs) = error.into_parts();
                    assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
                    assert_eq!(pairs.as_ptr(), source_ptr);
                    assert_eq!(pairs.capacity(), source_capacity);
                    assert_eq!(pairs.len(), 2);
                    assert_eq!(pairs[0].0.fragment_storage_identity(), Some(key1_identity));
                    assert_eq!(
                        pairs[0].1.fragment_storage_identity(),
                        Some(value1_identity)
                    );
                    assert_eq!(pairs[1].0.fragment_storage_identity(), Some(key2_identity));
                    assert_eq!(
                        pairs[1].1.fragment_storage_identity(),
                        Some(value2_identity)
                    );
                    for root in [&pairs[0].0, &pairs[0].1, &pairs[1].0, &pairs[1].1] {
                        assert_eq!(root.fragment_backing_strong_count(), Some(1));
                    }
                    for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                        assert!(probe.upgrade().is_some());
                    }
                    drop(pairs);
                    for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                        assert!(probe.upgrade().is_none());
                    }
                }
                Ok(store) => {
                    assert_eq!(store.len(), 2);
                    drop(store);
                    for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
                        assert!(probe.upgrade().is_none());
                    }
                    reached_success = true;
                    break;
                }
            }
        }
        assert!(reached_success, "kernel bulk reserve census is bounded");

        let (key1, key1_probe) = domains.tuple_of_smalls(&[31]);
        let (value1, value1_probe) = domains.tuple_of_smalls(&[41]);
        let (key2, key2_probe) = domains.tuple_of_smalls(&[32]);
        let (value2, value2_probe) = domains.tuple_of_smalls(&[42]);
        let pairs = vec![(key1, value1), (key2, value2)];
        let source_ptr = pairs.as_ptr();
        let source_capacity = pairs.capacity();
        arm_bulk_semantic_contract_fault();
        let error = PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs)
            .err()
            .unwrap();
        let (cause, pairs) = error.into_parts();
        assert!(matches!(
            cause,
            PersistentMapRejection::SemanticContract { .. }
        ));
        assert_eq!(pairs.as_ptr(), source_ptr);
        assert_eq!(pairs.capacity(), source_capacity);
        for root in [&pairs[0].0, &pairs[0].1, &pairs[1].0, &pairs[1].1] {
            assert_eq!(root.fragment_backing_strong_count(), Some(1));
        }
        drop(pairs);
        for probe in [&key1_probe, &value1_probe, &key2_probe, &value2_probe] {
            assert!(probe.upgrade().is_none());
        }
        assert_eq!(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(51), small(61)), (small(52), small(62))],
            )
            .unwrap()
            .len(),
            2
        );
    }

    #[test]
    fn bulk_last_wins_retains_the_last_equal_key_and_value_owners() {
        let domains = TestDomains::new();
        for source_order in [
            PersistentMapSourceOrder::Flat,
            PersistentMapSourceOrder::HamtDynamic,
        ] {
            let (first_key, first_key_probe) = domains.tuple_of_smalls(&[71, 73]);
            let (first_value, first_value_probe) = domains.tuple_of_smalls(&[79]);
            let (last_key, last_key_probe) = domains.tuple_of_smalls(&[71, 73]);
            let last_key_identity = last_key.fragment_storage_identity().unwrap();
            let (last_value, last_value_probe) = domains.tuple_of_smalls(&[83]);
            let last_value_identity = last_value.fragment_storage_identity().unwrap();
            let store = PersistentMapStore::from_pair_vec(
                domains.vm.clone(),
                vec![(first_key, first_value), (last_key, last_value)],
                PutPolicy::LastWins,
                source_order,
                PersistentMapBulkCohortPolicy::ExclusiveIndependent,
                None,
                None,
            )
            .unwrap();
            assert!(first_key_probe.upgrade().is_none());
            assert!(first_value_probe.upgrade().is_none());
            assert!(last_key_probe.upgrade().is_some());
            assert!(last_value_probe.upgrade().is_some());

            let (query, query_probe) = domains.tuple_of_smalls(&[71, 73]);
            let entry = store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap();
            assert_eq!(
                entry.key().fragment_storage_identity(),
                Some(last_key_identity)
            );
            assert_eq!(
                entry.value().fragment_storage_identity(),
                Some(last_value_identity)
            );
            drop((query, entry, store));
            assert!(query_probe.upgrade().is_none());
            assert!(last_key_probe.upgrade().is_none());
            assert!(last_value_probe.upgrade().is_none());
        }
    }

    #[test]
    fn bulk_planner_handles_one_hundred_thousand_reverse_unique_rows() {
        let vm = VmIdentityDomain::new();
        let pairs: Vec<_> = (0_i64..100_000)
            .rev()
            .map(|value| (small(value), small(value + 1)))
            .collect();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(vm.clone(), pairs).unwrap();
        assert_eq!(store.len(), 100_000);
        for key in [0, 50_000, 99_999] {
            let found = store
                .scope(&vm)
                .unwrap()
                .get(&small(key))
                .unwrap()
                .0
                .unwrap();
            assert_small(found.value(), key + 1);
        }
    }

    #[test]
    fn compound_semantics_ignore_fragment_identity_and_dag_topology() {
        let domains = TestDomains::new();
        let (shared, _) = domains.dag_tuple(true);
        let (duplicated, _) = domains.dag_tuple(false);
        let routing = FixedMapKeyState;
        let (shared_hash, _) = semantic_hash(&routing, &shared).unwrap();
        let (duplicated_hash, _) = semantic_hash(&routing, &duplicated).unwrap();
        assert_eq!(shared_hash, duplicated_hash);
        assert!(semantic_equal(&shared, &duplicated).unwrap().0);

        let inserted = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(shared, small(9))
            .unwrap();
        let found = inserted
            .store
            .scope(&domains.vm)
            .unwrap()
            .get(&duplicated)
            .unwrap()
            .0
            .unwrap();
        assert_small(found.value(), 9);
    }

    fn assert_production_workspace_matches_oracle(left: &PersistentRoot, right: &PersistentRoot) {
        let routing = FixedMapKeyState;
        let mut workspace = PersistentSemanticWorkspace::default();
        let production_left = workspace.hash_root(&routing, left).unwrap();
        let production_right = workspace.hash_root(&routing, right).unwrap();
        let production_order = workspace.compare_roots(left, right).unwrap();
        assert_eq!(
            production_left,
            exact_semantic_hash(&routing, &PersistentRootSemanticSource::new(left).unwrap())
                .unwrap()
                .0
        );
        assert_eq!(
            production_right,
            exact_semantic_hash(&routing, &PersistentRootSemanticSource::new(right).unwrap())
                .unwrap()
                .0
        );
        assert_eq!(
            production_order,
            exact_semantic_compare(
                &PersistentRootSemanticSource::new(left).unwrap(),
                &PersistentRootSemanticSource::new(right).unwrap(),
            )
            .unwrap()
            .0
        );
    }

    fn assert_production_workspace_matches_sources<Left, Right>(
        left_root: &PersistentRoot,
        right_root: &PersistentRoot,
        left_source: &Left,
        right_source: &Right,
    ) where
        Left: ExactMapKeySemanticSource,
        Right: ExactMapKeySemanticSource,
    {
        let routing = FixedMapKeyState;
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.hash_root(&routing, left_root).unwrap(),
            exact_semantic_hash(&routing, left_source).unwrap().0
        );
        assert_eq!(
            workspace.hash_root(&routing, right_root).unwrap(),
            exact_semantic_hash(&routing, right_source).unwrap().0
        );
        assert_eq!(
            workspace.compare_roots(left_root, right_root).unwrap(),
            exact_semantic_compare(left_source, right_source).unwrap().0
        );
    }

    #[test]
    fn production_workspace_matches_independent_oracle_across_admitted_axes() {
        let domains = TestDomains::new();
        let bigint = (NumBigInt::from(1_u8) << 130_u32) + NumBigInt::from(17_u8);
        let roots = vec![
            small(-9),
            small(9),
            domains.boxed_bigint(&bigint).0,
            domains.boxed_float(-0.0).0,
            domains.boxed_float(0.0).0,
            atom("workspace_oracle_atom"),
            nil(),
            domains.tuple_of_smalls(&[1, 2, 3]).0,
            domains.proper_list(&[1, 2, 3]).0,
            domains.improper_list(1, 2).0,
            domains.dag_tuple(true).0,
            domains.dag_tuple(false).0,
            domains
                .native_record_of_smalls(
                    "workspace_record_module",
                    "workspace_record_name",
                    true,
                    &[("first", 1), ("second", 2)],
                )
                .0,
            domains.native_record_dag(true).0,
            domains.nested_native_record().0,
        ];
        for root in &roots {
            assert_production_workspace_matches_oracle(root, root);
        }
        for (left, right) in roots.iter().zip(roots.iter().skip(1)) {
            assert_production_workspace_matches_oracle(left, right);
            assert_production_workspace_matches_oracle(right, left);
        }
        assert_production_workspace_matches_oracle(&roots[10], &roots[11]);

        let (reference, _) = domains.local_ref(&[41, 43, 47, 0]);
        let (pid, _) = domains.local_pid(53, 59);
        let reference_oracle = IndependentSemanticSource {
            nodes: vec![IndependentNode::LocalIdentity(
                SemanticLocalIdentity::reference(&[41, 43, 47]).unwrap(),
            )],
            root: 0,
        };
        let pid_oracle = IndependentSemanticSource {
            nodes: vec![IndependentNode::LocalIdentity(SemanticLocalIdentity::Pid {
                id: 53,
                serial: 59,
            })],
            root: 0,
        };
        assert_production_workspace_matches_sources(
            &reference,
            &pid,
            &reference_oracle,
            &pid_oracle,
        );

        let reference_term = Term::from(domains.vm.mint_ref_words(&[41, 43, 47]).unwrap());
        let pid_term = Term::from(domains.vm.mint_pid(53, 59).unwrap());
        let reference_current = SameVmCurrentTermSemanticSource::new(&reference_term, &domains.vm);
        let pid_current = SameVmCurrentTermSemanticSource::new(&pid_term, &domains.vm);
        assert_production_workspace_matches_sources(
            &reference,
            &pid,
            &reference_current,
            &pid_current,
        );

        let (nested_reference, _) = domains.tuple_with_local_ref(&[61, 67]);
        let nested_reference_oracle = IndependentSemanticSource {
            nodes: vec![
                IndependentNode::LocalIdentity(
                    SemanticLocalIdentity::reference(&[61, 67]).unwrap(),
                ),
                IndependentNode::Tuple(vec![0]),
            ],
            root: 1,
        };
        assert_production_workspace_matches_sources(
            &nested_reference,
            &nested_reference,
            &nested_reference_oracle,
            &nested_reference_oracle,
        );

        let (nested_pid, _) = domains.native_record_with_local_pid(71, 73);
        let nested_pid_oracle = IndependentSemanticSource {
            nodes: vec![
                IndependentNode::LocalIdentity(SemanticLocalIdentity::Pid { id: 71, serial: 73 }),
                IndependentNode::NativeRecord {
                    module: Atom::known("identity_record_module"),
                    name: Atom::known("identity_record"),
                    is_exported: true,
                    field_names: vec![Atom::known("pid")],
                    values: vec![0],
                },
            ],
            root: 1,
        };
        assert_production_workspace_matches_sources(
            &nested_pid,
            &nested_pid,
            &nested_pid_oracle,
            &nested_pid_oracle,
        );

        let left = domains.tuple_of_smalls(&[1]).0;
        let right = domains.tuple_of_smalls(&[1, 2]).0;
        assert_production_workspace_matches_oracle(&left, &right);

        let backing_probe = Arc::new(());
        let (backing, resolved) = cyclic_tuple_fragment_test_projection(backing_probe);
        let source = PersistentRootSemanticSource::fragment_projection(&backing, resolved);
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &source).unwrap_err(),
            PersistentMapRejection::CyclicFragmentGraph
        );
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &small(17)).unwrap(),
            exact_semantic_hash(
                &FixedMapKeyState,
                &PersistentRootSemanticSource::new(&small(17)).unwrap(),
            )
            .unwrap()
            .0
        );
        drop(backing);
    }

    #[test]
    fn bulk_workspace_latch_covers_deep_wide_and_asymmetric_dag_without_growth() {
        let domains = TestDomains::new();
        // Exercise iterative workspace reuse under the distinct selected-pair
        // bound, then pin a separate 2,048-cell single-key build below.
        let deep_values: Vec<_> = (0_i64..257).collect();
        let deep = domains.proper_list(&deep_values).0;
        let mut deep_peer_values = deep_values.clone();
        *deep_peer_values.last_mut().unwrap() = 258;
        let deep_peer = domains.proper_list(&deep_peer_values).0;
        let wide_values: Vec<_> = (0_i64..256).collect();
        let wide_left = domains.tuple_of_smalls(&wide_values).0;
        let mut wide_right_values = wide_values.clone();
        *wide_right_values.last_mut().unwrap() = 257;
        let wide_right = domains.tuple_of_smalls(&wide_right_values).0;
        let shared = domains.dag_tuple(true).0;
        let duplicated = domains.dag_tuple(false).0;

        let mut workspace = PersistentSemanticWorkspace::default();
        workspace.begin_bulk_operation();
        let mut signatures = Vec::new();
        for root in [&deep, &deep_peer, &shared, &duplicated] {
            signatures.push(
                workspace
                    .hash_root_with_signature(&FixedMapKeyState, root)
                    .unwrap()
                    .1,
            );
        }
        let mut bound_indices = Vec::with_capacity(4);
        let mut bound_scratch = [0; 4];
        let selected = [(0, 0), (1, 1), (2, 2), (3, 3)];
        let bounds = prepare_semantic_pair_bounds(
            &selected,
            &signatures,
            &mut bound_indices,
            &mut bound_scratch,
        )
        .unwrap();
        assert!(signatures[0].object_count >= 257);
        assert!(signatures[0].max_object_arity >= 2);
        workspace
            .prune_fragment_schedules_to_selected(&selected, &signatures)
            .unwrap();
        assert_eq!(workspace.fragment_schedule_indices.len(), selected.len());
        assert!(
            workspace
                .fragment_schedule_indices
                .values()
                .all(Option::is_none)
        );
        workspace
            .finish_bulk_preparation(
                bounds.0,
                bounds.1,
                prepare_nested_semantic_bounds(&selected, &signatures).unwrap(),
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        let _ = clear_semantic_reserve_fault();
        assert_eq!(
            workspace.compare_roots(&deep, &deep_peer).unwrap(),
            Ordering::Less
        );
        assert_eq!(
            workspace.compare_roots(&shared, &duplicated).unwrap(),
            Ordering::Equal
        );
        assert_eq!(clear_semantic_reserve_fault(), (false, 0));
        workspace.finish_bulk_operation();

        let mut wide_workspace = PersistentSemanticWorkspace::default();
        wide_workspace.begin_bulk_operation();
        let wide_signatures = [&wide_left, &wide_right].map(|root| {
            wide_workspace
                .hash_root_with_signature(&FixedMapKeyState, root)
                .unwrap()
                .1
        });
        let mut wide_bound_indices = Vec::with_capacity(2);
        let mut wide_bound_scratch = [0; 2];
        let wide_selected = [(0, 0), (1, 1)];
        let wide_bounds = prepare_semantic_pair_bounds(
            &wide_selected,
            &wide_signatures,
            &mut wide_bound_indices,
            &mut wide_bound_scratch,
        )
        .unwrap();
        assert_eq!(wide_signatures[0].object_count, 1);
        assert_eq!(wide_signatures[0].max_object_arity, 256);
        wide_workspace
            .prune_fragment_schedules_to_selected(&wide_selected, &wide_signatures)
            .unwrap();
        assert_eq!(
            wide_workspace.fragment_schedule_indices.len(),
            wide_selected.len()
        );
        assert!(
            wide_workspace
                .fragment_schedule_indices
                .values()
                .all(Option::is_none)
        );
        wide_workspace
            .finish_bulk_preparation(
                wide_bounds.0,
                wide_bounds.1,
                prepare_nested_semantic_bounds(&wide_selected, &wide_signatures).unwrap(),
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        let _ = clear_semantic_reserve_fault();
        assert_eq!(
            wide_workspace
                .compare_roots(&wide_left, &wide_right)
                .unwrap(),
            Ordering::Less
        );
        assert_eq!(clear_semantic_reserve_fault(), (false, 0));
        wide_workspace.finish_bulk_operation();

        let mixed_deep_key = domains.proper_list(&deep_values).0;
        let mixed_wide_value = domains.tuple_of_smalls(&wide_values).0;
        let mixed_wide_key = domains.tuple_of_smalls(&wide_right_values).0;
        let _ = clear_pair_latch_reserve_attempts();
        let mixed = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![
                (mixed_deep_key, mixed_wide_value),
                (mixed_wide_key, small(99)),
            ],
        )
        .unwrap();
        assert_eq!(mixed.len(), 2);
        assert_eq!(clear_pair_latch_reserve_attempts(), 2);

        let very_deep_values: Vec<_> = (0_i64..2_048).collect();
        let very_deep_value = domains.proper_list(&very_deep_values).0;
        let value_only_depth = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(501), very_deep_value), (small(502), small(503))],
        )
        .unwrap();
        assert_eq!(value_only_depth.len(), 2);

        let very_deep_key = domains.proper_list(&very_deep_values).0;
        let _ = clear_pair_latch_reserve_attempts();
        let single_deep_key = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
            domains.vm.clone(),
            vec![(very_deep_key, small(504))],
            MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
        )
        .unwrap();
        assert_eq!(single_deep_key.len(), 1);
        assert_eq!(clear_pair_latch_reserve_attempts(), 0);

        let mut loser_bound_indices = Vec::with_capacity(1);
        let mut loser_bound_scratch = [0; 1];
        assert_eq!(
            prepare_semantic_pair_bounds(
                &[(0, 1)],
                &[
                    SemanticRootSignature {
                        object_count: 1,
                        max_object_arity: 2,
                        ..SemanticRootSignature::default()
                    },
                    SemanticRootSignature {
                        object_count: usize::MAX,
                        max_object_arity: usize::MAX,
                        ..SemanticRootSignature::default()
                    },
                ],
                &mut loser_bound_indices,
                &mut loser_bound_scratch,
            )
            .unwrap(),
            (0, 0)
        );
        let mut overflow_bound_indices = Vec::with_capacity(2);
        let mut overflow_bound_scratch = [0; 2];
        assert_eq!(
            prepare_semantic_pair_bounds(
                &[(0, 0), (1, 1)],
                &[
                    SemanticRootSignature {
                        object_count: usize::MAX,
                        max_object_arity: 1,
                        ..SemanticRootSignature::default()
                    },
                    SemanticRootSignature {
                        object_count: 2,
                        max_object_arity: 1,
                        ..SemanticRootSignature::default()
                    },
                ],
                &mut overflow_bound_indices,
                &mut overflow_bound_scratch,
            )
            .unwrap_err(),
            PersistentMapRejection::CounterOverflow
        );
    }

    #[test]
    fn nested_workspace_latch_and_peak_accounting_are_exact() {
        let mut empty = PersistentSemanticWorkspace::default();
        arm_semantic_reserve_fault(0);
        empty
            .finish_bulk_preparation(
                0,
                0,
                NestedSemanticBounds::default(),
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        assert_eq!(clear_semantic_reserve_fault(), (true, 0));
        assert_eq!(empty.nested_stores.capacity(), 0);
        assert_eq!(empty.prepared_hash_tasks.capacity(), 0);
        assert_eq!(empty.prepared_hash_digests.capacity(), 0);
        assert_eq!(empty.prepared_pair_tasks.capacity(), 0);
        assert_eq!(empty.prepared_pair_seen.capacity(), 0);

        let domains = TestDomains::new();
        let inner = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        workspace.hash_root(&FixedMapKeyState, &inner).unwrap();
        let first_peak = workspace.work().scratch_peak_known_payload_bytes;
        let first_edge_peak = workspace.work().nested_store_edge_peak;
        assert!(first_peak > 0);
        workspace.hash_root(&FixedMapKeyState, &inner).unwrap();
        assert_eq!(
            workspace.work().scratch_peak_known_payload_bytes,
            first_peak
        );
        assert_eq!(workspace.work().nested_store_edge_peak, first_edge_peak);

        let nested_key = |seed: i64| {
            let leaf = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(seed), small(seed * 10))],
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(0), leaf), (small(1), small(seed))],
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap()
        };
        let keys = (2_i64..10).map(&nested_key).collect::<Vec<_>>();
        let mut bulk_workspace = PersistentSemanticWorkspace::default();
        let mut hashes = Vec::new();
        let mut signatures = Vec::new();
        for key in &keys {
            let (hash, signature) = bulk_workspace
                .hash_root_with_signature(&FixedMapKeyState, key)
                .unwrap();
            hashes.push(hash);
            signatures.push(signature);
        }
        let selected = (0..keys.len())
            .map(|index| (index, index))
            .collect::<Vec<_>>();
        let mut indices = Vec::with_capacity(keys.len());
        let mut scratch = vec![0; keys.len()];
        let pair_bounds =
            prepare_semantic_pair_bounds(&selected, &signatures, &mut indices, &mut scratch)
                .unwrap();
        let nested_bounds = prepare_nested_semantic_bounds(&selected, &signatures).unwrap();
        let maximum_stores = signatures
            .iter()
            .map(|signature| signature.nested_store_count)
            .max()
            .unwrap();
        assert_eq!(nested_bounds.store_count, maximum_stores * 2);
        assert_eq!(nested_bounds.store_count, 4);
        bulk_workspace
            .finish_bulk_preparation(
                pair_bounds.0,
                pair_bounds.1,
                nested_bounds,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        let mut route_order = (0..keys.len()).collect::<Vec<_>>();
        route_order.sort_by_key(|index| hashes[*index]);
        assert_ne!(route_order, (0..keys.len()).collect::<Vec<_>>());
        arm_semantic_reserve_fault(0);
        for pair in keys.windows(2) {
            assert_eq!(
                bulk_workspace.compare_roots(&pair[0], &pair[1]).unwrap(),
                Ordering::Less
            );
        }
        assert_eq!(clear_semantic_reserve_fault(), (true, 0));
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            keys.into_iter()
                .enumerate()
                .map(|(index, key)| (key, small(i64::try_from(index).unwrap())))
                .collect(),
        )
        .unwrap();
        assert_eq!(store.len(), 8);

        let rejected_pairs = (20_i64..24)
            .enumerate()
            .map(|(index, seed)| (nested_key(seed), small(i64::try_from(index).unwrap())))
            .collect::<Vec<_>>();
        let source_ptr = rejected_pairs.as_ptr();
        let source_capacity = rejected_pairs.capacity();
        let source_identities = rejected_pairs
            .iter()
            .map(|(key, _)| {
                key.nested_store_edge()
                    .expect("bulk source key is nested")
                    .identity()
            })
            .collect::<Vec<_>>();
        let failure = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
            domains.vm.clone(),
            rejected_pairs,
            0,
        )
        .err()
        .expect("disjoint nested bulk must exceed a zero workspace limit");
        let (cause, returned) = failure.into_parts();
        assert!(matches!(
            cause,
            PersistentMapRejection::SemanticWorkspaceLimit {
                required_nested_store_slots,
                required_nested_entry_slots,
                configured_known_payload_bytes: 0,
                ..
            } if required_nested_store_slots > 0 && required_nested_entry_slots > 0
        ));
        assert_eq!(returned.as_ptr(), source_ptr);
        assert_eq!(returned.capacity(), source_capacity);
        assert!(
            returned
                .iter()
                .map(|(key, _)| {
                    key.nested_store_edge()
                        .expect("returned bulk source key stays nested")
                        .identity()
                })
                .collect::<Vec<_>>()
                == source_identities
        );
    }

    #[test]
    fn semantic_workspace_limit_precedes_reserve_and_returns_exact_bulk_source() {
        let domains = TestDomains::new();

        let _ = clear_pair_latch_reserve_attempts();
        let inline_pairs = vec![(small(1), small(2)), (small(3), small(4))];
        let inline_ptr = inline_pairs.as_ptr();
        let inline_capacity = inline_pairs.capacity();
        let inline_error = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
            domains.vm.clone(),
            inline_pairs,
            0,
        )
        .err()
        .unwrap();
        let (inline_cause, inline_pairs) = inline_error.into_parts();
        let display = inline_cause.to_string();
        assert!(matches!(
            inline_cause,
            PersistentMapRejection::SemanticWorkspaceLimit {
                required_pair_visits: 0,
                required_task_slots: 1,
                required_nested_store_slots: 0,
                required_nested_entry_slots: 0,
                required_nested_dependency_slots: 0,
                configured_known_payload_bytes: 0,
                ..
            }
        ));
        assert!(display.contains("nested Store slots"));
        assert!(display.contains("nested dependency slots"));
        assert_eq!(inline_pairs.as_ptr(), inline_ptr);
        assert_eq!(inline_pairs.capacity(), inline_capacity);
        assert_eq!(clear_pair_latch_reserve_attempts(), 0);
        drop(inline_pairs);

        let (key, key_probe) = domains.tuple_of_smalls(&[1]);
        let (value, value_probe) = domains.tuple_of_smalls(&[2]);
        let (second_key, second_key_probe) = domains.tuple_of_smalls(&[3]);
        let (second_value, second_value_probe) = domains.tuple_of_smalls(&[4]);
        let pairs = vec![(key, value), (second_key, second_value)];
        let source_ptr = pairs.as_ptr();
        let source_capacity = pairs.capacity();
        let error = PersistentMapStore::from_pairs_with_semantic_workspace_limit(
            domains.vm.clone(),
            pairs,
            0,
        )
        .err()
        .unwrap();
        let (cause, pairs) = error.into_parts();
        assert!(
            matches!(
                &cause,
                PersistentMapRejection::SemanticWorkspaceLimit {
                    required_pair_visits: 3,
                    required_task_slots: 2,
                    required_nested_store_slots: 0,
                    required_nested_entry_slots: 0,
                    required_nested_dependency_slots: 0,
                    required_known_payload_bytes,
                    configured_known_payload_bytes: 0,
                    ..
                } if *required_known_payload_bytes > 0
            ),
            "unexpected semantic workspace rejection: {cause:?}"
        );
        assert_eq!(pairs.as_ptr(), source_ptr);
        assert_eq!(pairs.capacity(), source_capacity);
        assert_eq!(pairs[0].0.fragment_backing_strong_count(), Some(1));
        assert_eq!(pairs[0].1.fragment_backing_strong_count(), Some(1));
        assert_eq!(pairs[1].0.fragment_backing_strong_count(), Some(1));
        assert_eq!(pairs[1].1.fragment_backing_strong_count(), Some(1));
        drop(pairs);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
        assert!(second_key_probe.upgrade().is_none());
        assert!(second_value_probe.upgrade().is_none());

        let normal = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(2)), (small(3), small(4))],
        )
        .unwrap();
        assert_eq!(normal.len(), 2);
        // The strict-order comparison prepared the one scalar pair-task slot,
        // so latching the successful bound requires no additional reserve.
        assert_eq!(clear_pair_latch_reserve_attempts(), 0);
    }

    #[test]
    fn typed_oracle_matches_independent_semantic_adapter() {
        let domains = TestDomains::new();
        let (fragment, _) = domains.dag_tuple(true);
        let persistent = PersistentRootSemanticSource::new(&fragment).unwrap();
        let oracle_shared = IndependentSemanticSource::dag_tuple(true);
        let oracle_duplicated = IndependentSemanticSource::dag_tuple(false);
        let routing = FixedMapKeyState;

        assert!(exact_semantic_equal(&persistent, &oracle_shared).unwrap().0);
        assert!(
            exact_semantic_equal(&persistent, &oracle_duplicated)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &persistent).unwrap().0,
            exact_semantic_hash(&routing, &oracle_shared).unwrap().0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &persistent).unwrap().0,
            exact_semantic_hash(&routing, &oracle_duplicated).unwrap().0
        );

        for oracle in [
            IndependentSemanticSource {
                nodes: vec![IndependentNode::Small(9)],
                root: 0,
            },
            IndependentSemanticSource {
                nodes: vec![IndependentNode::Atom(Atom::known("semantic_adapter_atom"))],
                root: 0,
            },
            IndependentSemanticSource {
                nodes: vec![IndependentNode::Nil],
                root: 0,
            },
        ] {
            let persistent_root = match &oracle.nodes[0] {
                IndependentNode::Small(value) => small(*value),
                IndependentNode::Atom(atom) => {
                    PersistentRoot::inline(PortableImmediate::atom(atom.clone()))
                }
                IndependentNode::Nil => nil(),
                IndependentNode::BigInt(_)
                | IndependentNode::Float(_)
                | IndependentNode::LocalIdentity(_)
                | IndependentNode::Binary { .. }
                | IndependentNode::Tuple(_)
                | IndependentNode::NativeRecord { .. }
                | IndependentNode::Cons(_) => unreachable!(),
            };
            let persistent = PersistentRootSemanticSource::new(&persistent_root).unwrap();
            assert!(exact_semantic_equal(&persistent, &oracle).unwrap().0);
            assert_eq!(
                exact_semantic_hash(&routing, &persistent).unwrap().0,
                exact_semantic_hash(&routing, &oracle).unwrap().0
            );
        }
    }

    #[test]
    fn typed_oracle_matches_current_term_on_admitted_families() {
        // Term's exact equality and map-key behavior are independently pinned
        // to OTP 29.0.5 by term_ordering_differential.rs,
        // term_ordering_property.rs, and map_sort_invariant.rs. This adapter
        // proves those admitted current-Term projections agree with the typed
        // oracle without putting Term in the store.
        let domains = TestDomains::new();
        let (fragment, _) = domains.dag_tuple(true);
        let persistent = PersistentRootSemanticSource::new(&fragment).unwrap();
        let list = || Term::cons(Term::int(7), Term::nil());
        let term = Term::tuple(vec![list(), list()]);
        let term_source = CurrentTermSemanticSource { root: &term };
        let routing = FixedMapKeyState;
        assert!(exact_semantic_equal(&persistent, &term_source).unwrap().0);
        assert_eq!(
            exact_semantic_hash(&routing, &persistent).unwrap().0,
            exact_semantic_hash(&routing, &term_source).unwrap().0
        );

        for (persistent_root, term) in [
            (small(9), Term::int(9)),
            (
                atom("term_adapter_atom"),
                Term::atom(Atom::known("term_adapter_atom")),
            ),
            (nil(), Term::nil()),
        ] {
            let persistent = PersistentRootSemanticSource::new(&persistent_root).unwrap();
            let term_source = CurrentTermSemanticSource { root: &term };
            assert!(exact_semantic_equal(&persistent, &term_source).unwrap().0);
            assert_eq!(
                exact_semantic_hash(&routing, &persistent).unwrap().0,
                exact_semantic_hash(&routing, &term_source).unwrap().0
            );
        }
    }

    #[test]
    fn native_record_fragment_matches_current_term_and_drives_store_replacement() {
        let domains = TestDomains::new();
        let fields = [("left", 7), ("right", 11)];
        let (stored_key, stored_probe) =
            domains.native_record_of_smalls("record_module", "record_name", true, &fields);
        let (lookup_key, lookup_probe) =
            domains.native_record_of_smalls("record_module", "record_name", true, &fields);
        let (verify_key, verify_probe) =
            domains.native_record_of_smalls("record_module", "record_name", true, &fields);
        let current = native_record_term("record_module", "record_name", true, &fields);
        let persistent = PersistentRootSemanticSource::new(&lookup_key).unwrap();
        let current = CurrentTermSemanticSource { root: &current };

        assert!(exact_semantic_equal(&persistent, &current).unwrap().0);
        assert_eq!(
            exact_semantic_compare(&persistent, &current).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &persistent)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &current).unwrap().0
        );

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, small(1))],
        )
        .unwrap();
        let scope = store.scope(&domains.vm).unwrap();
        assert_small(scope.get(&lookup_key).unwrap().0.unwrap().value(), 1);
        let replacement = scope.put(lookup_key, small(2)).unwrap();
        assert!(replacement.report.replaced);
        assert_small(replacement.previous.as_deref().unwrap().value(), 1);
        assert_small(
            replacement
                .store
                .scope(&domains.vm)
                .unwrap()
                .get(&verify_key)
                .unwrap()
                .0
                .unwrap()
                .value(),
            2,
        );
        drop(store);
        drop(replacement);
        drop(verify_key);
        assert!(stored_probe.upgrade().is_none());
        assert!(lookup_probe.upgrade().is_none());
        assert!(verify_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_resource_identity_matches_current_term_and_retires_exactly() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let current_term = Term::resource(resource.clone());
        let (stored_key, stored_probe) = domains.resource(resource.clone());
        let (lookup_key, lookup_probe) = domains.resource(resource.clone());
        let (verify_key, verify_probe) = domains.resource(resource.clone());

        let persistent = PersistentRootSemanticSource::new(&lookup_key).unwrap();
        let current = CurrentTermSemanticSource {
            root: &current_term,
        };
        assert!(exact_semantic_equal(&persistent, &current).unwrap().0);
        assert_eq!(
            exact_semantic_compare(&persistent, &current).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &persistent)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &current).unwrap().0
        );

        let first = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, small(1))],
        )
        .unwrap();
        assert_small(
            first
                .scope(&domains.vm)
                .unwrap()
                .get(&lookup_key)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        let replaced = first
            .scope(&domains.vm)
            .unwrap()
            .put(lookup_key, small(2))
            .unwrap();
        assert!(replaced.report.replaced);
        assert_small(
            replaced
                .store
                .scope(&domains.vm)
                .unwrap()
                .get(&verify_key)
                .unwrap()
                .0
                .unwrap()
                .value(),
            2,
        );
        let removed = replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .remove(&verify_key)
            .unwrap();
        assert!(removed.report.removed);

        drop((first, replaced, removed, verify_key));
        assert!(stored_probe.upgrade().is_none());
        assert!(lookup_probe.upgrade().is_none());
        assert!(verify_probe.upgrade().is_none());
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
        drop((current_term, resource));
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_local_magic_refs_match_current_term_and_retain_payload_exactly() {
        let domains = TestDomains::new();
        let stored_drops = Arc::new(AtomicUsize::new(0));
        let stored_saves = Arc::new(AtomicUsize::new(0));
        let incoming_drops = Arc::new(AtomicUsize::new(0));
        let incoming_saves = Arc::new(AtomicUsize::new(0));
        let identity = domains.vm.mint_ref_words(&[7, 11, 13]).unwrap();
        let (stored_payload, stored_program) =
            tracked_magic_payload(Arc::clone(&stored_drops), Arc::clone(&stored_saves));
        let (key, key_probe) = domains.magic_ref(identity.clone(), stored_payload);
        assert_eq!(stored_program.strong_count(), 1);
        let current_magic =
            Term::magic_reference(identity.clone(), MagicPayload::new(Arc::new(0x84_u64)));
        let current_ref = Term::from(identity.clone());
        let (ordinary, ordinary_probe) = domains.local_ref(identity.ids());
        let independent = IndependentSemanticSource {
            nodes: vec![IndependentNode::LocalIdentity(
                SemanticLocalIdentity::reference(identity.ids()).unwrap(),
            )],
            root: 0,
        };
        assert_root_matches_same_vm_current_term(&key, &current_magic, &domains.vm);
        assert_root_matches_same_vm_current_term(&key, &current_ref, &domains.vm);
        let key_source = PersistentRootSemanticSource::new(&key).unwrap();
        assert!(exact_semantic_equal(&key_source, &independent).unwrap().0);
        assert_eq!(
            exact_semantic_compare(&key_source, &independent).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &key_source)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &independent)
                .unwrap()
                .0
        );
        assert!(semantic_equal(&key, &ordinary).unwrap().0);
        assert_eq!(
            semantic_compare(&key, &ordinary).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &key).unwrap().0,
            semantic_hash(&FixedMapKeyState, &ordinary).unwrap().0
        );

        let first = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(1))],
        )
        .unwrap();
        assert_small(
            first
                .scope(&domains.vm)
                .unwrap()
                .get(&ordinary)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        let (incoming_payload, incoming_program) =
            tracked_magic_payload(Arc::clone(&incoming_drops), Arc::clone(&incoming_saves));
        let (incoming, incoming_probe) = domains.magic_ref(identity.clone(), incoming_payload);
        assert_eq!(incoming_program.strong_count(), 1);
        let replaced = first
            .scope(&domains.vm)
            .unwrap()
            .put(incoming, small(2))
            .unwrap();
        assert!(replaced.report.replaced);
        assert_small(
            replaced
                .store
                .scope(&domains.vm)
                .unwrap()
                .get(&ordinary)
                .unwrap()
                .0
                .unwrap()
                .value(),
            2,
        );
        let ordered = replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        let (peer_key, peer_probe) = domains.local_ref(identity.ids());
        let peer = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(peer_key, small(2))],
        )
        .unwrap();
        assert_eq!(
            replaced
                .store
                .scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&peer)
                .unwrap()
                .0,
            Ordering::Equal
        );
        let removed = replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .remove(&ordinary)
            .unwrap();
        assert!(removed.report.removed);
        assert!(removed.store.is_empty());
        assert_eq!(stored_program.strong_count(), 1);
        assert_eq!(incoming_program.strong_count(), 1);
        assert_eq!(stored_saves.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(incoming_saves.load(AtomicOrdering::Relaxed), 0);

        drop((first, replaced, removed, ordered, peer));
        assert!(key_probe.upgrade().is_none());
        assert!(incoming_probe.upgrade().is_none());
        assert_eq!(stored_program.strong_count(), 0);
        assert_eq!(incoming_program.strong_count(), 0);
        assert_eq!(stored_drops.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(incoming_drops.load(AtomicOrdering::Relaxed), 1);
        drop((ordinary, current_magic, current_ref));
        assert!(ordinary_probe.upgrade().is_none());
        assert!(peer_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_local_magic_shells_order_nested_and_accounting_are_exact() {
        let domains = TestDomains::new();
        let cases: &[&[u32]] = &[
            &[0],
            &[7, 0],
            &[7, 11, 3],
            &[7, 1 << 16, 3],
            &[7, 1 << 17, 3],
            &[7, (1 << 16) | (1 << 17), 3],
            &[7, 11, 3, 5],
            &[1, 1 << 16, 3, 0x43, 0],
            &[(1 << 18) - 1, 11, 3, 5, 9],
        ];
        for words in cases {
            let identity = crate::Ref::from_internal(domains.vm.clone(), words);
            let (magic, magic_probe) =
                domains.magic_ref(identity.clone(), MagicPayload::new(Arc::new(words.len())));
            let (ordinary, ordinary_probe) = domains.local_ref(words);
            let current = Term::magic_reference(identity, MagicPayload::new(Arc::new(0x84_u8)));
            assert_root_matches_same_vm_current_term(&magic, &current, &domains.vm);
            assert!(semantic_equal(&magic, &ordinary).unwrap().0);
            assert_eq!(
                semantic_compare(&magic, &ordinary).unwrap().0,
                Ordering::Equal
            );
            assert_eq!(
                semantic_hash(&FixedMapKeyState, &magic).unwrap().0,
                semantic_hash(&FixedMapKeyState, &ordinary).unwrap().0
            );
            drop((magic, ordinary, current));
            assert!(magic_probe.upgrade().is_none());
            assert!(ordinary_probe.upgrade().is_none());
        }

        let (short, short_probe) = domains.magic_ref(
            crate::Ref::from_internal(domains.vm.clone(), &[7, 11, 3]),
            MagicPayload::new(Arc::new(1_u8)),
        );
        let (trailing, trailing_probe) = domains.magic_ref(
            crate::Ref::from_internal(domains.vm.clone(), &[7, 11, 3, 0, 0]),
            MagicPayload::new(Arc::new(2_u8)),
        );
        assert!(semantic_equal(&short, &trailing).unwrap().0);
        assert_eq!(
            semantic_compare(&short, &trailing).unwrap().0,
            Ordering::Equal
        );
        let (low_first_high_second, first_probe) = domains.magic_ref(
            crate::Ref::from_internal(domains.vm.clone(), &[1, 2]),
            MagicPayload::new(Arc::new(3_u8)),
        );
        let (high_first_low_second, second_probe) = domains.magic_ref(
            crate::Ref::from_internal(domains.vm.clone(), &[2, 1]),
            MagicPayload::new(Arc::new(4_u8)),
        );
        assert_eq!(
            semantic_compare(&low_first_high_second, &high_first_low_second)
                .unwrap()
                .0,
            Ordering::Greater,
            "MagicRef inherits OTP's normalized high-word-first Ref order"
        );
        drop((
            short,
            trailing,
            low_first_high_second,
            high_first_low_second,
        ));
        for probe in [short_probe, trailing_probe, first_probe, second_probe] {
            assert!(probe.upgrade().is_none());
        }

        let identity = domains.vm.mint_ref_words(&[41, 43, 47]).unwrap();
        let (tuple, tuple_probe) =
            domains.tuple_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(5_u8)));
        let (cons, cons_probe) =
            domains.cons_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(6_u8)));
        let (record, record_probe) = domains
            .native_record_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(7_u8)));
        let (direct, direct_probe) =
            domains.magic_ref(identity.clone(), MagicPayload::new(Arc::new(8_u8)));
        let current_magic =
            || Term::magic_reference(identity.clone(), MagicPayload::new(Arc::new(0x84_u8)));
        assert_root_matches_same_vm_current_term(
            &tuple,
            &Term::tuple(vec![current_magic()]),
            &domains.vm,
        );
        assert_root_matches_same_vm_current_term(
            &cons,
            &Term::cons(current_magic(), Term::nil()),
            &domains.vm,
        );
        assert_root_matches_same_vm_current_term(
            &record,
            &Term::native_record(NativeRecord {
                module: atom_registry::intern_atom(&Atom::known("magic_record_module")),
                name: atom_registry::intern_atom(&Atom::known("magic_record")),
                is_exported: true,
                fields: vec![(
                    atom_registry::intern_atom(&Atom::known("magic")),
                    current_magic(),
                )],
            }),
            &domains.vm,
        );
        let expected_bytes = [&tuple, &cons, &record, &direct]
            .into_iter()
            .map(|root| root.retained_fragment_requested_bytes())
            .sum::<u64>();
        let expected_allocations = [&tuple, &cons, &record, &direct]
            .into_iter()
            .map(|root| root.retained_fragment_requested_allocations())
            .sum::<u64>();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(tuple, cons), (record, direct)],
        )
        .unwrap();
        let observation = store.observe().unwrap();
        assert_eq!(observation.fragment_roots, 4);
        assert_eq!(observation.fragment_requested_bytes, expected_bytes);
        assert_eq!(
            observation.fragment_requested_allocations,
            expected_allocations
        );
        assert_eq!(
            store.external_lease_observation(),
            Ok(PersistentMapExternalLeaseObservation::default())
        );
        let (tuple_query, tuple_query_probe) =
            domains.tuple_with_magic_ref(identity.clone(), MagicPayload::new(Arc::new(9_u8)));
        let (record_query, record_query_probe) =
            domains.native_record_with_magic_ref(identity, MagicPayload::new(Arc::new(10_u8)));
        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&tuple_query)
                .unwrap()
                .0
                .is_some()
        );
        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&record_query)
                .unwrap()
                .0
                .is_some()
        );
        let ordered = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(ordered.0.rows().len(), 2);
        assert_eq!(ordered.1.retained_fragment_root_edges, 4);
        assert_eq!(ordered.1.retained_fragment_requested_bytes, expected_bytes);
        drop((tuple_query, record_query, ordered, store));
        for probe in [
            tuple_probe,
            cons_probe,
            record_probe,
            direct_probe,
            tuple_query_probe,
            record_query_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_local_magic_is_stable_across_distribution_terminalization() {
        let domains = TestDomains::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(domains.vm.clone());
        let drops = Arc::new(AtomicUsize::new(0));
        let saves = Arc::new(AtomicUsize::new(0));
        let identity = domains.vm.mint_ref_words(&[53, 59, 61]).unwrap();
        let (payload, program) = tracked_magic_payload(Arc::clone(&drops), Arc::clone(&saves));
        let (key, key_probe) = domains.magic_ref(identity.clone(), payload);
        let (query, query_probe) =
            domains.magic_ref(identity.clone(), MagicPayload::new(Arc::new(0x84_u8)));
        let (ordinary, ordinary_probe) = domains.local_ref(identity.ids());
        let current = Term::magic_reference(identity, MagicPayload::new(Arc::new(0x99_u8)));
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(1))],
        )
        .unwrap();
        let peer = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(ordinary, small(1))],
        )
        .unwrap();
        let before_hash = semantic_hash(&FixedMapKeyState, &query).unwrap().0;

        let token = domains.vm.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::select(
            NodeName::parse("persistent-magic@activation.test").unwrap(),
            29,
        );
        domains
            .vm
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &query).unwrap().0,
            before_hash
        );
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        assert_eq!(
            store
                .scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&peer)
                .unwrap()
                .0,
            Ordering::Equal
        );

        drop(runtime_owner);
        assert_root_matches_same_vm_current_term(&query, &current, &domains.vm);
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        assert_eq!(
            store
                .scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&peer)
                .unwrap()
                .0,
            Ordering::Equal
        );
        assert_eq!(program.strong_count(), 1);
        assert_eq!(saves.load(AtomicOrdering::Relaxed), 0);
        drop((query, current, store, peer, token));
        assert!(key_probe.upgrade().is_none());
        assert!(query_probe.upgrade().is_none());
        assert!(ordinary_probe.upgrade().is_none());
        assert_eq!(program.strong_count(), 0);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_local_magic_external_foreign_and_collision_boundaries_are_exact() {
        let domains = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let external_drops = Arc::new(AtomicUsize::new(0));
        let external_saves = Arc::new(AtomicUsize::new(0));
        let (external_payload, external_program) =
            tracked_magic_payload(Arc::clone(&external_drops), Arc::clone(&external_saves));
        let external_identity =
            crate::Ref::external(domains.vm.mint_ref_words(&[67, 71, 73]).unwrap().to_erly());
        let (external, external_probe) = domains.magic_ref(external_identity, external_payload);
        let failure = empty
            .scope(&domains.vm)
            .unwrap()
            .put(external, small(1))
            .err()
            .unwrap();
        assert_eq!(
            failure.cause(),
            &PersistentMapRejection::ExternalIdentityProvenance
        );
        let (_, external, value) = failure.into_parts();
        assert!(empty.is_empty());
        assert_eq!(external_program.strong_count(), 1);
        assert_eq!(external_saves.load(AtomicOrdering::Relaxed), 0);
        drop((external, value));
        assert!(external_probe.upgrade().is_none());
        assert_eq!(external_program.strong_count(), 0);
        assert_eq!(external_drops.load(AtomicOrdering::Relaxed), 1);

        let foreign = TestDomains::new();
        let foreign_drops = Arc::new(AtomicUsize::new(0));
        let foreign_saves = Arc::new(AtomicUsize::new(0));
        let (foreign_payload, foreign_program) =
            tracked_magic_payload(Arc::clone(&foreign_drops), Arc::clone(&foreign_saves));
        let failure = domains
            .fragment_domain
            .begin_magic_source(
                foreign.vm.mint_ref_words(&[79, 83, 89]).unwrap(),
                foreign_payload,
            )
            .err()
            .unwrap();
        assert_eq!(
            failure.rejection,
            FragmentMagicSourceRejection::ForeignInternal
        );
        let (foreign_identity, foreign_payload) = failure.into_parts();
        assert_eq!(foreign_program.strong_count(), 1);
        assert_eq!(foreign_saves.load(AtomicOrdering::Relaxed), 0);
        drop((foreign_identity, foreign_payload));
        assert_eq!(foreign_program.strong_count(), 0);
        assert_eq!(foreign_drops.load(AtomicOrdering::Relaxed), 1);

        let deferred_drops = Arc::new(AtomicUsize::new(0));
        let deferred_saves = Arc::new(AtomicUsize::new(0));
        let (deferred_payload, deferred_program) =
            tracked_magic_payload(Arc::clone(&deferred_drops), Arc::clone(&deferred_saves));
        let (deferred_key, deferred_key_probe) = domains.magic_ref(
            domains.vm.mint_ref_words(&[97, 101]).unwrap(),
            deferred_payload,
        );
        let (fault_value, fault_value_probe) = domains.native_record_with_binary_value();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let failure = empty
            .scope(&domains.vm)
            .unwrap()
            .put(deferred_key, fault_value)
            .err()
            .unwrap();
        assert_eq!(
            failure.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, deferred_key, fault_value) = failure.into_parts();
        assert!(empty.is_empty());
        assert_eq!(deferred_program.strong_count(), 1);
        assert_eq!(deferred_saves.load(AtomicOrdering::Relaxed), 0);
        assert!(deferred_key_probe.upgrade().is_some());
        assert!(fault_value_probe.upgrade().is_some());
        drop((deferred_key, fault_value));
        assert!(deferred_key_probe.upgrade().is_none());
        assert!(fault_value_probe.upgrade().is_none());
        assert_eq!(deferred_program.strong_count(), 0);
        assert_eq!(deferred_drops.load(AtomicOrdering::Relaxed), 1);

        let mut collision_probes = Vec::new();
        let mut rows = Vec::new();
        for (index, word) in [1_u32, 2, 3].into_iter().enumerate() {
            let (root, probe) = domains.magic_ref(
                domains.vm.mint_ref_words(&[word]).unwrap(),
                MagicPayload::new(Arc::new(index)),
            );
            collision_probes.push(probe);
            rows.push(PreplannedRow::new(
                MapKeyHash64::from_raw(37),
                root,
                small(i64::try_from((index + 1) * 10).unwrap()),
            ));
        }
        let mut workspace = PersistentSemanticWorkspace::default();
        let map = OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace)
            .unwrap_or_else(|_| panic!("forced MagicRef collision store must build"));
        let collision = PersistentMapStore {
            vm: domains.vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        };
        assert_eq!(collision.observe().unwrap().maximum_collision_width, 3);
        let ordered = collision
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert_eq!(
            ordered
                .rows()
                .iter()
                .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
                .collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
        drop((ordered, collision));
        for probe in collision_probes {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_local_magic_miri_fault_and_retirement_matrix() {
        let domains = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let key_drops = Arc::new(AtomicUsize::new(0));
        let key_saves = Arc::new(AtomicUsize::new(0));
        let value_drops = Arc::new(AtomicUsize::new(0));
        let value_saves = Arc::new(AtomicUsize::new(0));
        let (key_payload, key_program) =
            tracked_magic_payload(Arc::clone(&key_drops), Arc::clone(&key_saves));
        let (value_payload, value_program) =
            tracked_magic_payload(Arc::clone(&value_drops), Arc::clone(&value_saves));
        let (fault_key, fault_key_probe) =
            domains.magic_ref(domains.vm.mint_ref_words(&[103, 107]).unwrap(), key_payload);
        let (fault_value, fault_value_probe) = domains.native_record_with_magic_ref(
            domains.vm.mint_ref_words(&[109, 113]).unwrap(),
            value_payload,
        );
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let failure = empty
            .scope(&domains.vm)
            .unwrap()
            .put(fault_key, fault_value)
            .err()
            .unwrap();
        assert_eq!(
            failure.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, fault_key, fault_value) = failure.into_parts();
        assert!(empty.is_empty());
        assert!(fault_key_probe.upgrade().is_some());
        assert!(fault_value_probe.upgrade().is_some());
        assert_eq!(key_program.strong_count(), 1);
        assert_eq!(value_program.strong_count(), 1);
        assert_eq!(key_saves.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(value_saves.load(AtomicOrdering::Relaxed), 0);
        drop((fault_key, fault_value));
        assert!(fault_key_probe.upgrade().is_none());
        assert!(fault_value_probe.upgrade().is_none());
        assert_eq!(key_program.strong_count(), 0);
        assert_eq!(value_program.strong_count(), 0);
        assert_eq!(key_drops.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(value_drops.load(AtomicOrdering::Relaxed), 1);

        let retained_drops = Arc::new(AtomicUsize::new(0));
        let retained_saves = Arc::new(AtomicUsize::new(0));
        let (retained_payload, retained_program) =
            tracked_magic_payload(Arc::clone(&retained_drops), Arc::clone(&retained_saves));
        let identity = domains.vm.mint_ref_words(&[127, 131, 137]).unwrap();
        let (key, key_probe) = domains.magic_ref(identity, retained_payload);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(1))],
        )
        .unwrap();
        let retained = store.clone();
        let cursor = store.cursor().unwrap();
        let materialization = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        let (query, query_probe) = domains.local_ref(&[127, 131, 137]);
        let removed = store.scope(&domains.vm).unwrap().remove(&query).unwrap();
        assert!(removed.report.removed);
        assert!(removed.store.is_empty());
        assert_eq!(retained_program.strong_count(), 1);
        assert_eq!(retained_saves.load(AtomicOrdering::Relaxed), 0);
        drop((store, retained, removed, query));
        assert!(query_probe.upgrade().is_none());
        assert!(key_probe.upgrade().is_some());
        drop(cursor);
        assert!(key_probe.upgrade().is_some());
        drop(materialization);
        assert!(key_probe.upgrade().is_none());
        assert_eq!(retained_program.strong_count(), 0);
        assert_eq!(retained_drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_local_magic_hostile_payload_retirement_is_contained() {
        let domains = TestDomains::new();
        let hostile_drops = Arc::new(AtomicUsize::new(0));
        let (hostile, hostile_probe) = domains.magic_ref(
            domains.vm.mint_ref_words(&[139]).unwrap(),
            MagicPayload::new(Arc::new(HostilePersistentMapMagic(Arc::clone(
                &hostile_drops,
            )))),
        );
        let hostile_store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(hostile, small(1))],
        )
        .unwrap();
        let outcome = catch_unwind(AssertUnwindSafe(|| drop(hostile_store)));
        assert!(outcome.is_ok());
        assert!(hostile_probe.upgrade().is_none());
        assert_eq!(hostile_drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_resource_order_nested_values_and_accounting_are_exact() {
        let domains = TestDomains::new();
        let first_drops = Arc::new(AtomicUsize::new(0));
        let second_drops = Arc::new(AtomicUsize::new(0));
        let first = counted_resource(Arc::clone(&first_drops));
        let second = counted_resource(Arc::clone(&second_drops));
        let (first_root, first_probe) = domains.resource(first.clone());
        let (same_root, same_probe) = domains.resource(first.clone());
        let (second_root, second_probe) = domains.resource(second.clone());
        let expected_requested_bytes = first_root
            .retained_fragment_requested_bytes()
            .checked_add(second_root.retained_fragment_requested_bytes())
            .unwrap();
        let expected_requested_allocations = first_root
            .retained_fragment_requested_allocations()
            .checked_add(second_root.retained_fragment_requested_allocations())
            .unwrap();
        let first_edges = first.strong_count();
        let second_edges = second.strong_count();

        let persistent = PersistentRootSemanticSource::new(&first_root).unwrap();
        let independent = IndependentResourceSemanticSource { resource: &first };
        assert!(exact_semantic_equal(&persistent, &independent).unwrap().0);
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &persistent)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &independent)
                .unwrap()
                .0
        );
        assert!(semantic_equal(&first_root, &same_root).unwrap().0);
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &first_root).unwrap().0,
            semantic_hash(&FixedMapKeyState, &same_root).unwrap().0
        );
        let expected = first.as_ptr().addr().cmp(&second.as_ptr().addr());
        assert_ne!(expected, Ordering::Equal);
        assert_eq!(
            semantic_compare(&first_root, &second_root).unwrap().0,
            expected
        );
        assert_eq!(
            Term::resource(first.clone()).cmp(&Term::resource(second.clone())),
            expected
        );
        assert_eq!(first.strong_count(), first_edges);
        assert_eq!(second.strong_count(), second_edges);

        let (reference, reference_probe) = domains.local_ref(&[1]);
        let (port, port_probe) = domains.local_port(1);
        assert_eq!(
            semantic_compare(&reference, &first_root).unwrap().0,
            Ordering::Less
        );
        assert_eq!(
            semantic_compare(&first_root, &port).unwrap().0,
            Ordering::Less
        );

        let (tuple, tuple_probe) = domains.tuple_with_resource(first.clone());
        let (cons, cons_probe) = domains.cons_with_resource(first.clone());
        let (record, record_probe) = domains.native_record_with_resource(first.clone());
        assert_root_matches_current_term(&tuple, &Term::tuple(vec![Term::resource(first.clone())]));
        assert_root_matches_current_term(
            &cons,
            &Term::cons(Term::resource(first.clone()), Term::nil()),
        );
        assert_root_matches_current_term(
            &record,
            &Term::native_record(NativeRecord {
                module: atom_registry::intern_atom(&Atom::known("resource_record_module")),
                name: atom_registry::intern_atom(&Atom::known("resource_record")),
                is_exported: true,
                fields: vec![(
                    atom_registry::intern_atom(&Atom::known("resource")),
                    Term::resource(first.clone()),
                )],
            }),
        );
        first.close();
        assert!(first.is_closed());
        assert!(semantic_equal(&first_root, &same_root).unwrap().0);
        let (tuple_query, tuple_query_probe) = domains.tuple_with_resource(first.clone());
        let nested_store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(tuple, cons), (small(9), record), (small(10), same_root)],
        )
        .unwrap();
        let tuple_value = nested_store
            .scope(&domains.vm)
            .unwrap()
            .get(&tuple_query)
            .unwrap()
            .0
            .unwrap();
        assert_root_matches_current_term(
            tuple_value.value(),
            &Term::cons(Term::resource(first.clone()), Term::nil()),
        );
        let resource_value = nested_store
            .scope(&domains.vm)
            .unwrap()
            .get(&small(10))
            .unwrap()
            .0
            .unwrap();
        assert!(
            exact_semantic_equal(
                &PersistentRootSemanticSource::new(resource_value.value()).unwrap(),
                &IndependentResourceSemanticSource { resource: &first },
            )
            .unwrap()
            .0
        );
        let retained_first_edges = first.strong_count();
        let retained_second_edges = second.strong_count();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(second_root, small(2)), (first_root, small(1))],
        )
        .unwrap();
        let observation = store.observe().unwrap();
        assert_eq!(observation.fragment_backing_arc_edges, 2);
        assert_eq!(
            observation.fragment_requested_bytes,
            expected_requested_bytes
        );
        assert_eq!(
            observation.fragment_requested_allocations,
            expected_requested_allocations
        );
        assert_eq!(
            store.external_lease_observation(),
            Ok(PersistentMapExternalLeaseObservation::default())
        );
        let (ordered, report) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(
            ordered
                .rows()
                .iter()
                .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
                .collect::<Vec<_>>(),
            if expected == Ordering::Less {
                vec![1, 2]
            } else {
                vec![2, 1]
            }
        );
        assert_eq!(
            report.retained_fragment_requested_bytes,
            expected_requested_bytes
        );
        assert_eq!(
            report.retained_fragment_requested_allocations,
            expected_requested_allocations
        );
        assert_eq!(first.strong_count(), retained_first_edges);
        assert_eq!(second.strong_count(), retained_second_edges);

        drop((
            tuple_value,
            resource_value,
            tuple_query,
            nested_store,
            reference,
            port,
            ordered,
            store,
        ));
        for probe in [
            first_probe,
            same_probe,
            second_probe,
            reference_probe,
            port_probe,
            tuple_probe,
            cons_probe,
            record_probe,
            tuple_query_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
        drop((first, second));
        assert_eq!(first_drops.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(second_drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_resource_fault_collision_foreign_and_hostile_retirement_are_exact() {
        let domains = TestDomains::new();
        let foreign = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let foreign_drops = Arc::new(AtomicUsize::new(0));
        let (foreign_root, foreign_probe) =
            foreign.resource(counted_resource(Arc::clone(&foreign_drops)));
        arm_semantic_reserve_fault(0);
        assert_eq!(
            empty
                .scope(&domains.vm)
                .unwrap()
                .get(&foreign_root)
                .err()
                .unwrap(),
            PersistentMapRejection::ForeignRoot
        );
        assert_eq!(clear_semantic_reserve_fault(), (true, 0));
        drop(foreign_root);
        assert!(foreign_probe.upgrade().is_none());
        assert_eq!(foreign_drops.load(AtomicOrdering::Relaxed), 1);

        let deferred_drops = Arc::new(AtomicUsize::new(0));
        let (resource_key, resource_probe) =
            domains.resource(counted_resource(Arc::clone(&deferred_drops)));
        let (fault_value, fault_probe) = domains.native_record_with_binary_value();
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let error = empty
            .scope(&domains.vm)
            .unwrap()
            .put(resource_key, fault_value)
            .err()
            .unwrap();
        assert_eq!(
            error.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, resource_key, fault_value) = error.into_parts();
        assert!(empty.is_empty());
        assert!(resource_probe.upgrade().is_some());
        assert!(fault_probe.upgrade().is_some());
        drop((resource_key, fault_value));
        assert!(resource_probe.upgrade().is_none());
        assert!(fault_probe.upgrade().is_none());
        assert_eq!(deferred_drops.load(AtomicOrdering::Relaxed), 1);

        let fault_drops = Arc::new(AtomicUsize::new(0));
        let (fault_key, fault_probe) = domains.resource(counted_resource(Arc::clone(&fault_drops)));
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let error = empty
            .scope(&domains.vm)
            .unwrap()
            .put(fault_key, small(1))
            .err()
            .unwrap();
        assert_eq!(
            error.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, fault_key, _) = error.into_parts();
        assert!(fault_probe.upgrade().is_some());
        drop(fault_key);
        assert!(fault_probe.upgrade().is_none());
        assert_eq!(fault_drops.load(AtomicOrdering::Relaxed), 1);

        let left_drops = Arc::new(AtomicUsize::new(0));
        let right_drops = Arc::new(AtomicUsize::new(0));
        let left_resource = counted_resource(Arc::clone(&left_drops));
        let right_resource = counted_resource(Arc::clone(&right_drops));
        let left_address = left_resource.as_ptr().addr();
        let right_address = right_resource.as_ptr().addr();
        assert_ne!(left_address, right_address);
        let (left, left_probe) = domains.resource(left_resource);
        let (right, right_probe) = domains.resource(right_resource);
        let rows = if left_address < right_address {
            vec![
                PreplannedRow::new(MapKeyHash64::from_raw(37), left, small(10)),
                PreplannedRow::new(MapKeyHash64::from_raw(37), right, small(20)),
            ]
        } else {
            vec![
                PreplannedRow::new(MapKeyHash64::from_raw(37), right, small(20)),
                PreplannedRow::new(MapKeyHash64::from_raw(37), left, small(10)),
            ]
        };
        let mut workspace = PersistentSemanticWorkspace::default();
        let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
            Ok(map) => map,
            Err(error) => panic!(
                "forced Resource collision store must build: {:?}",
                error.cause()
            ),
        };
        let collision_store = PersistentMapStore {
            vm: domains.vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        };
        assert_eq!(
            collision_store.observe().unwrap().maximum_collision_width,
            2
        );
        drop(collision_store);
        assert!(left_probe.upgrade().is_none());
        assert!(right_probe.upgrade().is_none());
        assert_eq!(left_drops.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(right_drops.load(AtomicOrdering::Relaxed), 1);

        let hostile_drops = Arc::new(AtomicUsize::new(0));
        let (hostile, hostile_probe) =
            domains.resource(hostile_resource(Arc::clone(&hostile_drops)));
        drop(hostile);
        assert!(hostile_probe.upgrade().is_none());
        assert_eq!(hostile_drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_resource_duplicate_update_cursor_and_remove_policies_are_exact() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let pairs = vec![
            (domains.resource(resource.clone()).0, small(1)),
            (domains.resource(resource.clone()).0, small(2)),
        ];
        let store =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs).unwrap();
        assert_eq!(store.len(), 1);
        let (query, query_probe) = domains.resource(resource.clone());
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            2,
        );
        let mut cursor = store.cursor().unwrap();
        assert_small(cursor.current().unwrap().1, 2);
        cursor.advance().unwrap();
        assert!(cursor.current().is_none());

        let duplicate_pairs = vec![
            (domains.resource(resource.clone()).0, small(3)),
            (domains.resource(resource.clone()).0, small(4)),
        ];
        let duplicate = PersistentMapStore::from_hamt_pairs_reject_duplicates(
            domains.vm.clone(),
            duplicate_pairs,
        )
        .err()
        .unwrap();
        assert_eq!(duplicate.cause(), &PersistentMapRejection::DuplicateKey);
        drop(duplicate);

        let updated = store
            .scope(&domains.vm)
            .unwrap()
            .update_existing(domains.resource(resource.clone()).0, small(5))
            .unwrap();
        assert_small(
            updated
                .store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            5,
        );
        let removed = updated
            .store
            .scope(&domains.vm)
            .unwrap()
            .remove(&query)
            .unwrap();
        assert!(removed.store.is_empty());
        drop((cursor, store, updated, removed, query));
        assert!(query_probe.upgrade().is_none());
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
        drop(resource);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_resource_miri_fault_and_version_retirement_matrix() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let (key, key_probe) = domains.resource(resource.clone());
        let first = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(1))],
        )
        .unwrap();
        let retained = first.clone();
        let (replacement, replacement_probe) = domains.resource(resource.clone());
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let error = first
            .scope(&domains.vm)
            .unwrap()
            .put(replacement, small(2))
            .err()
            .unwrap();
        let (_, replacement, _) = error.into_parts();
        assert!(replacement_probe.upgrade().is_some());
        drop(replacement);
        assert!(replacement_probe.upgrade().is_none());
        drop(first);
        assert!(key_probe.upgrade().is_some());
        drop(retained);
        assert!(key_probe.upgrade().is_none());
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
        drop(resource);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn native_record_order_matches_pinned_otp_metadata_then_values() {
        let domains = TestDomains::new();
        let late_atom = atom_registry::intern_atom(&Atom::known("zz_record_index_first"));
        let early_atom = atom_registry::intern_atom(&Atom::known("aa_record_index_second"));
        assert!(late_atom.index() < early_atom.index());
        assert!(early_atom.atom().as_str() < late_atom.atom().as_str());

        let assert_order = |left: (&str, &str, bool, &[(&str, i64)]),
                            right: (&str, &str, bool, &[(&str, i64)]),
                            expected: Ordering| {
            let (left_root, _) = domains.native_record_of_smalls(left.0, left.1, left.2, left.3);
            let (right_root, _) =
                domains.native_record_of_smalls(right.0, right.1, right.2, right.3);
            let left_term = native_record_term(left.0, left.1, left.2, left.3);
            let right_term = native_record_term(right.0, right.1, right.2, right.3);
            assert_production_workspace_matches_oracle(&left_root, &right_root);
            assert_production_workspace_matches_oracle(&right_root, &left_root);
            let fragment_order = semantic_compare(&left_root, &right_root).unwrap().0;
            let term_order = left_term.cmp(&right_term);
            assert_eq!(fragment_order, expected);
            assert_eq!(fragment_order, term_order);
        };

        assert_order(
            ("aa_record_index_second", "r", false, &[("a", 0)]),
            ("zz_record_index_first", "r", false, &[("a", 0)]),
            Ordering::Less,
        );
        assert_order(
            ("m", "aa_record_name", false, &[("a", 0)]),
            ("m", "zz_record_name", false, &[("a", 0)]),
            Ordering::Less,
        );
        assert_order(
            ("m", "r", false, &[("a", 0)]),
            ("m", "r", true, &[("a", 0)]),
            Ordering::Less,
        );
        assert_order(
            ("m", "r", true, &[("z", 255)]),
            ("m", "r", true, &[("a", 0), ("b", 0)]),
            Ordering::Less,
        );
        assert_order(
            ("m", "r", true, &[("a", 100), ("b", 0)]),
            ("m", "r", true, &[("a", 0), ("c", 0)]),
            Ordering::Less,
        );
        assert_order(
            ("m", "r", true, &[("z", 1), ("a", 2)]),
            ("m", "r", true, &[("a", 1), ("z", 2)]),
            Ordering::Greater,
        );
        assert_order(
            ("m", "r", true, &[("a", 1), ("b", 100)]),
            ("m", "r", true, &[("a", 2), ("b", 0)]),
            Ordering::Less,
        );
        assert_order(
            ("m", "r", true, &[("a", 1), ("b", 2)]),
            ("m", "r", true, &[("a", 1), ("b", 3)]),
            Ordering::Less,
        );
    }

    #[test]
    fn native_record_values_preserve_dag_semantics_and_cross_family_rank() {
        let domains = TestDomains::new();
        let (shared, _) = domains.native_record_dag(true);
        let (duplicated, _) = domains.native_record_dag(false);
        let routing = FixedMapKeyState;
        assert!(semantic_equal(&shared, &duplicated).unwrap().0);
        assert_eq!(
            semantic_compare(&shared, &duplicated).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            semantic_hash(&routing, &shared).unwrap().0,
            semantic_hash(&routing, &duplicated).unwrap().0
        );
        assert_production_workspace_matches_oracle(&shared, &duplicated);

        let list = || Term::cons(Term::int(7), Term::nil());
        let current = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("record_dag_module")),
            name: atom_registry::intern_atom(&Atom::known("record_dag_name")),
            is_exported: true,
            fields: vec![
                (atom_registry::intern_atom(&Atom::known("left")), list()),
                (atom_registry::intern_atom(&Atom::known("right")), list()),
            ],
        });
        let shared_source = PersistentRootSemanticSource::new(&shared).unwrap();
        let current_source = CurrentTermSemanticSource { root: &current };
        assert!(
            exact_semantic_equal(&shared_source, &current_source)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &shared_source).unwrap().0,
            exact_semantic_hash(&routing, &current_source).unwrap().0
        );

        let independent = IndependentSemanticSource {
            nodes: vec![
                IndependentNode::Small(7),
                IndependentNode::Nil,
                IndependentNode::Cons([0, 1]),
                IndependentNode::NativeRecord {
                    module: Atom::known("record_dag_module"),
                    name: Atom::known("record_dag_name"),
                    is_exported: true,
                    field_names: vec![Atom::known("left"), Atom::known("right")],
                    values: vec![2, 2],
                },
            ],
            root: 3,
        };
        assert!(
            exact_semantic_equal(&shared_source, &independent)
                .unwrap()
                .0
        );

        let (tuple, _) = domains.tuple_of_smalls(&[0]);
        let (cons, _) = domains.proper_list(&[0]);
        assert_eq!(semantic_compare(&tuple, &shared).unwrap().0, Ordering::Less);
        assert_eq!(semantic_compare(&shared, &nil()).unwrap().0, Ordering::Less);
        assert_eq!(semantic_compare(&nil(), &cons).unwrap().0, Ordering::Less);

        let mut workspace = PersistentSemanticWorkspace::default();
        let (_, shared_signature) = workspace
            .hash_root_with_signature(&routing, &shared)
            .unwrap();
        let (_, duplicated_signature) = workspace
            .hash_root_with_signature(&routing, &duplicated)
            .unwrap();
        assert_eq!(shared_signature.object_count, 2);
        assert_eq!(duplicated_signature.object_count, 3);
        assert_eq!(shared_signature.max_object_arity, 2);
        assert_eq!(duplicated_signature.max_object_arity, 2);

        let (nested, _) = domains.nested_native_record();
        let (nested_peer, _) = domains.nested_native_record();
        assert_production_workspace_matches_oracle(&nested, &nested_peer);
        let nested_current = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("outer_record_module")),
            name: atom_registry::intern_atom(&Atom::known("outer_record")),
            is_exported: true,
            fields: vec![(
                atom_registry::intern_atom(&Atom::known("child")),
                Term::native_record(NativeRecord {
                    module: atom_registry::intern_atom(&Atom::known("inner_record_module")),
                    name: atom_registry::intern_atom(&Atom::known("inner_record")),
                    is_exported: false,
                    fields: vec![(
                        atom_registry::intern_atom(&Atom::known("value")),
                        Term::int(9),
                    )],
                }),
            )],
        });
        let nested_source = PersistentRootSemanticSource::new(&nested).unwrap();
        let nested_current_source = CurrentTermSemanticSource {
            root: &nested_current,
        };
        assert!(
            exact_semantic_equal(&nested_source, &nested_current_source)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_compare(&nested_source, &nested_current_source)
                .unwrap()
                .0,
            Ordering::Equal
        );
        assert_eq!(
            exact_semantic_hash(&routing, &nested_source).unwrap().0,
            exact_semantic_hash(&routing, &nested_current_source)
                .unwrap()
                .0
        );
    }

    #[test]
    fn native_record_admits_binary_descendants_and_matches_current_term() {
        let domains = TestDomains::new();
        let (record, record_probe) = domains.native_record_with_binary_value();
        let current = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("record_binary_module")),
            name: atom_registry::intern_atom(&Atom::known("record_binary_name")),
            is_exported: false,
            fields: vec![(
                atom_registry::intern_atom(&Atom::known("payload")),
                Term::binary(Vec::new()),
            )],
        });
        assert_root_matches_current_term(&record, &current);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(record, small(1))],
        )
        .unwrap();
        let (query, query_probe) = domains.native_record_with_binary_value();
        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .is_some()
        );
        assert!(record_probe.upgrade().is_some());
        drop((query, store, current));
        assert!(record_probe.upgrade().is_none());
        assert!(query_probe.upgrade().is_none());
    }

    #[test]
    fn vm_local_identity_roots_match_current_term_and_drive_store_versions() {
        let domains = TestDomains::new();
        let ordinary_words = [7, 11, 3];
        let (ordinary, ordinary_probe) = domains.local_ref(&ordinary_words);
        let ordinary_term = Term::from(domains.vm.mint_ref_words(&ordinary_words).unwrap());
        assert_root_matches_same_vm_current_term(&ordinary, &ordinary_term, &domains.vm);

        let independent = IndependentSemanticSource {
            nodes: vec![IndependentNode::LocalIdentity(
                SemanticLocalIdentity::reference(&ordinary_words).unwrap(),
            )],
            root: 0,
        };
        let ordinary_source = PersistentRootSemanticSource::new(&ordinary).unwrap();
        assert!(
            exact_semantic_equal(&ordinary_source, &independent)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &ordinary_source)
                .unwrap()
                .0,
            exact_semantic_hash(&FixedMapKeyState, &independent)
                .unwrap()
                .0
        );

        let (port, port_probe) = domains.local_port((1 << 60) - 1);
        let port_term = Term::from(domains.vm.mint_port((1 << 60) - 1).unwrap());
        assert_root_matches_same_vm_current_term(&port, &port_term, &domains.vm);
        let (pid, pid_probe) = domains.local_pid((1 << 28) - 1, u32::MAX);
        let pid_term = Term::from(domains.vm.mint_pid((1 << 28) - 1, u32::MAX).unwrap());
        assert_root_matches_same_vm_current_term(&pid, &pid_term, &domains.vm);

        let (tuple_identity, tuple_probe) = domains.tuple_with_local_ref(&ordinary_words);
        let tuple_term = Term::tuple(vec![ordinary_term.clone()]);
        assert_root_matches_same_vm_current_term(&tuple_identity, &tuple_term, &domains.vm);
        let (cons_identity, cons_probe) = domains.cons_with_local_port(17);
        let cons_term = Term::cons(Term::from(domains.vm.mint_port(17).unwrap()), Term::nil());
        assert_root_matches_same_vm_current_term(&cons_identity, &cons_term, &domains.vm);
        let (record_identity, record_probe) = domains.native_record_with_local_pid(19, 23);
        let record_term = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("identity_record_module")),
            name: atom_registry::intern_atom(&Atom::known("identity_record")),
            is_exported: true,
            fields: vec![(
                atom_registry::intern_atom(&Atom::known("pid")),
                Term::from(domains.vm.mint_pid(19, 23).unwrap()),
            )],
        });
        assert_root_matches_same_vm_current_term(&record_identity, &record_term, &domains.vm);

        let (float, _) = domains.boxed_float(-0.0);
        let (tuple, _) = domains.tuple_of_smalls(&[]);
        let (record, _) = domains.native_record_of_smalls(
            "rank_identity_module",
            "rank_identity_record",
            false,
            &[],
        );
        let (cons, _) = domains.proper_list(&[1]);
        let (fun, fun_probe) = domains.fun_of_smalls(
            FunKind::External,
            "rank_fun_module",
            "rank_fun_function",
            1,
            u32::MAX,
            0,
            0,
            0,
            None,
            false,
            &[],
        );
        let fun_term = Term::fun(crate::FunClosure {
            module: atom_registry::intern_atom(&Atom::known("rank_fun_module")),
            function: atom_registry::intern_atom(&Atom::known("rank_fun_function")),
            arity: 1,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        let rank_rows = [
            (small(0), Term::int(0)),
            (float, Term::float(-0.0)),
            (
                atom("identity_rank_atom"),
                Term::atom(Atom::known("identity_rank_atom")),
            ),
            (ordinary.clone(), ordinary_term.clone()),
            (fun, fun_term),
            (port.clone(), port_term.clone()),
            (pid.clone(), pid_term.clone()),
            (tuple, Term::tuple(vec![])),
            (
                record,
                Term::native_record(NativeRecord {
                    module: atom_registry::intern_atom(&Atom::known("rank_identity_module")),
                    name: atom_registry::intern_atom(&Atom::known("rank_identity_record")),
                    is_exported: false,
                    fields: vec![],
                }),
            ),
            (nil(), Term::nil()),
            (cons, Term::cons(Term::int(1), Term::nil())),
        ];
        for pair in rank_rows.windows(2) {
            assert_eq!(
                semantic_compare(&pair[0].0, &pair[1].0).unwrap().0,
                Ordering::Less
            );
            assert_eq!(pair[0].1.cmp(&pair[1].1), Ordering::Less);
        }
        assert_eq!(SemanticLocalIdentity::reference(&[1]).unwrap().rank(), 3);
        assert_eq!(
            SemanticObjectHeader::FunExternal {
                module: "m",
                function: "f",
                arity: 0,
            }
            .rank(),
            4
        );
        assert_eq!(SemanticLocalIdentity::Port { id: 1 }.rank(), 5);
        assert_eq!(SemanticLocalIdentity::Pid { id: 1, serial: 1 }.rank(), 6);
        assert_eq!(SemanticObjectHeader::Tuple { arity: 0 }.rank(), 7);
        assert_eq!(
            SemanticObjectHeader::NativeRecord {
                module: "m",
                name: "r",
                is_exported: false,
                field_count: 0,
            }
            .rank(),
            8
        );
        assert_eq!(scalar_rank(&SemanticScalar::Nil), 10);
        assert_eq!(SemanticObjectHeader::Cons.rank(), 11);
        drop(rank_rows);
        assert!(fun_probe.upgrade().is_none());

        let (stored_key, stored_key_probe) = domains.local_ref(&[7, 11, 3, 0]);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, small(1))],
        )
        .unwrap();
        assert_eq!(store.len(), 1);
        let (lookup_key, lookup_probe) = domains.local_ref(&ordinary_words);
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&lookup_key)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        let (replacement_key, replacement_key_probe) = domains.local_ref(&ordinary_words);
        let replacement = store
            .scope(&domains.vm)
            .unwrap()
            .put(replacement_key, small(2))
            .unwrap();
        assert!(replacement.report.replaced);
        assert_small(
            replacement
                .store
                .scope(&domains.vm)
                .unwrap()
                .get(&lookup_key)
                .unwrap()
                .0
                .unwrap()
                .value(),
            2,
        );
        let removed = replacement
            .store
            .scope(&domains.vm)
            .unwrap()
            .remove(&lookup_key)
            .unwrap();
        assert!(removed.report.removed);
        assert!(
            removed
                .store
                .scope(&domains.vm)
                .unwrap()
                .get(&lookup_key)
                .unwrap()
                .0
                .is_none()
        );

        let ordered = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(pid, small(10)), (port, small(20)), (ordinary, small(30))],
        )
        .unwrap();
        assert_eq!(
            ordered.external_lease_observation(),
            Ok(PersistentMapExternalLeaseObservation::default())
        );
        let (materialization, _) = ordered
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        let values: Vec<_> = materialization
            .rows()
            .iter()
            .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
            .collect();
        assert_eq!(values, vec![30, 20, 10]);

        drop((tuple_identity, cons_identity, record_identity));
        assert!(tuple_probe.upgrade().is_none());
        assert!(cons_probe.upgrade().is_none());
        assert!(record_probe.upgrade().is_none());
        assert!(replacement_key_probe.upgrade().is_some());
        drop((lookup_key, store, replacement, removed));
        assert!(lookup_probe.upgrade().is_none());
        assert!(stored_key_probe.upgrade().is_none());
        assert!(replacement_key_probe.upgrade().is_none());
        drop((materialization, ordered));
        assert!(ordinary_probe.upgrade().is_none());
        assert!(port_probe.upgrade().is_none());
        assert!(pid_probe.upgrade().is_none());
    }

    #[test]
    fn vm_local_reference_shells_normalize_and_follow_pinned_otp_order() {
        let domains = TestDomains::new();
        let cases: &[&[u32]] = &[
            &[0],
            &[7],
            &[7, 0],
            &[7, 11, 3],
            &[7, 1 << 16, 3],
            &[7, 1 << 17, 3],
            &[7, (1 << 16) | (1 << 17), 3],
            &[7, 11, 3, 5],
            &[1, 1 << 16, 3, 0x43, 0],
            &[(1 << 18) - 1, 11, 3, 5, 9],
        ];
        for words in cases {
            let (fragment, probe) = domains.local_ref(words);
            let current = Term::from(crate::Ref::from_internal(domains.vm.clone(), words));
            assert_root_matches_same_vm_current_term(&fragment, &current, &domains.vm);
            let (rebuilt, rebuilt_probe) = domains.local_ref(words);
            assert!(semantic_equal(&fragment, &rebuilt).unwrap().0);
            assert_eq!(
                semantic_hash(&FixedMapKeyState, &fragment).unwrap().0,
                semantic_hash(&FixedMapKeyState, &rebuilt).unwrap().0
            );
            drop((fragment, rebuilt));
            assert!(probe.upgrade().is_none());
            assert!(rebuilt_probe.upgrade().is_none());
        }

        let (short, short_probe) = domains.local_ref(&[7, 11, 3]);
        let (trailing, trailing_probe) = domains.local_ref(&[7, 11, 3, 0, 0]);
        assert!(semantic_equal(&short, &trailing).unwrap().0);
        assert_eq!(
            semantic_compare(&short, &trailing).unwrap().0,
            Ordering::Equal
        );
        assert_eq!(
            Term::from(crate::Ref::from_internal(domains.vm.clone(), &[7, 11, 3])).cmp(
                &Term::from(crate::Ref::from_internal(
                    domains.vm.clone(),
                    &[7, 11, 3, 0, 0]
                ))
            ),
            Ordering::Equal
        );

        let (low_first_high_second, first_probe) = domains.local_ref(&[1, 2]);
        let (high_first_low_second, second_probe) = domains.local_ref(&[2, 1]);
        assert_eq!(
            semantic_compare(&low_first_high_second, &high_first_low_second)
                .unwrap()
                .0,
            Ordering::Greater,
            "OTP compares normalized Ref words from the highest index down"
        );
        assert_eq!(
            Term::from(crate::Ref::from_internal(domains.vm.clone(), &[1, 2])).cmp(&Term::from(
                crate::Ref::from_internal(domains.vm.clone(), &[2, 1])
            )),
            Ordering::Greater
        );

        let (low_port, low_port_probe) = domains.local_port(13);
        let (high_port, high_port_probe) = domains.local_port(17);
        assert_eq!(
            semantic_compare(&low_port, &high_port).unwrap().0,
            Ordering::Less
        );
        assert_eq!(
            Term::from(domains.vm.mint_port(13).unwrap())
                .cmp(&Term::from(domains.vm.mint_port(17).unwrap())),
            Ordering::Less
        );

        let (low_serial_high_id, low_pid_probe) = domains.local_pid(23, 19);
        let (high_serial_low_id, high_pid_probe) = domains.local_pid(17, 29);
        assert_eq!(
            semantic_compare(&low_serial_high_id, &high_serial_low_id)
                .unwrap()
                .0,
            Ordering::Less
        );
        assert_eq!(
            Term::from(domains.vm.mint_pid(23, 19).unwrap())
                .cmp(&Term::from(domains.vm.mint_pid(17, 29).unwrap())),
            Ordering::Less
        );
        let (low_id, low_id_probe) = domains.local_pid(31, 37);
        let (high_id, high_id_probe) = domains.local_pid(41, 37);
        assert_eq!(
            semantic_compare(&low_id, &high_id).unwrap().0,
            Ordering::Less
        );
        assert_eq!(
            Term::from(domains.vm.mint_pid(31, 37).unwrap())
                .cmp(&Term::from(domains.vm.mint_pid(41, 37).unwrap())),
            Ordering::Less
        );
        drop((
            short,
            trailing,
            low_first_high_second,
            high_first_low_second,
            low_port,
            high_port,
            low_serial_high_id,
            high_serial_low_id,
            low_id,
            high_id,
        ));
        for probe in [
            short_probe,
            trailing_probe,
            first_probe,
            second_probe,
            low_port_probe,
            high_port_probe,
            low_pid_probe,
            high_pid_probe,
            low_id_probe,
            high_id_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn flat_lineage_mutations_and_hamt_transitions_are_exact() {
        let vm = VmIdentityDomain::new();
        let flat = PersistentMapStore::from_flat_pairs_last_wins(
            vm.clone(),
            vec![
                (small(3), small(30)),
                (small(1), small(10)),
                (small(2), small(20)),
            ],
        )
        .unwrap();
        assert!(matches!(
            flat.order_lineage,
            PersistentMapOrderLineage::Flat(_)
        ));
        let flat_observation = flat.observe().unwrap();
        assert_eq!(flat_observation.flat_order_lineage_stores, 1);
        assert_eq!(flat_observation.dynamic_order_lineage_stores, 0);
        assert!(flat_observation.order_lineage_capacity >= flat.len());
        assert_eq!(
            flat_observation.order_lineage_known_payload_bytes,
            u64::try_from(flat_observation.order_lineage_capacity * size_of::<usize>()).unwrap()
        );
        assert_eq!(flat_observation.order_lineage_known_allocations, 1);
        let inserted = flat
            .scope(&vm)
            .unwrap()
            .put(small(0), small(0))
            .unwrap()
            .store;
        let inserted_rows = inserted
            .scope(&vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert_eq!(
            inserted_rows
                .rows()
                .iter()
                .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
                .collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        let replaced = inserted
            .scope(&vm)
            .unwrap()
            .put(small(2), small(200))
            .unwrap()
            .store;
        let removed = replaced
            .scope(&vm)
            .unwrap()
            .remove(&small(1))
            .unwrap()
            .store;
        assert_eq!(
            removed
                .scope(&vm)
                .unwrap()
                .materialize_beam_key_order()
                .unwrap()
                .0
                .rows()
                .iter()
                .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
                .collect::<Vec<_>>(),
            [0, 2, 3]
        );

        let flat32 = PersistentMapStore::from_flat_pairs_last_wins(
            vm.clone(),
            (0..32).map(|key| (small(key), small(key))).collect(),
        )
        .unwrap();
        let hamt33 = flat32
            .scope(&vm)
            .unwrap()
            .put(small(32), small(32))
            .unwrap()
            .store;
        assert!(matches!(
            hamt33.order_lineage,
            PersistentMapOrderLineage::HamtDynamic
        ));
        let demoted32 = hamt33.scope(&vm).unwrap().remove(&small(31)).unwrap().store;
        assert!(matches!(
            demoted32.order_lineage,
            PersistentMapOrderLineage::Flat(_)
        ));
        assert_eq!(
            demoted32
                .scope(&vm)
                .unwrap()
                .materialize_beam_key_order()
                .unwrap()
                .0
                .rows()
                .iter()
                .map(|(key, _)| key.as_inline().unwrap().as_small().unwrap())
                .collect::<Vec<_>>(),
            (0..31).chain(core::iter::once(32)).collect::<Vec<_>>()
        );

        let flat33 = PersistentMapStore::from_flat_pairs_last_wins(
            vm.clone(),
            (0..33).map(|key| (small(key), small(key))).collect(),
        )
        .unwrap();
        assert!(matches!(
            flat33.order_lineage,
            PersistentMapOrderLineage::HamtDynamic
        ));
        let hamt1 =
            PersistentMapStore::from_hamt_pairs_last_wins(vm, vec![(small(1), small(1))]).unwrap();
        assert!(matches!(
            hamt1.order_lineage,
            PersistentMapOrderLineage::HamtDynamic
        ));
        let hamt_observation = hamt1.observe().unwrap();
        assert_eq!(hamt_observation.flat_order_lineage_stores, 0);
        assert_eq!(hamt_observation.dynamic_order_lineage_stores, 1);
        assert_eq!(hamt_observation.order_lineage_capacity, 0);
        assert_eq!(hamt_observation.order_lineage_known_payload_bytes, 0);
        assert_eq!(hamt_observation.order_lineage_known_allocations, 0);
    }

    #[test]
    fn vm_local_identity_store_is_stable_across_distribution_activation() {
        let domains = TestDomains::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(domains.vm.clone());
        let (key, key_probe) = domains.local_ref(&[31, 17, 9]);
        let (port, port_probe) = domains.local_port(41);
        let (pid, pid_probe) = domains.local_pid(43, 47);
        let before_hash = semantic_hash(&FixedMapKeyState, &key).unwrap().0;
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(pid, small(3)), (port, small(2)), (key, small(1))],
        )
        .unwrap();
        let before = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;

        let token = domains.vm.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::select(
            NodeName::parse("persistent-identity@activation.test").unwrap(),
            23,
        );
        domains
            .vm
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        let (query, query_probe) = domains.local_ref(&[31, 17, 9]);
        let query_term = Term::from(domains.vm.mint_ref_words(&[31, 17, 9]).unwrap());
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &query).unwrap().0,
            before_hash
        );
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        let after = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        for (left, right) in before.rows().iter().zip(after.rows()) {
            assert!(semantic_equal(&left.0, &right.0).unwrap().0);
            assert!(semantic_equal(&left.1, &right.1).unwrap().0);
        }
        let (peer_ref, peer_ref_probe) = domains.local_ref(&[31, 17, 9]);
        let (peer_port, peer_port_probe) = domains.local_port(41);
        let (peer_pid, peer_pid_probe) = domains.local_pid(43, 47);
        let peer = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![
                (peer_ref, small(1)),
                (peer_port, small(2)),
                (peer_pid, small(3)),
            ],
        )
        .unwrap();
        assert_eq!(
            store
                .scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&peer)
                .unwrap()
                .0,
            Ordering::Equal
        );

        drop(runtime_owner);
        assert_root_matches_same_vm_current_term(&query, &query_term, &domains.vm);
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            1,
        );
        let terminal = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        for (left, right) in after.rows().iter().zip(terminal.rows()) {
            assert!(semantic_equal(&left.0, &right.0).unwrap().0);
            assert!(semantic_equal(&left.1, &right.1).unwrap().0);
        }
        assert_eq!(
            store
                .scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&peer)
                .unwrap()
                .0,
            Ordering::Equal
        );
        drop((
            query, query_term, before, after, terminal, store, peer, token,
        ));
        for probe in [
            key_probe,
            port_probe,
            pid_probe,
            query_probe,
            peer_ref_probe,
            peer_port_probe,
            peer_pid_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn ordinary_external_identity_manifest_join_matches_store_and_current_term() {
        let domains = TestDomains::new();
        let node = Atom::known("peer@fragment-external.test");
        let creation = 7;
        let lease = ExternalNodeLease::acquire_atom(node.clone(), creation);
        let external_ref = Ref::external_with_lease(
            erly_symbols::Ref::new(node.clone(), creation, &[17, 19, 23]).unwrap(),
            lease.clone(),
        );
        let external_port = Port::external_with_lease(
            erly_symbols::Port::new(node.clone(), 29, creation),
            lease.clone(),
        );
        let external_pid = Pid::external_with_lease(
            erly_symbols::Pid::new(node, 31, 37, creation),
            lease.clone(),
        );

        let (left_ref, left_ref_probe) = domains.external_ref(external_ref.clone());
        let (right_ref, right_ref_probe) = domains.external_ref(external_ref.clone());
        let (port, port_probe) = domains.external_port(external_port.clone());
        let (pid, pid_probe) = domains.external_pid(external_pid.clone());
        assert!(semantic_equal(&left_ref, &right_ref).unwrap().0);
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &left_ref).unwrap().0,
            semantic_hash(&FixedMapKeyState, &right_ref).unwrap().0
        );
        assert_eq!(
            semantic_compare(&left_ref, &port).unwrap().0,
            Term::from(external_ref.clone()).cmp(&Term::from(external_port.clone()))
        );
        assert_eq!(
            semantic_compare(&port, &pid).unwrap().0,
            Term::from(external_port.clone()).cmp(&Term::from(external_pid.clone()))
        );

        let compare_fragment_to_term =
            |left: &PersistentRoot, right: &PersistentRoot, left_term: Term, right_term: Term| {
                assert_eq!(
                    semantic_compare(left, right).unwrap().0,
                    left_term.cmp(&right_term)
                );
            };
        let node_early = Atom::known("aaaa@identity-order.test");
        let node_late = Atom::known("zzzz@identity-order.test");
        let ref_early =
            Ref::external(erly_symbols::Ref::new(node_early.clone(), 3, &[999, 7]).unwrap());
        let ref_late = Ref::external(erly_symbols::Ref::new(node_late.clone(), 1, &[1]).unwrap());
        let ref_early_root = domains.external_ref(ref_early.clone()).0;
        let ref_late_root = domains.external_ref(ref_late.clone()).0;
        compare_fragment_to_term(
            &ref_early_root,
            &ref_late_root,
            Term::from(ref_early),
            Term::from(ref_late),
        );

        let port_early = Port::external(erly_symbols::Port::new(node_early.clone(), 999, 3));
        let port_late = Port::external(erly_symbols::Port::new(node_late.clone(), 1, 1));
        let port_early_root = domains.external_port(port_early.clone()).0;
        let port_late_root = domains.external_port(port_late.clone()).0;
        compare_fragment_to_term(
            &port_early_root,
            &port_late_root,
            Term::from(port_early),
            Term::from(port_late),
        );

        let pid_early = Pid::external(erly_symbols::Pid::new(node_early.clone(), 999, 9, 3));
        let pid_late = Pid::external(erly_symbols::Pid::new(node_late.clone(), 1, 7, 1));
        let pid_early_root = domains.external_pid(pid_early.clone()).0;
        let pid_late_root = domains.external_pid(pid_late.clone()).0;
        compare_fragment_to_term(
            &pid_early_root,
            &pid_late_root,
            Term::from(pid_early),
            Term::from(pid_late),
        );

        let same_numeric_early =
            Ref::external(erly_symbols::Ref::new(node_early, 3, &[41, 43, 47]).unwrap());
        let same_numeric_late =
            Ref::external(erly_symbols::Ref::new(node_late, 1, &[41, 43, 47]).unwrap());
        let same_numeric_early_root = domains.external_ref(same_numeric_early.clone()).0;
        let same_numeric_late_root = domains.external_ref(same_numeric_late.clone()).0;
        assert_eq!(
            semantic_hash(&FixedMapKeyState, &same_numeric_early_root)
                .unwrap()
                .0,
            semantic_hash(&FixedMapKeyState, &same_numeric_late_root)
                .unwrap()
                .0
        );
        let current_hash = |term: &Term| {
            let mut hasher = MapKeyHasher64::new();
            term.hash(&mut hasher);
            hasher.finish()
        };
        assert_eq!(
            current_hash(&Term::from(same_numeric_early)),
            current_hash(&Term::from(same_numeric_late))
        );

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(left_ref, port)],
        )
        .unwrap();
        let found = store
            .scope(&domains.vm)
            .unwrap()
            .get(&right_ref)
            .unwrap()
            .0
            .unwrap();
        assert!(
            semantic_equal(found.value(), &domains.external_port(external_port).0)
                .unwrap()
                .0
        );
        drop(found);
        drop((
            store,
            right_ref,
            pid,
            ref_early_root,
            ref_late_root,
            port_early_root,
            port_late_root,
            pid_early_root,
            pid_late_root,
            same_numeric_early_root,
            same_numeric_late_root,
        ));
        assert!(left_ref_probe.upgrade().is_none());
        assert!(right_ref_probe.upgrade().is_none());
        assert!(port_probe.upgrade().is_none());
        assert!(pid_probe.upgrade().is_none());
        drop(lease);
    }

    #[test]
    fn retained_flat_and_dynamic_hamt_identity_order_survive_vm_rebinding() {
        let domains = TestDomains::new();
        let local_term = Term::from(domains.vm.mint_ref_words(&[101, 103, 107]).unwrap());
        let peer_atom = Atom::known("peer@lineage.test");
        let peer_creation = 11;
        let peer_lease = ExternalNodeLease::acquire_atom(peer_atom.clone(), peer_creation);
        let peer_identity = Ref::external_with_lease(
            erly_symbols::Ref::new(peer_atom, peer_creation, &[101, 103, 107]).unwrap(),
            peer_lease.clone(),
        );
        let peer_term = Term::from(peer_identity.clone());
        assert_eq!(local_term.cmp(&peer_term), Ordering::Less);

        let flat_local = domains.local_ref(&[101, 103, 107]).0;
        let flat_peer = domains.external_ref(peer_identity.clone()).0;
        let flat_peer_storage = flat_peer.fragment_storage_identity().unwrap();
        let flat = PersistentMapStore::from_flat_pairs_last_wins(
            domains.vm.clone(),
            vec![(flat_local, small(1)), (flat_peer, small(2))],
        )
        .unwrap();
        let hamt_local = domains.local_ref(&[101, 103, 107]).0;
        let hamt_peer = domains.external_ref(peer_identity.clone()).0;
        let hamt = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(hamt_local, small(1)), (hamt_peer, small(2))],
        )
        .unwrap();
        let (local, _) = domains.local_ref(&[101, 103, 107]);
        let (peer, _) = domains.external_ref(peer_identity.clone());
        let flat_nested = flat.clone().into_nested_root(&domains.vm).unwrap();
        let hamt_nested = hamt.clone().into_nested_root(&domains.vm).unwrap();
        let hash_nested = |root: &PersistentRoot| {
            PersistentSemanticWorkspace::default()
                .hash_root(&FixedMapKeyState, root)
                .unwrap()
        };
        let flat_nested_hash = hash_nested(&flat_nested);
        let hamt_nested_hash = hash_nested(&hamt_nested);
        assert_eq!(flat_nested_hash, hamt_nested_hash);
        let outer = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(hamt_nested.clone(), flat_nested.clone())],
        )
        .unwrap();

        let token = domains.vm.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::select(NodeName::parse("zzzz@lineage.test").unwrap(), 13);
        domains
            .vm
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        assert_eq!(local_term.cmp(&peer_term), Ordering::Greater);

        let flat_rows = flat
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert!(semantic_equal(&flat_rows.rows()[0].0, &local).unwrap().0);
        assert!(semantic_equal(&flat_rows.rows()[1].0, &peer).unwrap().0);
        let hamt_rows = hamt
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert!(semantic_equal(&hamt_rows.rows()[0].0, &peer).unwrap().0);
        assert!(semantic_equal(&hamt_rows.rows()[1].0, &local).unwrap().0);
        assert_eq!(hash_nested(&hamt_nested), hamt_nested_hash);
        let outer_value = outer
            .scope(&domains.vm)
            .unwrap()
            .get(&hamt_nested)
            .unwrap()
            .0
            .unwrap();
        assert_eq!(
            PersistentSemanticWorkspace::default()
                .compare_roots(outer_value.value(), &flat_nested)
                .unwrap(),
            Ordering::Equal
        );
        drop(outer_value);

        let middle_atom = Atom::known("qqqq@lineage.test");
        let middle_lease = ExternalNodeLease::acquire_atom(middle_atom.clone(), 17);
        let middle_identity = Ref::external_with_lease(
            erly_symbols::Ref::new(middle_atom, 17, &[109]).unwrap(),
            middle_lease.clone(),
        );
        let inserted_middle = domains.external_ref(middle_identity.clone()).0;
        let (middle, _) = domains.external_ref(middle_identity);
        let inserted = flat
            .scope(&domains.vm)
            .unwrap()
            .put(inserted_middle, small(3))
            .unwrap()
            .store;
        let inserted_rows = inserted
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert!(
            semantic_equal(&inserted_rows.rows()[0].0, &middle)
                .unwrap()
                .0
        );
        assert!(
            semantic_equal(&inserted_rows.rows()[1].0, &local)
                .unwrap()
                .0
        );
        assert!(semantic_equal(&inserted_rows.rows()[2].0, &peer).unwrap().0);

        let (replacement, replacement_probe) = domains.external_ref(peer_identity.clone());
        let replacement_storage = replacement.fragment_storage_identity().unwrap();
        let mut replaced = flat
            .scope(&domains.vm)
            .unwrap()
            .put(replacement, small(4))
            .unwrap();
        assert_eq!(
            replaced
                .unused_key
                .as_ref()
                .unwrap()
                .fragment_storage_identity(),
            Some(replacement_storage)
        );
        let retained = replaced
            .store
            .scope(&domains.vm)
            .unwrap()
            .get(&peer)
            .unwrap()
            .0
            .unwrap();
        assert_eq!(
            retained.key().fragment_storage_identity(),
            Some(flat_peer_storage)
        );
        drop(retained);
        drop(replaced.unused_key.take());
        assert!(replacement_probe.upgrade().is_none());

        let removed = flat
            .scope(&domains.vm)
            .unwrap()
            .remove(&peer)
            .unwrap()
            .store;
        let removed_rows = removed
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert_eq!(removed_rows.rows().len(), 1);
        assert!(semantic_equal(&removed_rows.rows()[0].0, &local).unwrap().0);

        let fresh_local = domains.local_ref(&[101, 103, 107]).0;
        let fresh_peer = domains.external_ref(peer_identity.clone()).0;
        let fresh = PersistentMapStore::from_flat_pairs_last_wins(
            domains.vm.clone(),
            vec![(fresh_local, small(1)), (fresh_peer, small(2))],
        )
        .unwrap();
        assert_ne!(
            flat.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&fresh)
                .unwrap()
                .0,
            Ordering::Equal
        );
        let fresh_nested = fresh.into_nested_root(&domains.vm).unwrap();
        assert_eq!(hash_nested(&fresh_nested), flat_nested_hash);

        domains.vm.finish_distribution_stop(token).unwrap();
        assert_eq!(local_term.cmp(&peer_term), Ordering::Less);
        assert_eq!(hash_nested(&hamt_nested), hamt_nested_hash);
        assert!(
            outer
                .scope(&domains.vm)
                .unwrap()
                .get(&hamt_nested)
                .unwrap()
                .0
                .is_some()
        );

        let second_token = domains.vm.begin_distribution_incarnation().unwrap();
        let mut second_reservation =
            NodeIdentityReservation::select(NodeName::parse("zzzy@lineage.test").unwrap(), 19);
        domains
            .vm
            .activate_distribution(&second_token, &mut second_reservation)
            .unwrap();
        assert_eq!(local_term.cmp(&peer_term), Ordering::Greater);
        assert!(
            outer
                .scope(&domains.vm)
                .unwrap()
                .get(&hamt_nested)
                .unwrap()
                .0
                .is_some()
        );
        domains.vm.finish_distribution_stop(second_token).unwrap();

        drop((
            inserted_rows,
            removed_rows,
            flat_rows,
            hamt_rows,
            inserted,
            removed,
            replaced,
            outer,
            flat_nested,
            hamt_nested,
            fresh_nested,
            flat,
            hamt,
            local,
            peer,
            middle,
            local_term,
            peer_term,
        ));
        drop((peer_identity, peer_lease, middle_lease));
    }

    #[test]
    fn vm_local_identity_foreign_fault_collision_and_retirement_are_exact() {
        let domains = TestDomains::new();
        let foreign = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (foreign_key, foreign_probe) = foreign.local_pid(1, 2);
        arm_semantic_reserve_fault(0);
        let error = empty
            .scope(&domains.vm)
            .unwrap()
            .get(&foreign_key)
            .err()
            .unwrap();
        assert_eq!(error, PersistentMapRejection::ForeignRoot);
        assert_eq!(clear_semantic_reserve_fault(), (true, 0));
        drop(foreign_key);
        assert!(foreign_probe.upgrade().is_none());

        let foreign_term = Term::from(foreign.vm.mint_pid(1, 2).unwrap());
        let foreign_source = SameVmCurrentTermSemanticSource::new(&foreign_term, &domains.vm);
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &foreign_source).unwrap_err(),
            PersistentMapRejection::InvalidFragmentProjection
        );
        let external_pid = crate::Pid::external(domains.vm.mint_pid(1, 2).unwrap().to_erly());
        let external_term = Term::from(external_pid);
        let external_source = SameVmCurrentTermSemanticSource::new(&external_term, &domains.vm);
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &external_source).unwrap_err(),
            PersistentMapRejection::InvalidFragmentProjection
        );

        let (bulk_key, bulk_key_probe) = domains.tuple_with_local_ref(&[2, 3, 5]);
        let (bulk_value, bulk_value_probe) = domains.cons_with_local_port(7);
        let pairs = vec![(bulk_key, bulk_value)];
        let source_ptr = pairs.as_ptr();
        let source_capacity = pairs.capacity();
        arm_semantic_reserve_fault(0);
        let error = PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs)
            .err()
            .unwrap();
        let (cause, pairs) = error.into_parts();
        assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
        assert_eq!(pairs.as_ptr(), source_ptr);
        assert_eq!(pairs.capacity(), source_capacity);
        assert!(bulk_key_probe.upgrade().is_some());
        assert!(bulk_value_probe.upgrade().is_some());
        assert_eq!(clear_semantic_reserve_fault(), (false, 1));
        drop(pairs);
        assert!(bulk_key_probe.upgrade().is_none());
        assert!(bulk_value_probe.upgrade().is_none());

        let (fault_key, fault_key_probe) = domains.tuple_with_local_ref(&[3, 5, 7]);
        let (fault_value, fault_value_probe) = domains.native_record_with_local_pid(11, 13);
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let error = empty
            .scope(&domains.vm)
            .unwrap()
            .put(fault_key, fault_value)
            .err()
            .unwrap();
        assert_eq!(
            error.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, fault_key, fault_value) = error.into_parts();
        assert!(fault_key_probe.upgrade().is_some());
        assert!(fault_value_probe.upgrade().is_some());
        drop((fault_key, fault_value));
        assert!(fault_key_probe.upgrade().is_none());
        assert!(fault_value_probe.upgrade().is_none());
        assert!(empty.is_empty());

        let (ref_key, ref_probe) = domains.local_ref(&[1, 2, 3]);
        let (port_key, port_probe) = domains.local_port(4);
        let (pid_key, pid_probe) = domains.local_pid(5, 6);
        let rows = vec![
            PreplannedRow::new(MapKeyHash64::from_raw(29), ref_key, small(10)),
            PreplannedRow::new(MapKeyHash64::from_raw(29), port_key, small(20)),
            PreplannedRow::new(MapKeyHash64::from_raw(29), pid_key, small(30)),
        ];
        let mut workspace = PersistentSemanticWorkspace::default();
        let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
            Ok(map) => map,
            Err(_) => panic!("forced identity collision store must build"),
        };
        let collision_store = PersistentMapStore {
            vm: domains.vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        };
        assert_eq!(
            collision_store.observe().unwrap().maximum_collision_width,
            3
        );
        let materialization = collision_store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap()
            .0;
        assert_eq!(
            materialization
                .rows()
                .iter()
                .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
                .collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
        drop((materialization, collision_store));
        for probe in [ref_probe, port_probe, pid_probe] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_local_identity_miri_fault_and_retirement_matrix() {
        let domains = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (fault_key, fault_key_probe) = domains.tuple_with_local_ref(&[89, 97]);
        let (fault_value, fault_value_probe) = domains.native_record_with_local_pid(101, 103);
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let fault = empty
            .scope(&domains.vm)
            .unwrap()
            .put(fault_key, fault_value)
            .err()
            .unwrap();
        assert_eq!(
            fault.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, fault_key, fault_value) = fault.into_parts();
        assert!(empty.is_empty());
        assert!(fault_key_probe.upgrade().is_some());
        assert!(fault_value_probe.upgrade().is_some());
        drop((fault_key, fault_value));
        assert!(fault_key_probe.upgrade().is_none());
        assert!(fault_value_probe.upgrade().is_none());

        let (key, key_probe) = domains.native_record_with_local_pid(101, 103);
        let (value, value_probe) = domains.cons_with_local_port(107);
        let store =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, value)])
                .unwrap();
        let (query, query_probe) = domains.native_record_with_local_pid(101, 103);
        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .is_some()
        );
        let removed = store.scope(&domains.vm).unwrap().remove(&query).unwrap();
        assert!(removed.report.removed);
        assert!(removed.store.is_empty());
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop((query, removed, store));
        assert!(query_probe.upgrade().is_none());
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn shared_semantic_kernel_budget_is_typed_lexical_and_reentrant() {
        let source = IndependentSemanticSource::dag_tuple(true);
        for error in [
            semantic_kernel::semantic_equal_with_limit(
                &source,
                &source,
                SemanticEquality::Exact,
                0,
            )
            .unwrap_err(),
            exact_semantic_hash_with_limit(&FixedMapKeyState, &source, 0).unwrap_err(),
        ] {
            let PersistentMapRejection::SemanticWorkspaceLimit {
                required_known_payload_bytes,
                configured_known_payload_bytes,
                ..
            } = error
            else {
                panic!("tiny semantic scratch cap must return its typed limit")
            };
            assert!(required_known_payload_bytes > 0);
            assert_eq!(configured_known_payload_bytes, 0);
        }

        let outer = PreparedSemanticOperation::with_limit((), 4 * 1024);
        let mut outer_scratch = SemanticHashScratch::<usize>::new(outer.budget.scratch());
        outer_scratch.reserve_tasks(1, true).unwrap();

        let inner = PreparedSemanticOperation::with_limit((), 4 * 1024);
        let mut inner_scratch = SemanticHashScratch::<usize>::new(inner.budget.scratch());
        inner_scratch.reserve_tasks(1, true).unwrap();
        drop(inner_scratch);
        assert_eq!(inner.budget.live_known_payload_bytes.get(), 0);
        assert!(inner.budget.peak_known_payload_bytes.get() > 0);

        drop(outer_scratch);
        assert_eq!(outer.budget.live_known_payload_bytes.get(), 0);
        assert!(outer.budget.peak_known_payload_bytes.get() > 0);

        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, AtomicOrdering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        drop(PreparedSemanticOperation::with_limit(
            DropProbe(Arc::clone(&drops)),
            0,
        ));
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 1);

        assert!(
            semantic_equal_with(&source, &source, SemanticEquality::Exact)
                .unwrap()
                .0
        );
        exact_semantic_hash(&FixedMapKeyState, &source).unwrap();
    }

    #[test]
    fn store_semantic_operation_budget_covers_preparation_planners_and_retry() {
        fn assert_limit(error: PersistentMapRejection, configured: usize) {
            let PersistentMapRejection::SemanticWorkspaceLimit {
                required_known_payload_bytes,
                configured_known_payload_bytes,
                ..
            } = error
            else {
                panic!("Store semantic operation must return its typed workspace limit")
            };
            assert!(required_known_payload_bytes > configured);
            assert_eq!(configured_known_payload_bytes, configured);
        }

        let domains = TestDomains::new();
        let pairs = (0_i64..64)
            .map(|value| (value, value * 3))
            .collect::<Vec<_>>();
        let (left_fragment, left_probe) = domains.hamt_map_of_small_pairs(&pairs);
        let (right_fragment, right_probe) = domains.hamt_map_of_small_pairs(&pairs);
        let mut workspace = PersistentSemanticWorkspace::default();

        assert_limit(
            workspace
                .hash_root_with_operation_limit(&FixedMapKeyState, &left_fragment, 1024)
                .unwrap_err(),
            1024,
        );
        let left_hash = workspace
            .hash_root_with_operation_limit(
                &FixedMapKeyState,
                &left_fragment,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        let right_hash = workspace
            .hash_root_with_operation_limit(
                &FixedMapKeyState,
                &right_fragment,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        assert_eq!(left_hash, right_hash);
        assert_limit(
            workspace
                .exact_equal_with_operation_limit(&left_fragment, &right_fragment, 1024)
                .unwrap_err(),
            1024,
        );
        assert!(
            workspace
                .exact_equal_with_operation_limit(
                    &left_fragment,
                    &right_fragment,
                    MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                )
                .unwrap()
        );

        let outer = PreparedSemanticOperation::with_limit((), 4096);
        let mut outer_scratch = SemanticHashScratch::<usize>::new(outer.budget.scratch());
        outer_scratch.reserve_tasks(1, true).unwrap();
        let outer_live = outer.budget.live_known_payload_bytes.get();
        workspace
            .hash_root_with_operation_limit(
                &FixedMapKeyState,
                &left_fragment,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        assert_eq!(outer.budget.live_known_payload_bytes.get(), outer_live);
        drop(outer_scratch);
        assert_eq!(outer.budget.live_known_payload_bytes.get(), 0);

        let left_nested = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .into_nested_root(&domains.vm)
            .unwrap();
        let right_nested = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .into_nested_root(&domains.vm)
            .unwrap();
        assert_limit(
            workspace
                .hash_root_with_operation_limit(&FixedMapKeyState, &left_nested, 0)
                .unwrap_err(),
            0,
        );
        assert!(
            workspace
                .exact_equal_with_operation_limit(
                    &left_nested,
                    &right_nested,
                    MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                )
                .unwrap()
        );

        assert!(left_probe.upgrade().is_some());
        assert!(right_probe.upgrade().is_some());
        drop((left_fragment, right_fragment));
        assert!(left_probe.upgrade().is_none());
        assert!(right_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_semantic_forest_reuses_one_preparation_and_kernel_budget() {
        let domains = TestDomains::new();
        let (fragment_key, fragment_probe) = domains.flat_map_of_small_pairs(&[(1, 10), (2, 20)]);
        let nested = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(3), small(30))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(fragment_key, nested)],
            )
            .unwrap(),
        );
        let operation = PreparedSemanticOperation::try_prepare(|budget| {
            PersistentSemanticForest::from_stores(
                vec![Arc::clone(&store), Arc::clone(&store)],
                budget,
            )
        })
        .unwrap();
        let prepared_live = operation.budget.live_known_payload_bytes.get();
        assert!(prepared_live > 0);

        let first = operation.prepared.root(0).unwrap();
        let second = operation.prepared.root(1).unwrap();
        let first_hash =
            exact_semantic_hash_using_budget(&FixedMapKeyState, &first, &operation.budget)
                .unwrap()
                .0;
        let second_hash =
            exact_semantic_hash_using_budget(&FixedMapKeyState, &second, &operation.budget)
                .unwrap()
                .0;
        assert_eq!(first_hash, second_hash);
        assert!(
            semantic_kernel::semantic_equal_using_budget(
                &first,
                &second,
                SemanticEquality::Exact,
                &operation.budget,
            )
            .unwrap()
            .0
        );
        assert_eq!(
            operation.budget.live_known_payload_bytes.get(),
            prepared_live
        );
        assert!(operation.budget.peak_known_payload_bytes.get() >= prepared_live);
        assert!(fragment_probe.upgrade().is_some());
        drop(operation);
        drop(store);
        assert!(fragment_probe.upgrade().is_none());
    }

    #[test]
    fn live_semantic_store_root_box_overcapacity_fault_is_typed_and_retryable() {
        fn overcapacity_roots() -> Vec<PersistentRoot> {
            let mut roots = Vec::with_capacity(4);
            roots.push(small(1));
            roots
        }

        arm_semantic_reserve_fault(0);
        let failure = PreparedSemanticOperation::try_prepare(|budget| {
            finish_semantic_exact_box(
                overcapacity_roots(),
                "live semantic Store roots box",
                Some(budget),
            )
        })
        .err()
        .expect("the armed exact root box reserve must reject");
        assert_eq!(
            failure,
            PersistentMapRejection::Storage {
                stage: "live semantic Store roots box",
            }
        );
        assert!(!clear_semantic_reserve_fault().0);

        let retry = PreparedSemanticOperation::try_prepare(|budget| {
            finish_semantic_exact_box(
                overcapacity_roots(),
                "live semantic Store roots box",
                Some(budget),
            )
        })
        .unwrap();
        assert_eq!(retry.prepared.len(), 1);
    }

    /// Pinned OTP 29.0.5 uses raw float bits for exact equality and its private
    /// HAMT hash. `erts_internal:cmp_term/2` orders `-0.0` before `+0.0`, and
    /// a map retains both keys. Every integer sorts before every float in that
    /// exact order, while a numerically equal integer and float remain separate
    /// map keys. Independently rebuilt bignums collapse to one key.
    #[test]
    fn fragment_numeric_admission_matches_pinned_otp_29_0_5_map_vector() {
        let domains = TestDomains::new();
        let routing = FixedMapKeyState;
        for value in [
            NumBigInt::from(1_u8) << 100_u32,
            -((NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(1_u8)),
        ] {
            let current = Term::bigint(value.clone());
            let current_source = CurrentTermSemanticSource { root: &current };
            let independent = IndependentSemanticSource {
                nodes: vec![IndependentNode::BigInt(value.clone())],
                root: 0,
            };
            let rebuilt = IndependentSemanticSource {
                nodes: vec![IndependentNode::BigInt(
                    value.to_string().parse().expect("canonical decimal bignum"),
                )],
                root: 0,
            };
            let (fragment, _) = domains.boxed_bigint(&value);
            let fragment_source = PersistentRootSemanticSource::new(&fragment).unwrap();
            assert!(
                exact_semantic_equal(&current_source, &independent)
                    .unwrap()
                    .0
            );
            assert!(
                exact_semantic_equal(&fragment_source, &independent)
                    .unwrap()
                    .0
            );
            assert!(exact_semantic_equal(&independent, &rebuilt).unwrap().0);
            assert_eq!(
                exact_semantic_hash(&routing, &current_source).unwrap().0,
                exact_semantic_hash(&routing, &independent).unwrap().0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &fragment_source).unwrap().0,
                exact_semantic_hash(&routing, &independent).unwrap().0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &independent).unwrap().0,
                exact_semantic_hash(&routing, &rebuilt).unwrap().0
            );
        }

        for value in [-0.0, 0.0, f64::MIN_POSITIVE, -19.5] {
            let current = Term::float(value);
            let current_source = CurrentTermSemanticSource { root: &current };
            let independent = IndependentSemanticSource {
                nodes: vec![IndependentNode::Float(value)],
                root: 0,
            };
            let (fragment, _) = domains.boxed_float(value);
            let fragment_source = PersistentRootSemanticSource::new(&fragment).unwrap();
            assert!(
                exact_semantic_equal(&current_source, &independent)
                    .unwrap()
                    .0
            );
            assert!(
                exact_semantic_equal(&fragment_source, &independent)
                    .unwrap()
                    .0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &current_source).unwrap().0,
                exact_semantic_hash(&routing, &independent).unwrap().0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &fragment_source).unwrap().0,
                exact_semantic_hash(&routing, &independent).unwrap().0
            );
        }

        let negative_zero = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float(-0.0)],
            root: 0,
        };
        let positive_zero = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float(0.0)],
            root: 0,
        };
        assert!(
            !exact_semantic_equal(&negative_zero, &positive_zero)
                .unwrap()
                .0
        );
        assert_ne!(
            exact_semantic_hash(&routing, &negative_zero).unwrap().0,
            exact_semantic_hash(&routing, &positive_zero).unwrap().0
        );

        let integer = IndependentSemanticSource {
            nodes: vec![IndependentNode::Small(1)],
            root: 0,
        };
        let float = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float(1.0)],
            root: 0,
        };
        assert!(!exact_semantic_equal(&integer, &float).unwrap().0);
        assert!(
            semantic_equal_with(&integer, &float, SemanticEquality::Equivalent)
                .unwrap()
                .0
        );
        let beyond_lossless = IndependentSemanticSource {
            nodes: vec![IndependentNode::BigInt(
                (NumBigInt::from(1_u8) << 61_u32) + NumBigInt::from(1_u8),
            )],
            root: 0,
        };
        let rounded_float = IndependentSemanticSource {
            nodes: vec![IndependentNode::Float((1_u64 << 61) as f64)],
            root: 0,
        };
        assert!(
            !semantic_equal_with(
                &beyond_lossless,
                &rounded_float,
                SemanticEquality::Equivalent,
            )
            .unwrap()
            .0
        );
        assert!(
            semantic_equal_with(&negative_zero, &positive_zero, SemanticEquality::Equivalent,)
                .unwrap()
                .0
        );

        let big = NumBigInt::from(1_u8) << 100_u32;
        let current = Term::tuple(vec![Term::bigint(big.clone()), Term::float(-0.0)]);
        let current_source = CurrentTermSemanticSource { root: &current };
        let independent = IndependentSemanticSource {
            nodes: vec![
                IndependentNode::BigInt(big.clone()),
                IndependentNode::Float(-0.0),
                IndependentNode::Tuple(vec![0, 1]),
            ],
            root: 2,
        };
        assert!(
            exact_semantic_equal(&current_source, &independent)
                .unwrap()
                .0
        );
        assert_eq!(
            exact_semantic_hash(&routing, &current_source).unwrap().0,
            exact_semantic_hash(&routing, &independent).unwrap().0
        );

        let rebuilt_big: NumBigInt = big.to_string().parse().expect("canonical decimal bignum");
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![
                (domains.boxed_float(-0.0).0, small(10)),
                (domains.boxed_float(0.0).0, small(20)),
                (small(1), small(30)),
                (domains.boxed_float(1.0).0, small(40)),
                (domains.boxed_bigint(&big).0, small(50)),
                (domains.boxed_bigint(&rebuilt_big).0, small(60)),
            ],
        )
        .unwrap();
        assert_eq!(store.len(), 5);
        for (query, expected) in [
            (domains.boxed_float(-0.0).0, 10),
            (domains.boxed_float(0.0).0, 20),
            (small(1), 30),
            (domains.boxed_float(1.0).0, 40),
            (domains.boxed_bigint(&rebuilt_big).0, 60),
        ] {
            let found = store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .unwrap();
            assert_small(found.value(), expected);
        }
    }

    #[test]
    fn nested_fragment_numerics_ignore_source_topology() {
        let domains = TestDomains::new();
        let integer = -((NumBigInt::from(1_u8) << 130_u32) + NumBigInt::from(17_u8));
        let (shared, _) = domains.numeric_dag_tuple(&integer, -0.0, true);
        let (duplicated, _) = domains.numeric_dag_tuple(&integer, -0.0, false);
        let routing = FixedMapKeyState;
        assert!(semantic_equal(&shared, &duplicated).unwrap().0);
        assert_eq!(
            semantic_hash(&routing, &shared).unwrap().0,
            semantic_hash(&routing, &duplicated).unwrap().0
        );

        let current = Term::tuple(vec![
            Term::bigint(integer.clone()),
            Term::bigint(integer),
            Term::float(-0.0),
        ]);
        let current_source = CurrentTermSemanticSource { root: &current };
        for fragment in [&shared, &duplicated] {
            let fragment_source = PersistentRootSemanticSource::new(fragment).unwrap();
            assert!(
                exact_semantic_equal(&fragment_source, &current_source)
                    .unwrap()
                    .0
            );
            assert_eq!(
                exact_semantic_hash(&routing, &fragment_source).unwrap().0,
                exact_semantic_hash(&routing, &current_source).unwrap().0
            );
        }

        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(shared, small(9))
            .unwrap()
            .store;
        let found = store
            .scope(&domains.vm)
            .unwrap()
            .get(&duplicated)
            .unwrap()
            .0
            .unwrap();
        assert_small(found.value(), 9);
    }

    /// OTP 29.0.5 strips high zero magnitude bytes before constructing a
    /// bignum and rejects nonfinite `NEW_FLOAT_EXT` values. The semantic source
    /// contract fails the analogous invalid projections before either shared
    /// equality or routing can observe them.
    #[test]
    fn boxed_numeric_semantic_boundary_rejects_malformed_sources() {
        let requires_box = 1_i64 << 60;
        let malformed_small = IndependentSemanticSource {
            nodes: vec![IndependentNode::Small(requires_box)],
            root: 0,
        };
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &malformed_small)
                .err()
                .unwrap(),
            PersistentMapRejection::NonCanonicalSmallInteger
        );
        let canonical_bigint = IndependentSemanticSource {
            nodes: vec![IndependentNode::BigInt(NumBigInt::from(requires_box))],
            root: 0,
        };
        assert_eq!(
            exact_semantic_equal(&malformed_small, &canonical_bigint)
                .err()
                .unwrap(),
            PersistentMapRejection::NonCanonicalSmallInteger
        );

        let malformed_bigint = IndependentSemanticSource {
            nodes: vec![IndependentNode::BigInt(NumBigInt::from(7_i64))],
            root: 0,
        };
        assert_eq!(
            exact_semantic_hash(&FixedMapKeyState, &malformed_bigint)
                .err()
                .unwrap(),
            PersistentMapRejection::NonCanonicalBoxedInteger
        );
        let canonical_small = IndependentSemanticSource {
            nodes: vec![IndependentNode::Small(7)],
            root: 0,
        };
        assert_eq!(
            exact_semantic_equal(&canonical_small, &malformed_bigint)
                .err()
                .unwrap(),
            PersistentMapRejection::NonCanonicalBoxedInteger
        );

        for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let independent = IndependentSemanticSource {
                nodes: vec![IndependentNode::Float(value)],
                root: 0,
            };
            assert_eq!(
                exact_semantic_hash(&FixedMapKeyState, &independent)
                    .err()
                    .unwrap(),
                PersistentMapRejection::NonFiniteFloat
            );
            let current = Term::float(value);
            assert_eq!(
                exact_semantic_hash(
                    &FixedMapKeyState,
                    &CurrentTermSemanticSource { root: &current },
                )
                .err()
                .unwrap(),
                PersistentMapRejection::NonFiniteFloat
            );
        }
    }

    #[test]
    fn canonical_atom_names_bridge_inline_and_fragment_fields() {
        let domains = TestDomains::new();
        let name = Atom::known("persistent_map_atom");
        let (fragment, _) = domains.atom_tuple(&name);
        let (other_fragment, _) = domains.atom_tuple(&name);
        let routing = FixedMapKeyState;
        assert_eq!(
            semantic_hash(&routing, &fragment).unwrap().0,
            semantic_hash(&routing, &other_fragment).unwrap().0
        );
        assert!(semantic_equal(&fragment, &other_fragment).unwrap().0);
        assert_ne!(
            semantic_hash(&routing, &atom("persistent_map_atom"))
                .unwrap()
                .0,
            semantic_hash(&routing, &fragment).unwrap().0,
            "an atom and a one-tuple containing that atom are distinct keys"
        );
    }

    #[test]
    fn unknown_fragment_atom_index_is_typed_and_never_published() {
        const UNUSED_INDEX: u32 = (1 << 24) - 1;
        assert!(atom_registry::resolve(UNUSED_INDEX).is_none());
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_atom(UNUSED_INDEX).unwrap(),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(words.len() as u64).unwrap(),
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let drop_probe = Arc::new(());
        let probe = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let error = candidate.seal().unwrap_err();
        let rejection = StructuralFragmentSealRejection::UnknownCanonicalAtom {
            index: UNUSED_INDEX,
        };
        assert_eq!(error.reason(), rejection);
        assert_eq!(error.report().rejection_count(rejection), 1);
        assert_eq!(error.report().seal_successes, 0);
        assert_eq!(error.report().candidates_consumed_by_rejection, 1);
        assert!(probe.upgrade().is_none());
    }

    #[test]
    fn list_semantics_distinguish_proper_improper_and_element_order() {
        let domains = TestDomains::new();
        let (proper, _) = domains.proper_list(&[1, 2]);
        let (same, _) = domains.proper_list(&[1, 2]);
        let (reversed, _) = domains.proper_list(&[2, 1]);
        let (improper, _) = domains.improper_list(1, 2);
        assert!(semantic_equal(&proper, &same).unwrap().0);
        assert!(!semantic_equal(&proper, &reversed).unwrap().0);
        assert!(!semantic_equal(&proper, &improper).unwrap().0);
    }

    #[test]
    fn admitted_map_operations_match_pinned_otp_29_0_5_oracle() {
        // Pinned OTP 29.0.5 oracle. This exact test key/value sequence was
        // passed to `mise exec -- erl -noshell -eval` using maps:from_list/1,
        // maps:get/2, maps:update/3, maps:remove/2, map_size/1, and
        // maps:is_key/2. Its complete result tuple was:
        //
        // {7,11,20,30,41,50,60,71,7,42,6,false,71}
        //
        // OTP implements this boundary in erts/emulator/beam/erl_map.c:
        // maps_from_list_1, erts_maps_put, erts_maps_update, maps_remove_2,
        // and exact EQ key checks in the flat-map and HAMT paths.
        // Exact duplicates are last-wins; {[7], [7]} is unchanged whether
        // its two list fields share one cons object internally; [1,2] and
        // [1|2] remain distinct keys. Point replacement installs the whole
        // incoming pair, while replacing or removing a value does not change
        // unrelated entries.
        let domains = TestDomains::new();
        let (tuple_first, tuple_first_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (tuple_duplicate, tuple_duplicate_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (proper, _) = domains.proper_list(&[1, 2]);
        let (improper, _) = domains.improper_list(1, 2);
        let (dag_shared, dag_shared_probe) = domains.dag_tuple(true);
        let (dag_duplicated, dag_duplicate_probe) = domains.dag_tuple(false);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![
                (small(1), small(10)),
                (atom("otp_map_atom"), small(20)),
                (nil(), small(30)),
                (tuple_first, small(40)),
                (proper, small(50)),
                (improper, small(60)),
                (dag_shared, small(70)),
                (small(1), small(11)),
                (tuple_duplicate, small(41)),
                (dag_duplicated, small(71)),
            ],
        )
        .unwrap();
        assert_eq!(store.len(), 7);
        assert!(tuple_first_probe.upgrade().is_none());
        assert!(tuple_duplicate_probe.upgrade().is_some());
        assert!(dag_shared_probe.upgrade().is_none());
        assert!(dag_duplicate_probe.upgrade().is_some());

        for (key, expected) in [(small(1), 11), (atom("otp_map_atom"), 20), (nil(), 30)] {
            let found = store
                .scope(&domains.vm)
                .unwrap()
                .get(&key)
                .unwrap()
                .0
                .unwrap();
            assert_small(found.value(), expected);
        }
        let tuple_query = domains.tuple_of_smalls(&[1, 2]).0;
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&tuple_query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            41,
        );
        let dag_query = domains.dag_tuple(false).0;
        assert_small(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&dag_query)
                .unwrap()
                .0
                .unwrap()
                .value(),
            71,
        );

        let updated = store
            .scope(&domains.vm)
            .unwrap()
            .update_existing(tuple_query, small(42))
            .unwrap()
            .store;
        assert!(tuple_first_probe.upgrade().is_none());
        assert!(tuple_duplicate_probe.upgrade().is_some());
        assert_eq!(updated.len(), 7);
        let tuple_remove_query = domains.tuple_of_smalls(&[1, 2]).0;
        let removed = updated
            .scope(&domains.vm)
            .unwrap()
            .remove(&tuple_remove_query)
            .unwrap()
            .store;
        assert_eq!(removed.len(), 6);
        assert!(
            removed
                .scope(&domains.vm)
                .unwrap()
                .get(&tuple_remove_query)
                .unwrap()
                .0
                .is_none()
        );
        assert!(
            removed
                .scope(&domains.vm)
                .unwrap()
                .get(&dag_query)
                .unwrap()
                .0
                .is_some()
        );
    }

    #[test]
    fn foreign_vm_shared_and_aliased_cohorts_are_rejected_before_publication() {
        let domains = TestDomains::new();
        let foreign = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (foreign_key, _) = foreign.tuple_of_smalls(&[1]);
        assert_eq!(
            empty
                .scope(&domains.vm)
                .unwrap()
                .put(foreign_key, small(1))
                .err()
                .unwrap(),
            PersistentMapRejection::ForeignRoot
        );
        assert_eq!(
            empty.scope(&foreign.vm).err().unwrap(),
            PersistentMapRejection::ForeignStoreScope
        );

        let (shared_key, _) = domains.tuple_of_smalls(&[2]);
        let retained = shared_key.clone();
        assert_eq!(
            empty
                .scope(&domains.vm)
                .unwrap()
                .put(shared_key, small(1))
                .err()
                .unwrap()
                .cause(),
            &PersistentMapRejection::SharedFragmentCohort { strong_count: 2 }
        );
        drop(retained);

        let (key, _) = domains.tuple_of_smalls(&[3]);
        let value = key.clone();
        assert_eq!(
            empty
                .scope(&domains.vm)
                .unwrap()
                .put(key, value)
                .err()
                .unwrap(),
            PersistentMapRejection::AliasedIndependentCohorts
        );
        assert!(empty.is_empty());
    }

    #[test]
    fn cyclic_fragment_is_rejected_before_publication_and_defensive_scan_is_bounded() {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            ),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(2).unwrap(),
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            ],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
        let candidate_probe = Arc::new(());
        let candidate_weak = Arc::downgrade(&candidate_probe);
        candidate.install_drop_probe(candidate_probe);
        let error = candidate.seal().err().unwrap();
        assert_eq!(error.reason(), StructuralFragmentSealRejection::Cycle);
        assert!(candidate_weak.upgrade().is_none());

        // The accepted structural seal makes this branch unreachable through
        // PersistentRoot. A test-only typed projection nevertheless proves the
        // shared kernel fails a self edge iteratively if that invariant is
        // violated, without publishing a store or leaking its backing.
        let backing_probe = Arc::new(());
        let backing_weak = Arc::downgrade(&backing_probe);
        let (backing, resolved) = cyclic_tuple_fragment_test_projection(backing_probe);
        {
            let source = PersistentRootSemanticSource::fragment_projection(&backing, resolved);
            assert_eq!(
                exact_semantic_hash(&FixedMapKeyState, &source)
                    .err()
                    .unwrap(),
                PersistentMapRejection::CyclicFragmentGraph
            );
        }
        drop(backing);
        assert!(backing_weak.upgrade().is_none());
    }

    #[test]
    fn semantic_comparison_distinguishes_candidates_exactly() {
        assert!(!semantic_equal(&small(1), &small(2)).unwrap().0);
        assert!(semantic_equal(&small(2), &small(2)).unwrap().0);
    }

    #[test]
    fn semantic_scratch_reports_deep_and_dag_capacity_without_rss_claims() {
        let domains = TestDomains::new();
        let values: Vec<i64> = (0..2_048).collect();
        let (deep_left, _) = domains.proper_list(&values);
        let (deep_right, _) = domains.proper_list(&values);
        let routing = FixedMapKeyState;
        let (_, hash_work) = semantic_hash(&routing, &deep_left).unwrap();
        assert_eq!(hash_work.object_visits, 2_048);
        assert!(hash_work.task_peak_len >= 2_048);
        assert!(hash_work.memo_peak_len >= 2_048);
        assert!(hash_work.task_capacity >= hash_work.task_peak_len);
        assert!(hash_work.memo_capacity >= hash_work.memo_peak_len);
        assert!(hash_work.scratch_peak_known_payload_bytes > 0);
        assert!(hash_work.hash_table_bucket_layout_unavailable);
        assert!(hash_work.allocator_header_bytes_unavailable);

        let (equal, equality_work) = semantic_equal(&deep_left, &deep_right).unwrap();
        assert!(equal);
        assert!(equality_work.equality_seen_peak_len >= 2_048);
        assert!(equality_work.equality_seen_capacity >= equality_work.equality_seen_peak_len);
        assert!(equality_work.scratch_peak_known_payload_bytes > 0);

        let (dag, _) = domains.dag_tuple(true);
        let (_, dag_work) = semantic_hash(&routing, &dag).unwrap();
        assert_eq!(dag_work.object_visits, 2);
        assert_eq!(dag_work.field_visits, 4);
        assert!(dag_work.memo_peak_len >= 2);
    }

    #[test]
    fn ordered_materialization_matches_current_term_and_is_caller_owned() {
        let domains = TestDomains::new();
        let bigint = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(17_u8);
        let (bigint_root, bigint_probe) = domains.boxed_bigint(&bigint);
        let (negative_zero_root, negative_zero_probe) = domains.boxed_float(-0.0);
        let (positive_zero_root, positive_zero_probe) = domains.boxed_float(0.0);
        let (tuple_root, tuple_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (nested_record_root, nested_record_probe) = domains.nested_native_record();
        let (dag_record_root, dag_record_probe) = domains.native_record_dag(true);
        let (cons_root, cons_probe) = domains.proper_list(&[7]);
        let late_atom = atom_registry::intern_atom(&Atom::known("zz_ordered_index_first"));
        let early_atom = atom_registry::intern_atom(&Atom::known("aa_ordered_index_second"));
        assert!(late_atom.index() < early_atom.index());
        assert!(early_atom.atom().as_str() < late_atom.atom().as_str());
        let nested_record_term = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("outer_record_module")),
            name: atom_registry::intern_atom(&Atom::known("outer_record")),
            is_exported: true,
            fields: vec![(
                atom_registry::intern_atom(&Atom::known("child")),
                Term::native_record(NativeRecord {
                    module: atom_registry::intern_atom(&Atom::known("inner_record_module")),
                    name: atom_registry::intern_atom(&Atom::known("inner_record")),
                    is_exported: false,
                    fields: vec![(
                        atom_registry::intern_atom(&Atom::known("value")),
                        Term::int(9),
                    )],
                }),
            )],
        });
        let dag_value = || Term::cons(Term::int(7), Term::nil());
        let dag_record_term = Term::native_record(NativeRecord {
            module: atom_registry::intern_atom(&Atom::known("record_dag_module")),
            name: atom_registry::intern_atom(&Atom::known("record_dag_name")),
            is_exported: true,
            fields: vec![
                (
                    atom_registry::intern_atom(&Atom::known("left")),
                    dag_value(),
                ),
                (
                    atom_registry::intern_atom(&Atom::known("right")),
                    dag_value(),
                ),
            ],
        });
        let probes = [
            bigint_probe,
            negative_zero_probe,
            positive_zero_probe,
            tuple_probe,
            nested_record_probe,
            dag_record_probe,
            cons_probe,
        ];
        let mut semantic_rows = vec![
            (small(-1), Term::int(-1)),
            (bigint_root, Term::bigint(bigint)),
            (negative_zero_root, Term::float(-0.0)),
            (positive_zero_root, Term::float(0.0)),
            (
                atom("aa_ordered_index_second"),
                Term::atom(Atom::known("aa_ordered_index_second")),
            ),
            (
                atom("zz_ordered_index_first"),
                Term::atom(Atom::known("zz_ordered_index_first")),
            ),
            (tuple_root, Term::tuple(vec![Term::int(1), Term::int(2)])),
            (nested_record_root, nested_record_term),
            (dag_record_root, dag_record_term),
            (nil(), Term::nil()),
            (cons_root, Term::cons(Term::int(7), Term::nil())),
        ];
        semantic_rows.sort_by(|left, right| left.1.cmp(&right.1));
        let expected: Vec<_> = semantic_rows
            .iter()
            .enumerate()
            .map(|(index, (_, term))| {
                (
                    term.clone(),
                    i64::try_from(semantic_rows.len() - index).unwrap() * 10,
                )
            })
            .collect();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            semantic_rows
                .into_iter()
                .zip(expected.iter().map(|(_, value)| *value))
                .rev()
                .map(|((root, _), value)| (root, small(value)))
                .collect(),
        )
        .unwrap();
        let physical_values = physical_small_values(&store);
        let expected_values: Vec<_> = expected.iter().map(|(_, value)| *value).collect();
        assert_ne!(physical_values, expected_values);

        let (materialization, report) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(materialization.len(), expected.len());
        assert!(!materialization.is_empty());
        for ((key, value), (term, expected_value)) in materialization.rows().iter().zip(&expected) {
            assert_root_matches_current_term(key, term);
            assert_small(value, *expected_value);
        }
        for pair in expected.windows(2) {
            assert_eq!(pair[0].0.cmp(&pair[1].0), Ordering::Less);
        }

        assert_eq!(size_of::<(PersistentRoot, PersistentRoot)>(), 80);
        assert_eq!(report.len, expected.len());
        assert_eq!(report.row_capacity, materialization.rows.capacity());
        assert_eq!(report.materialization_inline_bytes, 24);
        assert!(report.row_capacity >= report.len);
        assert_eq!(report.retained_root_slots, expected.len() * 2);
        let roots: Vec<_> = materialization
            .rows()
            .iter()
            .flat_map(|(key, value)| [key, value])
            .collect();
        let expected_fragment_edges = roots
            .iter()
            .filter(|root| root.as_inline().is_none())
            .count();
        let expected_atom_edges = roots
            .iter()
            .filter(|root| {
                root.as_inline()
                    .is_some_and(|value| value.as_atom().is_some())
            })
            .count();
        let expected_inert_immediates = roots.len() - expected_fragment_edges - expected_atom_edges;
        assert_eq!(report.retained_fragment_root_edges, probes.len());
        assert_eq!(report.retained_fragment_root_edges, expected_fragment_edges);
        assert_eq!(report.retained_portable_atom_edges, expected_atom_edges);
        assert_eq!(
            report.root_clone_operations,
            u64::try_from(roots.len()).unwrap()
        );
        assert_eq!(
            report.key_root_clone_operations,
            u64::try_from(expected.len()).unwrap()
        );
        assert_eq!(
            report.value_root_clone_operations,
            u64::try_from(expected.len()).unwrap()
        );
        assert_eq!(
            report.fragment_root_clone_operations,
            u64::try_from(expected_fragment_edges).unwrap()
        );
        assert_eq!(
            report.portable_atom_clone_operations,
            u64::try_from(expected_atom_edges).unwrap()
        );
        assert_eq!(
            report.inert_immediate_clone_operations,
            u64::try_from(expected_inert_immediates).unwrap()
        );
        assert_eq!(
            report.retained_known_payload_bytes,
            u64::try_from(80 * report.row_capacity).unwrap()
        );
        let expected_fragment_bytes = materialization
            .rows()
            .iter()
            .flat_map(|(key, value)| [key, value])
            .map(PersistentRoot::retained_fragment_requested_bytes)
            .sum::<u64>();
        let expected_fragment_allocations = materialization
            .rows()
            .iter()
            .flat_map(|(key, value)| [key, value])
            .map(PersistentRoot::retained_fragment_requested_allocations)
            .sum::<u64>();
        assert_eq!(
            report.retained_fragment_requested_bytes,
            expected_fragment_bytes
        );
        assert_eq!(
            report.retained_fragment_requested_allocations,
            expected_fragment_allocations
        );
        assert!(report.key_comparisons > 0);
        assert!(report.key_comparisons <= 44);
        assert!(report.semantic_work.exact_comparisons >= report.key_comparisons);
        assert!(report.transient_entry_ref_capacity >= report.len);
        assert!(report.transient_order_capacity >= report.len);
        assert!(report.transient_sort_scratch_capacity >= report.len);
        let expected_transient = payload_bytes(
            report.transient_entry_ref_capacity,
            size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
        )
        .unwrap()
        .checked_add(payload_bytes(report.transient_order_capacity, size_of::<usize>()).unwrap())
        .unwrap()
        .checked_add(
            payload_bytes(report.transient_sort_scratch_capacity, size_of::<usize>()).unwrap(),
        )
        .unwrap()
        .checked_add(report.semantic_work.scratch_peak_known_payload_bytes)
        .unwrap();
        assert_eq!(report.transient_known_payload_bytes, expected_transient);
        assert_eq!(
            report.known_simultaneous_peak_payload_bytes,
            report.retained_known_payload_bytes + report.transient_known_payload_bytes
        );
        assert_eq!(report.allocator_header_bytes, None);
        assert_eq!(report.hash_table_bucket_bytes, None);
        assert_eq!(report.rss_bytes, None);

        drop(store);
        assert!(probes.iter().all(|probe| probe.strong_count() == 1));
        drop(materialization);
        assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
    }

    #[test]
    fn ordered_materialization_empty_single_repeated_and_version_lifetimes_are_exact() {
        let domains = TestDomains::new();
        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (empty_rows, empty_report) = empty
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert!(empty_rows.is_empty());
        assert_eq!(empty_report.len, 0);
        assert_eq!(empty_report.row_capacity, 0);
        assert_eq!(empty_report.materialization_inline_bytes, 24);
        assert_eq!(empty_report.retained_known_payload_bytes, 0);
        assert_eq!(empty_report.transient_known_payload_bytes, 0);
        assert_eq!(empty_report.root_clone_operations, 0);
        assert_eq!(empty_report.key_root_clone_operations, 0);
        assert_eq!(empty_report.value_root_clone_operations, 0);

        let (key, key_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (value, value_probe) = domains.proper_list(&[3, 4]);
        let store =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, value)])
                .unwrap();
        let cursor_store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let cursor_before = physical_small_values(&cursor_store);
        let (first, first_report) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        let (second, second_report) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first_report, second_report);
        assert!(first.rows()[0].0.same_storage(&second.rows()[0].0));
        assert!(first.rows()[0].1.same_storage(&second.rows()[0].1));
        assert_eq!(first.rows()[0].0.fragment_backing_strong_count(), Some(3));
        assert_eq!(first.rows()[0].1.fragment_backing_strong_count(), Some(3));
        let _ = cursor_store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(cursor_before, physical_small_values(&cursor_store));
        drop(store);
        assert_eq!(first.rows()[0].0.fragment_backing_strong_count(), Some(2));
        assert_eq!(first.rows()[0].1.fragment_backing_strong_count(), Some(2));
        drop(first);
        assert_eq!(second.rows()[0].0.fragment_backing_strong_count(), Some(1));
        assert_eq!(second.rows()[0].1.fragment_backing_strong_count(), Some(1));
        drop(second);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn ordered_materialization_survives_replacement_removal_and_store_retirement() {
        let domains = TestDomains::new();
        let (stored_key, stored_key_probe) = domains.tuple_of_smalls(&[7, 8]);
        let (stored_value, stored_value_probe) = domains.proper_list(&[9, 10]);
        let first = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, stored_value)],
        )
        .unwrap();
        let (materialization, _) = first
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();

        let (replacement_key, replacement_key_probe) = domains.tuple_of_smalls(&[7, 8]);
        let (replacement_value, replacement_value_probe) = domains.native_record_of_smalls(
            "replacement_module",
            "replacement",
            false,
            &[("v", 11)],
        );
        let PersistentMapMutation { store: second, .. } = first
            .scope(&domains.vm)
            .unwrap()
            .put(replacement_key, replacement_value)
            .unwrap();
        drop(first);
        assert!(stored_key_probe.upgrade().is_some());
        assert!(stored_value_probe.upgrade().is_some());
        assert!(replacement_key_probe.upgrade().is_some());
        assert!(replacement_value_probe.upgrade().is_some());

        let (removal_key, removal_key_probe) = domains.tuple_of_smalls(&[7, 8]);
        let PersistentMapMutation {
            store: empty_store, ..
        } = second
            .scope(&domains.vm)
            .unwrap()
            .remove(&removal_key)
            .unwrap();
        drop(removal_key);
        assert!(removal_key_probe.upgrade().is_none());
        assert!(empty_store.is_empty());
        drop(second);
        drop(empty_store);
        assert!(replacement_key_probe.upgrade().is_none());
        assert!(replacement_value_probe.upgrade().is_none());
        assert!(stored_key_probe.upgrade().is_some());
        assert!(stored_value_probe.upgrade().is_some());

        assert_eq!(materialization.len(), 1);
        assert_eq!(
            materialization.rows()[0].0.fragment_backing_strong_count(),
            Some(1)
        );
        assert_eq!(
            materialization.rows()[0].1.fragment_backing_strong_count(),
            Some(1)
        );
        drop(materialization);
        assert!(stored_key_probe.upgrade().is_none());
        assert!(stored_value_probe.upgrade().is_none());
    }

    #[test]
    fn ordered_materialization_ignores_insertion_route_and_collision_order() {
        let vm = VmIdentityDomain::new();
        let orders = [
            vec![7, 1, 9, 3, 5, 0, 8, 2, 6, 4],
            vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
            vec![9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
        ];
        let expected_values: Vec<_> = (0..10).map(|key| 90 - key).collect();
        let mut saw_nonsemantic_physical_order = false;
        for order in orders {
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                order
                    .into_iter()
                    .map(|key| (small(key), small(90 - key)))
                    .collect(),
            )
            .unwrap();
            saw_nonsemantic_physical_order |= physical_small_values(&store) != expected_values;
            let (materialization, report) = store
                .scope(&vm)
                .unwrap()
                .materialize_beam_key_order()
                .unwrap();
            let actual: Vec<_> = materialization
                .rows()
                .iter()
                .map(|(key, value)| {
                    (
                        key.as_inline().unwrap().as_small().unwrap(),
                        value.as_inline().unwrap().as_small().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                actual,
                (0..10).map(|key| (key, 90 - key)).collect::<Vec<_>>()
            );
            assert!(report.key_comparisons <= 40);
        }
        assert!(saw_nonsemantic_physical_order);

        let rows = (0..10)
            .map(|key| PreplannedRow::new(MapKeyHash64::from_raw(17), small(key), small(90 - key)))
            .collect();
        let mut workspace = PersistentSemanticWorkspace::default();
        let map = match OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace) {
            Ok(map) => map,
            Err(_) => panic!("forced collision store must build"),
        };
        let collision_store = PersistentMapStore {
            vm: vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        };
        assert_eq!(
            collision_store.observe().unwrap().maximum_collision_width,
            10
        );
        let (collision_order, _) = collision_store
            .scope(&vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        let collision_values: Vec<_> = collision_order
            .rows()
            .iter()
            .map(|(_, value)| value.as_inline().unwrap().as_small().unwrap())
            .collect();
        assert_eq!(collision_values, expected_values);
    }

    #[test]
    fn ordered_materialization_faults_leave_store_and_root_owners_unchanged() {
        let domains = TestDomains::new();
        let (first_key, first_key_probe) = domains.proper_list(&(0..64).collect::<Vec<_>>());
        let (first_value, first_value_probe) = domains.tuple_of_smalls(&[1, 2]);
        let (second_key, second_key_probe) = domains.proper_list(&(1..65).collect::<Vec<_>>());
        let (second_value, second_value_probe) = domains.native_record_of_smalls(
            "fault_value_module",
            "fault_value",
            false,
            &[("v", 3)],
        );
        let probes = [
            first_key_probe,
            first_value_probe,
            second_key_probe,
            second_value_probe,
        ];
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(first_key, first_value), (second_key, second_value)],
        )
        .unwrap();

        for ordinal in 0..4 {
            let fault = PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal };
            arm_fault(fault);
            let error = match store
                .scope(&domains.vm)
                .unwrap()
                .materialize_beam_key_order()
            {
                Ok(_) => panic!("ordered reserve fault must reject"),
                Err(error) => error,
            };
            assert_eq!(error, PersistentMapRejection::FaultInjected(fault));
            assert!(probes.iter().all(|probe| probe.strong_count() == 1));
            assert_eq!(store.len(), 2);
        }

        arm_semantic_reserve_fault(0);
        assert!(matches!(
            store
                .scope(&domains.vm)
                .unwrap()
                .materialize_beam_key_order(),
            Err(PersistentMapRejection::Storage { .. })
        ));
        assert_eq!(clear_semantic_reserve_fault(), (false, 1));
        assert!(probes.iter().all(|probe| probe.strong_count() == 1));

        for cloned in 1..=4 {
            let fault = PersistentMapFault::AfterOrderedMaterializationRootClone { cloned };
            arm_fault(fault);
            let error = match store
                .scope(&domains.vm)
                .unwrap()
                .materialize_beam_key_order()
            {
                Ok(_) => panic!("ordered clone fault must reject"),
                Err(error) => error,
            };
            assert_eq!(error, PersistentMapRejection::FaultInjected(fault));
            assert!(probes.iter().all(|probe| probe.strong_count() == 1));
            assert_eq!(store.len(), 2);
        }

        let (materialization, _) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(materialization.len(), 2);
        drop(materialization);
        drop(store);
        assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
    }

    #[test]
    fn cursor_retains_only_a_bounded_path_and_visits_every_entry_once() {
        let vm = VmIdentityDomain::new();
        let pairs = (0..256)
            .map(|value| (small(value), small(value * 10)))
            .collect();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(vm, pairs).unwrap();
        let mut cursor = store.cursor().unwrap();
        let mut seen = HashSet::new();
        while let Some((key, value)) = cursor.current() {
            let key = key.as_inline().unwrap().as_small().unwrap();
            let value = value.as_inline().unwrap().as_small().unwrap();
            assert_eq!(value, key * 10);
            assert!(seen.insert(key));
            cursor.advance().unwrap();
        }
        assert_eq!(seen.len(), 256);
        assert_eq!(cursor.heap_reserved_bytes(), 0);
        assert_eq!(cursor.inline_bytes(), 584);
        let observation = store.observe().unwrap();
        assert_eq!(observation.entries, 256);
        assert_eq!(observation.entry_allocations, 256);
        assert!(observation.maximum_path_depth <= 16);
    }

    #[test]
    fn replacement_and_removal_retire_only_unreferenced_value_cohorts() {
        let domains = TestDomains::new();
        let (old_value, old_probe) = domains.tuple_of_smalls(&[10]);
        let first = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(small(1), old_value)
            .unwrap()
            .store;
        let first_observation = first.observe().unwrap();
        assert_eq!(first_observation.vm_domain_arc_edges, 1);
        assert_eq!(first_observation.fragment_backing_arc_edges, 1);
        assert_eq!(first_observation.portable_atom_arc_edges, 0);
        assert_eq!(first_observation.hamt_arc_edges, 2);
        assert_eq!(first_observation.fragment_roots, 1);
        assert!(first_observation.fragment_requested_bytes > 0);
        assert!(first_observation.fragment_requested_allocations > 0);
        let (new_value, new_probe) = domains.tuple_of_smalls(&[20]);
        let second = first
            .scope(&domains.vm)
            .unwrap()
            .put(small(1), new_value)
            .unwrap()
            .store;
        assert!(old_probe.upgrade().is_some());
        assert!(new_probe.upgrade().is_some());
        drop(first);
        assert!(old_probe.upgrade().is_none());
        assert!(new_probe.upgrade().is_some());

        let removed = second
            .scope(&domains.vm)
            .unwrap()
            .remove(&small(1))
            .unwrap()
            .store;
        assert!(new_probe.upgrade().is_some());
        drop(second);
        assert!(new_probe.upgrade().is_none());
        assert!(removed.is_empty());
    }

    #[test]
    fn lookup_and_cursor_handles_pin_removed_cohorts_only_until_handle_drop() {
        let domains = TestDomains::new();
        let (key, key_probe) = domains.tuple_of_smalls(&[1]);
        let (value, value_probe) = domains.proper_list(&[2, 3]);
        let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(key, value)
            .unwrap()
            .store;
        let lookup_key = domains.tuple_of_smalls(&[1]).0;
        let lookup = store
            .scope(&domains.vm)
            .unwrap()
            .get(&lookup_key)
            .unwrap()
            .0
            .unwrap();
        drop(lookup_key);
        let cursor = store.cursor().unwrap();
        let removed = store
            .scope(&domains.vm)
            .unwrap()
            .remove(lookup.key())
            .unwrap()
            .store;
        assert!(removed.is_empty());
        drop(store);
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop(lookup);
        assert!(key_probe.upgrade().is_some(), "cursor still owns the entry");
        assert!(
            value_probe.upgrade().is_some(),
            "cursor still owns the entry"
        );
        drop(cursor);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn fault_matrix_preserves_source_and_retires_candidates_once() {
        let domains = TestDomains::new();
        {
            let fault = PersistentMapFault::BeforeKernelMutation;
            let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
            let (key, key_probe) = domains.tuple_of_smalls(&[1]);
            let (value, value_probe) = domains.tuple_of_smalls(&[2]);
            arm_fault(fault);
            assert_eq!(
                store
                    .scope(&domains.vm)
                    .unwrap()
                    .put(key, value)
                    .err()
                    .unwrap(),
                PersistentMapRejection::FaultInjected(fault)
            );
            assert!(store.is_empty());
            assert!(key_probe.upgrade().is_none());
            assert!(value_probe.upgrade().is_none());
        }

        let base = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let (replacement, replacement_probe) = domains.tuple_of_smalls(&[30]);
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .put(small(1), replacement)
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert_small(
            base.scope(&domains.vm)
                .unwrap()
                .get(&small(1))
                .unwrap()
                .0
                .unwrap()
                .value(),
            10,
        );
        assert!(replacement_probe.upgrade().is_none());

        arm_fault(PersistentMapFault::BeforeKernelMutation);
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .remove(&small(2))
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert_eq!(base.len(), 2);
        assert!(
            base.scope(&domains.vm)
                .unwrap()
                .get(&small(2))
                .unwrap()
                .0
                .is_some()
        );
    }

    #[test]
    fn raw_fragment_hamt_erases_source_order_and_matches_store_and_current_term() {
        let domains = TestDomains::new();
        let hamt_pairs = (0..40_i64)
            .rev()
            .map(|key| (key, key * 10))
            .collect::<Vec<_>>();
        let flat_pairs = (0..40_i64).map(|key| (key, key * 10)).collect::<Vec<_>>();
        let (hamt, hamt_probe) = domains.hamt_map_of_small_pairs(&hamt_pairs);
        let (flat, flat_probe) = domains.flat_map_of_small_pairs(&flat_pairs);
        let direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            flat_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let collision = forced_collision_store(
            &domains.vm,
            flat_pairs
                .iter()
                .map(|(key, value)| (small(*key), small(*value)))
                .collect(),
        )
        .into_nested_root(&domains.vm)
        .unwrap();
        let current_hamt = Term::map_from_pairs(
            hamt_pairs
                .iter()
                .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                .collect(),
        );
        let current_flat = Term::map_from_pairs(
            flat_pairs
                .iter()
                .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                .collect(),
        );
        assert_eq!(current_hamt, current_flat);

        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.compare_roots(&hamt, &flat).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace.compare_roots(&hamt, &direct).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace.compare_roots(&hamt, &collision).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &hamt).unwrap(),
            workspace.hash_root(&FixedMapKeyState, &direct).unwrap()
        );

        let mut unequal_pairs = Vec::new();
        unequal_pairs.push(flat_pairs[..39].to_vec());
        let mut different_key = flat_pairs.clone();
        different_key[39].0 = 100;
        unequal_pairs.push(different_key);
        let mut different_value = flat_pairs.clone();
        different_value[20].1 += 1;
        unequal_pairs.push(different_value);
        for pairs in unequal_pairs {
            let (other, probe) = domains.hamt_map_of_small_pairs(&pairs);
            let current_other = Term::map_from_pairs(
                pairs
                    .iter()
                    .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                    .collect(),
            );
            assert_eq!(
                workspace.compare_roots(&hamt, &other).unwrap(),
                current_hamt.cmp(&current_other)
            );
            drop(other);
            assert!(probe.upgrade().is_none());
        }
        drop((hamt, flat, direct, collision));
        assert!(hamt_probe.upgrade().is_none());
        assert!(flat_probe.upgrade().is_none());
    }

    proptest! {
        #[test]
        fn property_fragment_structural_maps_match_direct_store_and_current_term(
            left_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
            right_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
            left_rotation in 0_usize..12,
            right_rotation in 0_usize..12,
            left_reverse in any::<bool>(),
            right_reverse in any::<bool>(),
            left_hamt in any::<bool>(),
            right_hamt in any::<bool>(),
        ) {
            let domains = TestDomains::new();
            let left_model = left_pairs.into_iter().collect::<std::collections::BTreeMap<_, _>>();
            let right_model = right_pairs.into_iter().collect::<std::collections::BTreeMap<_, _>>();
            let mut left_pairs = left_model.into_iter().collect::<Vec<_>>();
            let mut right_pairs = right_model.into_iter().collect::<Vec<_>>();
            if !left_pairs.is_empty() {
                let len = left_pairs.len();
                left_pairs.rotate_left(left_rotation % len);
            }
            if !right_pairs.is_empty() {
                let len = right_pairs.len();
                right_pairs.rotate_left(right_rotation % len);
            }
            if left_reverse {
                left_pairs.reverse();
            }
            if right_reverse {
                right_pairs.reverse();
            }
            let (left_fragment, left_probe) = if left_hamt {
                domains.hamt_map_of_small_pairs(&left_pairs)
            } else {
                domains.flat_map_of_small_pairs(&left_pairs)
            };
            let (right_fragment, right_probe) = if right_hamt {
                domains.hamt_map_of_small_pairs(&right_pairs)
            } else {
                domains.flat_map_of_small_pairs(&right_pairs)
            };
            let left_direct = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                left_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap().into_nested_root(&domains.vm).unwrap();
            let right_direct = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                right_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap().into_nested_root(&domains.vm).unwrap();
            let current_left = Term::map_from_pairs(
                left_pairs
                    .iter()
                    .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                    .collect(),
            );
            let current_right = Term::map_from_pairs(
                right_pairs
                    .iter()
                    .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                    .collect(),
            );
            let mut workspace = PersistentSemanticWorkspace::default();
            let actual = workspace.compare_roots(&left_fragment, &right_fragment).unwrap();
            prop_assert_eq!(actual, current_left.cmp(&current_right));
            prop_assert_eq!(
                workspace.compare_roots(&right_fragment, &left_fragment).unwrap(),
                actual.reverse()
            );
            prop_assert_eq!(
                workspace.compare_roots(&left_fragment, &right_direct).unwrap(),
                actual
            );
            prop_assert_eq!(
                workspace.compare_roots(&right_direct, &left_fragment).unwrap(),
                actual.reverse()
            );
            prop_assert_eq!(
                workspace.compare_roots(&left_direct, &right_fragment).unwrap(),
                actual
            );
            prop_assert_eq!(
                workspace.compare_roots(&right_fragment, &left_direct).unwrap(),
                actual.reverse()
            );
            for (fragment, direct) in [
                (&left_fragment, &left_direct),
                (&right_fragment, &right_direct),
            ] {
                prop_assert_eq!(
                    workspace.compare_roots(fragment, direct).unwrap(),
                    Ordering::Equal
                );
                prop_assert_eq!(
                    workspace.hash_root(&FixedMapKeyState, fragment).unwrap(),
                    workspace.hash_root(&FixedMapKeyState, direct).unwrap()
                );
            }
            drop((left_fragment, right_fragment, left_direct, right_direct));
            prop_assert!(left_probe.upgrade().is_none());
            prop_assert!(right_probe.upgrade().is_none());
        }

        #[test]
        fn property_fragment_local_fun_environments_match_current_term(
            left_env in prop::collection::vec(-100_i64..100, 0..12),
            right_env in prop::collection::vec(-100_i64..100, 0..12),
        ) {
            let domains = TestDomains::new();
            let module = atom_registry::intern_atom(&Atom::known("property_fragment_fun_module"));
            let function = atom_registry::intern_atom(&Atom::known("property_fragment_fun_function"));
            let (left, left_probe) = domains.fun_of_smalls(
                FunKind::Local,
                module.atom().as_str(),
                function.atom().as_str(),
                3,
                17,
                9,
                -4,
                81,
                None,
                false,
                &left_env,
            );
            let (right, right_probe) = domains.fun_of_smalls(
                FunKind::Local,
                module.atom().as_str(),
                function.atom().as_str(),
                3,
                200,
                9,
                42,
                81,
                Some([0xa5; 16]),
                true,
                &right_env,
            );
            let current = |env: &[i64]| Term::fun(crate::FunClosure {
                module: module.clone(),
                function: function.clone(),
                arity: 3,
                fun_label: 999,
                env: env.iter().copied().map(Term::int).collect(),
                index: 9,
                old_index: 77,
                old_uniq: 81,
                new_uniq: Some(Box::new([0x5a; 16])),
                kind: FunKind::Local,
                creator: Some(domains.vm.mint_pid(0, 0).unwrap()),
            });
            let left_current = current(&left_env);
            let right_current = current(&right_env);
            assert_root_matches_current_term(&left, &left_current);
            assert_root_matches_current_term(&right, &right_current);
            let mut workspace = PersistentSemanticWorkspace::default();
            prop_assert_eq!(
                workspace.compare_roots(&left, &right).unwrap(),
                left_current.cmp(&right_current)
            );
            drop((left, right));
            prop_assert!(left_probe.upgrade().is_none());
            prop_assert!(right_probe.upgrade().is_none());
        }

        #[test]
        fn property_nested_store_order_matches_current_term(
            left_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
            right_pairs in prop::collection::vec((-20_i64..20, -100_i64..100), 0..12),
        ) {
            let vm = VmIdentityDomain::new();
            let left = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                left_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap().into_nested_root(&vm).unwrap();
            let right = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                right_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap().into_nested_root(&vm).unwrap();
            let current_left = Term::map_from_pairs(
                left_pairs.into_iter().map(|(key, value)| {
                    (Term::int(key), Term::int(value))
                }).collect(),
            );
            let current_right = Term::map_from_pairs(
                right_pairs.into_iter().map(|(key, value)| {
                    (Term::int(key), Term::int(value))
                }).collect(),
            );
            let mut workspace = PersistentSemanticWorkspace::default();
            let actual = workspace.compare_roots(&left, &right).unwrap();
            prop_assert_eq!(actual, current_left.cmp(&current_right));
            prop_assert_eq!(
                workspace.compare_roots(&right, &left).unwrap(),
                actual.reverse()
            );
            if actual == Ordering::Equal {
                prop_assert_eq!(
                    workspace.hash_root(&FixedMapKeyState, &left).unwrap(),
                    workspace.hash_root(&FixedMapKeyState, &right).unwrap()
                );
            }
        }

        #[test]
        fn property_binary_significant_bits_match_current_term_and_store_lookup(
            bytes in any::<[u8; 16]>(),
            bit_len in 0_u64..=128,
        ) {
            let domains = TestDomains::new();
            let (key, key_probe) = domains.inline_binary(&bytes, bit_len);
            let current = Term::bitstring(Arc::from(bytes.to_vec()), 0, bit_len);
            assert_root_matches_current_term(&key, &current);

            let mut query_bytes = bytes;
            if !bit_len.is_multiple_of(8) {
                let final_index = usize::try_from(bit_len / 8).unwrap();
                let significant = u8::try_from(bit_len % 8).unwrap();
                let mask = u8::MAX << (8 - significant);
                query_bytes[final_index] = (query_bytes[final_index] & mask) | !mask;
            }
            let (query, query_probe) = domains.inline_binary(&query_bytes, bit_len);
            prop_assert!(semantic_equal(&key, &query).unwrap().0);
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(key, small(1))],
            ).unwrap();
            prop_assert!(store.scope(&domains.vm).unwrap().get(&query).unwrap().0.is_some());
            drop((query, store, current));
            prop_assert!(key_probe.upgrade().is_none());
            prop_assert!(query_probe.upgrade().is_none());
        }

        #[test]
        fn property_resource_identity_materialization_ignores_insertion_order(
            rotation in 0_usize..6,
            reverse in any::<bool>(),
        ) {
            let domains = TestDomains::new();
            let drops = Arc::new(AtomicUsize::new(0));
            let resources: Vec<_> = (0..6)
                .map(|_| counted_resource(Arc::clone(&drops)))
                .collect();
            let mut indices: Vec<_> = (0..resources.len()).collect();
            indices.rotate_left(rotation);
            if reverse {
                indices.reverse();
            }
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                indices
                    .into_iter()
                    .map(|index| {
                        (
                            domains.resource(resources[index].clone()).0,
                            small(i64::try_from(index).unwrap()),
                        )
                    })
                    .collect(),
            ).unwrap();
            let materialization = store.scope(&domains.vm).unwrap()
                .materialize_beam_key_order().unwrap().0;
            let actual: Vec<_> = materialization.rows().iter().map(|(_, value)| {
                usize::try_from(value.as_inline().unwrap().as_small().unwrap()).unwrap()
            }).collect();
            let mut expected: Vec<_> = (0..resources.len()).collect();
            expected.sort_by_key(|index| resources[*index].as_ptr().addr());
            prop_assert_eq!(actual, expected);
            drop((materialization, store, resources));
            prop_assert_eq!(drops.load(AtomicOrdering::Relaxed), 6);
        }

        #[test]
        fn property_vm_local_identity_shells_match_same_vm_sources(
            first in 0_u32..(1_u32 << 18),
            tail in prop::collection::vec(any::<u32>(), 0..erly_symbols::REF_MAX_IDS),
            port_id in 0_u64..(1_u64 << 60),
            pid_id in 0_u32..(1_u32 << 28),
            pid_serial in any::<u32>(),
        ) {
            let domains = TestDomains::new();
            let mut words = Vec::with_capacity(tail.len() + 1);
            words.push(first);
            words.extend(tail);
            if let Some(marker) = words.get_mut(1) {
                *marker &= !((1_u32 << 16) | (1_u32 << 17));
            }
            let (reference, reference_probe) = domains.local_ref(&words);
            let reference_term = Term::from(domains.vm.mint_ref_words(&words).unwrap());
            let reference_current =
                SameVmCurrentTermSemanticSource::new(&reference_term, &domains.vm);
            let reference_oracle = IndependentSemanticSource {
                nodes: vec![IndependentNode::LocalIdentity(
                    SemanticLocalIdentity::reference(&words).unwrap(),
                )],
                root: 0,
            };
            let reference_source = PersistentRootSemanticSource::new(&reference).unwrap();
            prop_assert!(exact_semantic_equal(&reference_source, &reference_current).unwrap().0);
            prop_assert!(exact_semantic_equal(&reference_source, &reference_oracle).unwrap().0);
            prop_assert_eq!(
                exact_semantic_hash(&FixedMapKeyState, &reference_source).unwrap().0,
                exact_semantic_hash(&FixedMapKeyState, &reference_oracle).unwrap().0
            );

            let (port, port_probe) = domains.local_port(port_id);
            let (pid, pid_probe) = domains.local_pid(pid_id, pid_serial);
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(pid, small(3)), (port, small(2)), (reference, small(1))],
            ).unwrap();
            let (query, query_probe) = domains.local_ref(&words);
            prop_assert_eq!(
                store.scope(&domains.vm).unwrap().get(&query).unwrap().0
                    .unwrap().value().as_inline().unwrap().as_small(),
                Some(1)
            );
            let materialization = store.scope(&domains.vm).unwrap()
                .materialize_beam_key_order().unwrap().0;
            let values: Vec<_> = materialization.rows().iter().map(|(_, value)| {
                value.as_inline().unwrap().as_small().unwrap()
            }).collect();
            prop_assert_eq!(values, vec![1, 2, 3]);
            drop((query, materialization, store));
            for probe in [reference_probe, port_probe, pid_probe, query_probe] {
                prop_assert!(probe.upgrade().is_none());
            }
        }

        #[test]
        fn property_local_magic_shells_match_ordinary_refs_and_store_versions(
            first in 0_u32..(1_u32 << 18),
            tail in prop::collection::vec(any::<u32>(), 0..erly_symbols::REF_MAX_IDS),
        ) {
            let domains = TestDomains::new();
            let mut words = Vec::with_capacity(tail.len() + 1);
            words.push(first);
            words.extend(tail);
            if let Some(marker) = words.get_mut(1) {
                *marker &= !((1_u32 << 16) | (1_u32 << 17));
            }

            let (magic, magic_probe) = domains.magic_ref(
                domains.vm.mint_ref_words(&words).unwrap(),
                MagicPayload::new(Arc::new(())),
            );
            let (ordinary, ordinary_probe) = domains.local_ref(&words);
            let magic_source = PersistentRootSemanticSource::new(&magic).unwrap();
            let ordinary_source = PersistentRootSemanticSource::new(&ordinary).unwrap();
            prop_assert!(exact_semantic_equal(&magic_source, &ordinary_source).unwrap().0);
            prop_assert_eq!(
                exact_semantic_compare(&magic_source, &ordinary_source).unwrap().0,
                Ordering::Equal
            );
            prop_assert_eq!(
                exact_semantic_hash(&FixedMapKeyState, &magic_source).unwrap().0,
                exact_semantic_hash(&FixedMapKeyState, &ordinary_source).unwrap().0
            );

            let current = Term::magic_reference(
                domains.vm.mint_ref_words(&words).unwrap(),
                MagicPayload::new(Arc::new(())),
            );
            let current_source = SameVmCurrentTermSemanticSource::new(&current, &domains.vm);
            prop_assert!(exact_semantic_equal(&magic_source, &current_source).unwrap().0);
            prop_assert_eq!(
                exact_semantic_hash(&FixedMapKeyState, &magic_source).unwrap().0,
                exact_semantic_hash(&FixedMapKeyState, &current_source).unwrap().0
            );

            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(magic, small(1)), (ordinary, small(2))],
            ).unwrap();
            prop_assert_eq!(store.len(), 1);
            let (query, query_probe) = domains.magic_ref(
                domains.vm.mint_ref_words(&words).unwrap(),
                MagicPayload::new(Arc::new(())),
            );
            prop_assert_eq!(
                store.scope(&domains.vm).unwrap().get(&query).unwrap().0
                    .unwrap().value().as_inline().unwrap().as_small(),
                Some(2)
            );
            let materialization = store.scope(&domains.vm).unwrap()
                .materialize_beam_key_order().unwrap().0;
            prop_assert_eq!(
                materialization.rows()[0].1.as_inline().unwrap().as_small(),
                Some(2)
            );
            drop((current, query, materialization, store));
            for probe in [magic_probe, ordinary_probe, query_probe] {
                prop_assert!(probe.upgrade().is_none());
            }
        }

        #[test]
        fn property_ordered_materialization_matches_last_wins_btree_order(
            pairs in prop::collection::vec((-1000_i64..1000, -1000_i64..1000), 0..128)
        ) {
            let vm = VmIdentityDomain::new();
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap();
            let model: std::collections::BTreeMap<_, _> = pairs.into_iter().collect();
            let (materialization, report) = store
                .scope(&vm)
                .unwrap()
                .materialize_beam_key_order()
                .unwrap();
            let actual: Vec<_> = materialization
                .rows()
                .iter()
                .map(|(key, value)| {
                    (
                        key.as_inline().unwrap().as_small().unwrap(),
                        value.as_inline().unwrap().as_small().unwrap(),
                    )
                })
                .collect();
            prop_assert_eq!(actual, model.into_iter().collect::<Vec<_>>());
            let comparison_bound = if report.len < 2 {
                0
            } else {
                report.len * usize::try_from(report.len.next_power_of_two().ilog2()).unwrap()
            };
            prop_assert!(usize::try_from(report.key_comparisons).unwrap() <= comparison_bound);
            prop_assert_eq!(report.root_clone_operations, u64::try_from(report.len * 2).unwrap());
            prop_assert_eq!(report.key_root_clone_operations, u64::try_from(report.len).unwrap());
            prop_assert_eq!(report.value_root_clone_operations, u64::try_from(report.len).unwrap());
        }

        #[test]
        fn property_exact_store_compare_matches_current_term(
            left_pairs in prop::collection::vec((-100_i64..100, -100_i64..100), 0..64),
            right_pairs in prop::collection::vec((-100_i64..100, -100_i64..100), 0..64),
        ) {
            let vm = VmIdentityDomain::new();
            let left = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                left_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap();
            let right = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                right_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap();
            let current_left = Term::map_from_pairs(
                left_pairs.into_iter().map(|(key, value)| {
                    (Term::int(key), Term::int(value))
                }).collect(),
            );
            let current_right = Term::map_from_pairs(
                right_pairs.into_iter().map(|(key, value)| {
                    (Term::int(key), Term::int(value))
                }).collect(),
            );
            let (actual, report) = left.scope(&vm).unwrap()
                .compare_store_exact(&right).unwrap();
            prop_assert_eq!(actual, current_left.cmp(&current_right));
            prop_assert_eq!(
                right.scope(&vm).unwrap().compare_store_exact(&left).unwrap().0,
                actual.reverse()
            );
            prop_assert_eq!(report.root_clone_operations, 0);
            prop_assert_eq!(report.owner_clone_operations, 0);
        }

        #[test]
        fn property_last_wins_matches_btree_model(
            pairs in prop::collection::vec((-1000_i64..1000, -1000_i64..1000), 0..200)
        ) {
            let vm = VmIdentityDomain::new();
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                vm.clone(),
                pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            ).unwrap();
            let model: std::collections::BTreeMap<_, _> = pairs.into_iter().collect();
            prop_assert_eq!(store.len(), model.len());
            for (key, value) in model {
                let found = store.scope(&vm).unwrap().get(&small(key)).unwrap().0.unwrap();
                prop_assert_eq!(found.value().as_inline().unwrap().as_small(), Some(value));
            }
        }

        #[test]
        fn property_compound_lists_are_representation_neutral_keys(
            values in prop::collection::vec(-10_000_i64..10_000, 1..64)
        ) {
            let domains = TestDomains::new();
            let (stored_key, _) = domains.proper_list(&values);
            let (query_key, _) = domains.proper_list(&values);
            let routing = FixedMapKeyState;
            prop_assert!(semantic_equal(&stored_key, &query_key).unwrap().0);
            prop_assert_eq!(
                semantic_hash(&routing, &stored_key).unwrap().0,
                semantic_hash(&routing, &query_key).unwrap().0
            );
            let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
                .scope(&domains.vm)
                .unwrap()
                .put(stored_key, small(1))
                .unwrap()
                .store;
            prop_assert!(
                store
                    .scope(&domains.vm)
                    .unwrap()
                    .get(&query_key)
                    .unwrap()
                    .0
                .is_some()
            );
        }

        #[test]
        fn property_boxed_numeric_semantics_match_current_term(
            integer in any::<i64>().prop_filter(
                "integer must require the boxed i61 form",
                |value| !(-(1_i64 << 60)..=((1_i64 << 60) - 1)).contains(value),
            ),
            float_bits in any::<u64>().prop_filter(
                "float must be a valid finite BEAM value",
                |bits| f64::from_bits(*bits).is_finite(),
            ),
        ) {
            let domains = TestDomains::new();
            let routing = FixedMapKeyState;
            let big = NumBigInt::from(integer);
            let current_big = Term::bigint(big.clone());
            let current_big_source = CurrentTermSemanticSource { root: &current_big };
            let independent_big = IndependentSemanticSource {
                nodes: vec![IndependentNode::BigInt(big.clone())],
                root: 0,
            };
            let (fragment_big, _) = domains.boxed_bigint(&big);
            let fragment_big_source =
                PersistentRootSemanticSource::new(&fragment_big).unwrap();
            prop_assert!(
                exact_semantic_equal(&current_big_source, &independent_big)
                    .unwrap()
                    .0
            );
            prop_assert!(
                exact_semantic_equal(&fragment_big_source, &independent_big)
                    .unwrap()
                    .0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &current_big_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_big).unwrap().0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &fragment_big_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_big).unwrap().0
            );

            let float = f64::from_bits(float_bits);
            let current_float = Term::float(float);
            let current_float_source = CurrentTermSemanticSource { root: &current_float };
            let independent_float = IndependentSemanticSource {
                nodes: vec![IndependentNode::Float(float)],
                root: 0,
            };
            let (fragment_float, _) = domains.boxed_float(float);
            let fragment_float_source =
                PersistentRootSemanticSource::new(&fragment_float).unwrap();
            prop_assert!(
                exact_semantic_equal(&current_float_source, &independent_float)
                    .unwrap()
                    .0
            );
            prop_assert!(
                exact_semantic_equal(&fragment_float_source, &independent_float)
                    .unwrap()
                    .0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &current_float_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_float).unwrap().0
            );
            prop_assert_eq!(
                exact_semantic_hash(&routing, &fragment_float_source).unwrap().0,
                exact_semantic_hash(&routing, &independent_float).unwrap().0
            );
        }
    }

    #[test]
    fn persistent_map_miri_path_copy_fault_and_terminal_matrix() {
        let domains = TestDomains::new();
        let (key, key_probe) = domains.proper_list(&[1, 2, 3]);
        let (value, value_probe) = domains.dag_tuple(true);
        let first = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(key, value)
            .unwrap()
            .store;
        let observation = first.observe().unwrap();
        assert_eq!(observation.fragment_backing_arc_edges, 2);
        let clone = first.clone();
        let (replacement, replacement_probe) = domains.improper_list(4, 5);
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        assert_eq!(
            first
                .scope(&domains.vm)
                .unwrap()
                .put(small(9), replacement)
                .err()
                .unwrap()
                .cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert!(replacement_probe.upgrade().is_none());
        drop(first);
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop(clone);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());

        let empty = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
        let (faulted_record, faulted_probe) = domains.native_record_dag(true);
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        assert_eq!(
            empty
                .scope(&domains.vm)
                .unwrap()
                .put(faulted_record, small(1))
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert!(empty.is_empty());
        assert!(faulted_probe.upgrade().is_none());

        let (record_key, record_key_probe) = domains.native_record_dag(false);
        let (record_value, record_value_probe) = domains.native_record_of_smalls(
            "miri_record_module",
            "miri_record_name",
            false,
            &[("field", 9)],
        );
        let record_store = empty
            .scope(&domains.vm)
            .unwrap()
            .put(record_key, record_value)
            .unwrap()
            .store;
        let record_clone = record_store.clone();
        drop(record_store);
        assert!(record_key_probe.upgrade().is_some());
        assert!(record_value_probe.upgrade().is_some());
        drop(record_clone);
        assert!(record_key_probe.upgrade().is_none());
        assert!(record_value_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_binary_miri_fault_and_retirement_matrix() {
        let domains = TestDomains::new();
        let bytes = (0_u8..65).collect::<Vec<_>>();
        let (key, key_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(bytes.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(key, small(1))],
        )
        .unwrap();
        let retained = store.clone();
        let (replacement, replacement_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(bytes.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let failure = store
            .scope(&domains.vm)
            .unwrap()
            .put(replacement, small(2))
            .err()
            .unwrap();
        assert_eq!(
            failure.cause(),
            &PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        let (_, replacement, value) = failure.into_parts();
        assert_eq!(store.external_lease_observation().unwrap().lease_count, 1);
        assert!(replacement_probe.upgrade().is_some());
        drop((replacement, value));
        assert!(replacement_probe.upgrade().is_none());

        let (replacement, replacement_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(bytes.clone())),
            ObjectKind::Binary,
            520,
            0,
        );
        let updated = store
            .scope(&domains.vm)
            .unwrap()
            .put(replacement, small(3))
            .unwrap();
        let PersistentMapMutation {
            store: updated_store,
            previous,
            unused,
            ..
        } = updated;
        assert!(previous.is_some());
        assert!(unused.is_none());
        drop((store, previous));
        assert!(key_probe.upgrade().is_some());
        drop(retained);
        assert!(key_probe.upgrade().is_none());

        let (query, query_probe) = domains.leased_binary(
            BinaryStorage::ordinary(Arc::from(bytes)),
            ObjectKind::Binary,
            520,
            0,
        );
        let removed = updated_store
            .scope(&domains.vm)
            .unwrap()
            .remove(&query)
            .unwrap();
        assert!(removed.report.removed);
        let PersistentMapMutation {
            store: empty,
            removed,
            ..
        } = removed;
        assert!(empty.is_empty());
        drop((query, updated_store));
        assert!(query_probe.upgrade().is_none());
        assert!(replacement_probe.upgrade().is_some());
        drop(removed);
        assert!(replacement_probe.upgrade().is_none());
        drop(empty);
    }

    #[test]
    fn persistent_map_ordered_materialization_miri_lifecycle_and_fault_matrix() {
        let domains = TestDomains::new();
        let (key, key_probe) = domains.nested_native_record();
        let (value, value_probe) = domains.native_record_dag(true);
        let store =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), vec![(key, value)])
                .unwrap();

        arm_fault(PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal: 2 });
        let reserve_error = match store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
        {
            Ok(_) => panic!("Miri reserve fault must reject"),
            Err(error) => error,
        };
        assert_eq!(
            reserve_error,
            PersistentMapRejection::FaultInjected(
                PersistentMapFault::BeforeOrderedMaterializationReserve { ordinal: 2 }
            )
        );
        arm_fault(PersistentMapFault::AfterOrderedMaterializationRootClone { cloned: 2 });
        let clone_error = match store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
        {
            Ok(_) => panic!("Miri clone fault must reject"),
            Err(error) => error,
        };
        assert_eq!(
            clone_error,
            PersistentMapRejection::FaultInjected(
                PersistentMapFault::AfterOrderedMaterializationRootClone { cloned: 2 }
            )
        );
        assert_eq!(key_probe.strong_count(), 1);
        assert_eq!(value_probe.strong_count(), 1);

        let (materialization, report) = store
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(report.root_clone_operations, 2);
        drop(store);
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop(materialization);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_exact_compare_miri_fault_and_retirement_matrix() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let first = counted_resource(Arc::clone(&drops));
        let second = counted_resource(Arc::clone(&drops));
        let (left_first, left_first_probe) = domains.resource(first.clone());
        let (left_second, left_second_probe) = domains.resource(second.clone());
        let (right_first, right_first_probe) = domains.resource(first.clone());
        let (right_second, right_second_probe) = domains.resource(second.clone());
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(left_second, small(2)), (left_first, small(1))],
        )
        .unwrap();
        let right = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(right_first, small(1)), (right_second, small(2))],
        )
        .unwrap();
        let first_edges = first.strong_count();
        let second_edges = second.strong_count();

        let fault = PersistentMapFault::BeforeExactCompareSemantic {
            stage: PersistentMapExactCompareSemanticStage::Keys,
        };
        arm_fault(fault);
        assert_eq!(
            left.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&right)
                .unwrap_err(),
            PersistentMapRejection::FaultInjected(fault)
        );
        assert_eq!(first.strong_count(), first_edges);
        assert_eq!(second.strong_count(), second_edges);
        assert_eq!(
            left.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&right)
                .unwrap()
                .0,
            Ordering::Equal
        );
        assert_eq!(first.strong_count(), first_edges);
        assert_eq!(second.strong_count(), second_edges);
        drop((left, right));
        for probe in [
            left_first_probe,
            left_second_probe,
            right_first_probe,
            right_second_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
        drop((first, second));
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 2);
    }

    #[test]
    fn persistent_map_exact_compare_never_invokes_hostile_resource_drop() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = hostile_resource(Arc::clone(&drops));
        let left_root = domains.resource(resource.clone()).0;
        let right_root = domains.resource(resource.clone()).0;
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(left_root, small(1))],
        )
        .unwrap();
        let right = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(right_root, small(1))],
        )
        .unwrap();
        drop(resource);
        assert_eq!(
            left.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&right)
                .unwrap()
                .0,
            Ordering::Equal
        );
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
        drop(left);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
        drop(right);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_exact_compare_matches_current_term_and_is_scope_bound() {
        let vm = VmIdentityDomain::new();
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(2), small(20)), (small(1), small(10))],
        )
        .unwrap();
        let right = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(1), small(10)), (small(2), small(21))],
        )
        .unwrap();
        let current_left = Term::map_from_pairs(vec![
            (Term::int(2), Term::int(20)),
            (Term::int(1), Term::int(10)),
        ]);
        let current_right = Term::map_from_pairs(vec![
            (Term::int(1), Term::int(10)),
            (Term::int(2), Term::int(21)),
        ]);

        let (ordering, _report) = left
            .scope(&vm)
            .unwrap()
            .compare_store_exact(&right)
            .unwrap();
        assert_eq!(ordering, current_left.cmp(&current_right));

        // This dynamic-HAMT fixture compares size, then its current semantic
        // key sequence, then corresponding values. Small integers avoid OTP's
        // exact-mode flat-map atom-index shortcut, so this independent model
        // pins that leg without sharing the production semantic workspace.
        let independent = {
            let left: std::collections::BTreeMap<_, _> =
                [(2_i64, 20_i64), (1, 10)].into_iter().collect();
            let right: std::collections::BTreeMap<_, _> =
                [(1_i64, 10_i64), (2, 21)].into_iter().collect();
            left.len()
                .cmp(&right.len())
                .then_with(|| left.keys().cmp(right.keys()))
                .then_with(|| left.values().cmp(right.values()))
        };
        assert_eq!(ordering, independent);
    }

    #[test]
    fn persistent_map_exact_compare_matches_all_admitted_current_term_sources() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let resource_edges = resource.strong_count();
        let (left_rows, left_terms, left_probes) = exact_compare_admitted_rows(&domains, &resource);
        let (mut right_rows, right_terms, right_probes) =
            exact_compare_admitted_rows(&domains, &resource);
        right_rows.reverse();
        let current_left = Term::map_from_pairs(left_terms);
        let current_right = Term::map_from_pairs(right_terms);
        let left =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), left_rows).unwrap();
        let right =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), right_rows).unwrap();
        let stored_resource_edges = resource.strong_count();

        let (ordering, report) = left
            .scope(&domains.vm)
            .unwrap()
            .compare_store_exact(&right)
            .unwrap();
        assert_eq!(ordering, Ordering::Equal);
        assert_eq!(ordering, current_left.cmp(&current_right));
        assert_eq!(report.key_comparisons, left.len() as u64);
        assert_eq!(report.value_comparisons, left.len() as u64);
        assert_eq!(resource.strong_count(), stored_resource_edges);
        assert_eq!(report.root_clone_operations, 0);
        assert_eq!(report.owner_clone_operations, 0);
        drop((left, right, current_left, current_right));
        assert!(
            left_probes
                .iter()
                .chain(&right_probes)
                .all(|probe| probe.upgrade().is_none())
        );
        assert_eq!(resource.strong_count(), resource_edges);
        drop(resource);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_exact_compare_size_key_value_and_accounting_are_exact() {
        let vm = VmIdentityDomain::new();
        let empty = PersistentMapStore::new_hamt_dynamic(vm.clone());
        let one =
            PersistentMapStore::from_hamt_pairs_last_wins(vm.clone(), vec![(small(1), small(100))])
                .unwrap();
        let (size_ordering, size_report) =
            empty.scope(&vm).unwrap().compare_store_exact(&one).unwrap();
        assert_eq!(size_ordering, Ordering::Less);
        assert_eq!(size_report.left_len, 0);
        assert_eq!(size_report.right_len, 1);
        assert_eq!(size_report.transient_known_payload_bytes, 0);
        assert_eq!(size_report.known_simultaneous_peak_payload_bytes, 0);
        assert_eq!(size_report.key_comparisons, 0);
        assert_eq!(size_report.value_comparisons, 0);

        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(3), small(-100)), (small(1), small(100))],
        )
        .unwrap();
        let right_key = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(4), small(-100)), (small(1), small(-100))],
        )
        .unwrap();
        let (key_ordering, key_report) = left
            .scope(&vm)
            .unwrap()
            .compare_store_exact(&right_key)
            .unwrap();
        assert_eq!(key_ordering, Ordering::Less);
        assert_eq!(key_report.key_comparisons, 2);
        assert_eq!(key_report.value_comparisons, 0);

        let right_value = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            vec![(small(3), small(-99)), (small(1), small(100))],
        )
        .unwrap();
        let (value_ordering, report) = left
            .scope(&vm)
            .unwrap()
            .compare_store_exact(&right_value)
            .unwrap();
        assert_eq!(value_ordering, Ordering::Less);
        assert_eq!(report.key_comparisons, 2);
        assert_eq!(report.value_comparisons, 2);
        assert!(report.left_order_comparisons > 0);
        assert!(report.right_order_comparisons > 0);
        assert!(report.left_entry_ref_capacity >= report.left_len);
        assert!(report.left_order_capacity >= report.left_len);
        assert!(report.right_entry_ref_capacity >= report.right_len);
        assert!(report.right_order_capacity >= report.right_len);
        assert!(report.shared_sort_scratch_capacity >= report.left_len);
        let expected_payload = payload_bytes(
            report.left_entry_ref_capacity,
            size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
        )
        .unwrap()
        .checked_add(payload_bytes(report.left_order_capacity, size_of::<usize>()).unwrap())
        .unwrap()
        .checked_add(
            payload_bytes(
                report.right_entry_ref_capacity,
                size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
            )
            .unwrap(),
        )
        .unwrap()
        .checked_add(payload_bytes(report.right_order_capacity, size_of::<usize>()).unwrap())
        .unwrap()
        .checked_add(
            payload_bytes(report.shared_sort_scratch_capacity, size_of::<usize>()).unwrap(),
        )
        .unwrap()
        .checked_add(report.semantic_work.scratch_peak_known_payload_bytes)
        .unwrap();
        assert_eq!(report.transient_known_payload_bytes, expected_payload);
        assert_eq!(
            report.known_simultaneous_peak_payload_bytes,
            expected_payload
        );
        assert_eq!(report.retained_known_payload_bytes, 0);
        assert_eq!(report.retained_root_slots, 0);
        assert_eq!(report.retained_store_edges, 0);
        assert_eq!(report.retained_vm_edges, 0);
        assert_eq!(report.root_clone_operations, 0);
        assert_eq!(report.owner_clone_operations, 0);
        assert_eq!(report.allocator_header_bytes, None);
        assert_eq!(report.hash_table_bucket_bytes, None);
        assert_eq!(report.rss_bytes, None);
    }

    #[test]
    fn persistent_map_exact_compare_faults_preserve_stores_and_owner_edges() {
        let domains = TestDomains::new();
        let (left_key, left_key_probe) = domains.proper_list(&[1, 2, 3]);
        let (left_value, left_value_probe) = domains.native_record_dag(true);
        let (right_key, right_key_probe) = domains.proper_list(&[1, 2, 3]);
        let (right_value, right_value_probe) = domains.native_record_dag(false);
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(left_key, left_value), (small(9), small(90))],
        )
        .unwrap();
        let right = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(right_key, right_value), (small(9), small(90))],
        )
        .unwrap();
        let probes = [
            left_key_probe,
            left_value_probe,
            right_key_probe,
            right_value_probe,
        ];
        let left_observation = left.observe().unwrap();
        let right_observation = right.observe().unwrap();
        let mut left_cursor = left.cursor().unwrap();
        let mut right_cursor = right.cursor().unwrap();

        for ordinal in 0..5 {
            let fault = PersistentMapFault::BeforeExactCompareReserve { ordinal };
            arm_fault(fault);
            assert_eq!(
                left.scope(&domains.vm)
                    .unwrap()
                    .compare_store_exact(&right)
                    .unwrap_err(),
                PersistentMapRejection::FaultInjected(fault)
            );
            assert!(probes.iter().all(|probe| probe.strong_count() == 1));
        }
        for stage in [
            PersistentMapExactCompareSemanticStage::LeftOrder,
            PersistentMapExactCompareSemanticStage::RightOrder,
            PersistentMapExactCompareSemanticStage::Keys,
            PersistentMapExactCompareSemanticStage::Values,
        ] {
            let fault = PersistentMapFault::BeforeExactCompareSemantic { stage };
            arm_fault(fault);
            assert_eq!(
                left.scope(&domains.vm)
                    .unwrap()
                    .compare_store_exact(&right)
                    .unwrap_err(),
                PersistentMapRejection::FaultInjected(fault)
            );
            assert!(probes.iter().all(|probe| probe.strong_count() == 1));
        }
        arm_semantic_reserve_fault(0);
        assert!(matches!(
            left.scope(&domains.vm).unwrap().compare_store_exact(&right),
            Err(PersistentMapRejection::Storage { .. })
        ));
        assert_eq!(clear_semantic_reserve_fault(), (false, 1));

        assert_eq!(left.observe().unwrap(), left_observation);
        assert_eq!(right.observe().unwrap(), right_observation);
        while left_cursor.current().is_some() {
            left_cursor.advance().unwrap();
        }
        while right_cursor.current().is_some() {
            right_cursor.advance().unwrap();
        }
        drop((left_cursor, right_cursor, left, right));
        assert!(probes.iter().all(|probe| probe.upgrade().is_none()));
    }

    #[test]
    fn persistent_map_exact_compare_foreign_and_size_precede_faultable_work() {
        let local = TestDomains::new();
        let foreign = TestDomains::new();
        let left = PersistentMapStore::from_hamt_pairs_last_wins(
            local.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let foreign_right = PersistentMapStore::from_hamt_pairs_last_wins(
            foreign.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let local_right = PersistentMapStore::from_hamt_pairs_last_wins(
            local.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let fault = PersistentMapFault::BeforeExactCompareReserve { ordinal: 0 };
        arm_fault(fault);
        assert_eq!(
            left.scope(&local.vm)
                .unwrap()
                .compare_store_exact(&foreign_right)
                .unwrap_err(),
            PersistentMapRejection::ForeignStoreScope
        );
        assert_eq!(
            left.scope(&local.vm)
                .unwrap()
                .compare_store_exact(&local_right)
                .unwrap_err(),
            PersistentMapRejection::FaultInjected(fault)
        );

        let shorter = PersistentMapStore::from_hamt_pairs_last_wins(
            local.vm.clone(),
            vec![(small(1), small(10))],
        )
        .unwrap();
        arm_fault(fault);
        assert_eq!(
            shorter
                .scope(&local.vm)
                .unwrap()
                .compare_store_exact(&local_right)
                .unwrap()
                .0,
            Ordering::Less
        );
        assert_eq!(
            left.scope(&local.vm)
                .unwrap()
                .compare_store_exact(&local_right)
                .unwrap_err(),
            PersistentMapRejection::FaultInjected(fault)
        );
    }

    #[test]
    fn persistent_map_exact_compare_ignores_routes_collisions_and_versions() {
        let vm = VmIdentityDomain::new();
        let normal = PersistentMapStore::from_hamt_pairs_last_wins(
            vm.clone(),
            (0..16)
                .rev()
                .map(|key| (small(key), small(100 - key)))
                .collect(),
        )
        .unwrap();
        let rows = (0..16)
            .map(|key| PreplannedRow::new(MapKeyHash64::from_raw(41), small(key), small(100 - key)))
            .collect();
        let mut workspace = PersistentSemanticWorkspace::default();
        let map = OtpHamtMap::build_preplanned(rows, &PersistentSemantics, &mut workspace)
            .unwrap_or_else(|_| panic!("forced exact-compare collision store must build"));
        let collision = PersistentMapStore {
            vm: vm.clone(),
            order_lineage: raw_hamt_order_lineage(),
            map,
        };
        assert_eq!(collision.observe().unwrap().maximum_collision_width, 16);
        assert_ne!(
            physical_small_values(&normal),
            physical_small_values(&collision)
        );
        assert_eq!(
            normal
                .scope(&vm)
                .unwrap()
                .compare_store_exact(&collision)
                .unwrap()
                .0,
            Ordering::Equal
        );

        let retained = normal.clone();
        let changed = normal
            .scope(&vm)
            .unwrap()
            .put(small(15), small(-1))
            .unwrap()
            .store;
        assert_eq!(
            changed
                .scope(&vm)
                .unwrap()
                .compare_store_exact(&collision)
                .unwrap()
                .0,
            Ordering::Less
        );
        assert_eq!(
            retained
                .scope(&vm)
                .unwrap()
                .compare_store_exact(&collision)
                .unwrap()
                .0,
            Ordering::Equal
        );
    }

    #[test]
    fn persistent_map_numeric_fragment_miri_faults_and_final_retirement_are_exact() {
        let domains = TestDomains::new();
        let integer = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(3_u8);
        {
            let fault = PersistentMapFault::BeforeKernelMutation;
            let store = PersistentMapStore::new_hamt_dynamic(domains.vm.clone());
            let (key, key_probe) = domains.boxed_bigint(&integer);
            let (value, value_probe) = domains.boxed_float(-0.0);
            arm_fault(fault);
            assert_eq!(
                store
                    .scope(&domains.vm)
                    .unwrap()
                    .put(key, value)
                    .err()
                    .unwrap(),
                PersistentMapRejection::FaultInjected(fault)
            );
            assert!(store.is_empty());
            assert!(key_probe.upgrade().is_none());
            assert!(value_probe.upgrade().is_none());
        }

        let base = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap();
        let (replacement, replacement_probe) = domains.boxed_bigint(&integer);
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .put(small(1), replacement)
                .err()
                .unwrap(),
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert_small(
            base.scope(&domains.vm)
                .unwrap()
                .get(&small(1))
                .unwrap()
                .0
                .unwrap()
                .value(),
            10,
        );
        assert!(replacement_probe.upgrade().is_none());

        let (key, key_probe) = domains.boxed_bigint(&integer);
        let (value, value_probe) = domains.boxed_float(-0.0);
        let first = PersistentMapStore::new_hamt_dynamic(domains.vm.clone())
            .scope(&domains.vm)
            .unwrap()
            .put(key, value)
            .unwrap()
            .store;
        assert_eq!(first.observe().unwrap().fragment_backing_arc_edges, 2);
        let clone = first.clone();
        let second = first
            .scope(&domains.vm)
            .unwrap()
            .put(small(9), small(90))
            .unwrap()
            .store;
        drop(first);
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop(clone);
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());
        drop(second);
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_nested_store_roots_match_current_term_and_drive_store_versions() {
        let domains = TestDomains::new();
        let make_chain = || {
            let key_leaf = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(2), small(20)), (small(1), small(10))],
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            let value_leaf = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(1), small(10)), (small(2), small(20))],
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            let middle = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(key_leaf, small(30)), (small(0), value_leaf)],
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            let outer_value = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(small(1), small(10)), (small(2), small(20))],
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            (middle, outer_value)
        };
        let leaf_term = Term::map_from_pairs(vec![
            (Term::int(1), Term::int(10)),
            (Term::int(2), Term::int(20)),
        ]);
        let middle_term = Term::map_from_pairs(vec![
            (leaf_term.clone(), Term::int(30)),
            (Term::int(0), leaf_term.clone()),
        ]);
        let current = Term::map_from_pairs(vec![(middle_term.clone(), leaf_term.clone())]);

        let (stored_key, stored_value) = make_chain();
        let base = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, stored_value)],
        )
        .unwrap();
        let (query, query_value) = make_chain();
        let found = base
            .scope(&domains.vm)
            .unwrap()
            .get(&query)
            .unwrap()
            .0
            .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.compare_roots(found.key(), &query).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace
                .compare_roots(found.value(), &query_value)
                .unwrap(),
            Ordering::Equal
        );

        let (peer_key, peer_value) = make_chain();
        let peer = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(peer_key, peer_value)],
        )
        .unwrap();
        assert_eq!(
            base.scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&peer)
                .unwrap()
                .0,
            current.cmp(&current)
        );

        let replacement_value = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(11))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let replacement_key_probe = query.clone();
        let updated = base
            .scope(&domains.vm)
            .unwrap()
            .put(query, replacement_value)
            .unwrap()
            .store;
        let updated_entry = updated
            .scope(&domains.vm)
            .unwrap()
            .get(&replacement_key_probe)
            .unwrap()
            .0
            .unwrap();
        assert!(updated_entry.key().same_storage(&replacement_key_probe));
        let replacement_term = Term::map_from_pairs(vec![(Term::int(1), Term::int(11))]);
        let updated_current = Term::map_from_pairs(vec![(middle_term, replacement_term)]);
        assert_eq!(
            updated
                .scope(&domains.vm)
                .unwrap()
                .compare_store_exact(&base)
                .unwrap()
                .0,
            updated_current.cmp(&current)
        );
        assert_eq!(
            workspace
                .compare_roots(
                    base.scope(&domains.vm)
                        .unwrap()
                        .get(&replacement_key_probe)
                        .unwrap()
                        .0
                        .unwrap()
                        .value(),
                    &query_value,
                )
                .unwrap(),
            Ordering::Equal
        );

        let (materialized, report) = updated
            .scope(&domains.vm)
            .unwrap()
            .materialize_beam_key_order()
            .unwrap();
        assert_eq!(materialized.len(), 1);
        assert_eq!(report.retained_nested_store_root_edges, 2);
        assert!(report.transitive_nested_store_count >= 3);
        assert!(report.transitive_nested_entry_count >= 4);
        assert!(report.transitive_nested_known_payload_bytes > 0);

        let removed = updated
            .scope(&domains.vm)
            .unwrap()
            .remove(&replacement_key_probe)
            .unwrap();
        assert!(removed.store.is_empty());
        assert!(removed.removed.is_some());
        assert_eq!(base.len(), 1);
    }

    #[test]
    fn persistent_map_nested_store_constructor_accepts_empty_and_returns_foreign_store() {
        let local = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let empty = PersistentMapStore::new_hamt_dynamic(local.clone())
            .into_nested_root(&local)
            .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        let peer = PersistentMapStore::new_hamt_dynamic(local.clone())
            .into_nested_root(&local)
            .unwrap();
        assert_eq!(
            workspace.compare_roots(&empty, &peer).unwrap(),
            Ordering::Equal
        );

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            local.clone(),
            vec![(small(1), small(10))],
        )
        .unwrap();
        let before = store.observe().unwrap();
        let error = match store.into_nested_root(&foreign) {
            Ok(_) => panic!("foreign nested root construction must reject"),
            Err(error) => error,
        };
        let returned = error.into_store();
        assert_eq!(returned.observe().unwrap(), before);
        assert_eq!(returned.len(), 1);
        assert!(returned.into_nested_root(&local).is_ok());
    }

    #[test]
    fn persistent_map_nested_store_order_and_representation_match_current_term() {
        let domains = TestDomains::new();
        let nested = |pairs: &[(i64, i64)]| {
            PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap()
        };
        let current = |pairs: &[(i64, i64)]| {
            Term::map_from_pairs(
                pairs
                    .iter()
                    .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                    .collect(),
            )
        };
        let mut workspace = PersistentSemanticWorkspace::default();

        let empty = nested(&[]);
        let one = nested(&[(1, 10)]);
        assert_eq!(
            workspace.compare_roots(&empty, &one).unwrap(),
            current(&[]).cmp(&current(&[(1, 10)]))
        );

        let keys_left = nested(&[(1, 100), (3, -100)]);
        let keys_right = nested(&[(1, -100), (4, 100)]);
        assert_eq!(
            workspace.compare_roots(&keys_left, &keys_right).unwrap(),
            current(&[(1, 100), (3, -100)]).cmp(&current(&[(1, -100), (4, 100)]))
        );
        assert_eq!(
            workspace.compare_roots(&keys_left, &keys_right).unwrap(),
            Ordering::Less
        );

        let values_left = nested(&[(1, 10), (2, 99)]);
        let values_right = nested(&[(1, 11), (2, -99)]);
        assert_eq!(
            workspace
                .compare_roots(&values_left, &values_right)
                .unwrap(),
            current(&[(1, 10), (2, 99)]).cmp(&current(&[(1, 11), (2, -99)]))
        );
        assert_eq!(
            workspace
                .compare_roots(&values_left, &values_right)
                .unwrap(),
            Ordering::Less
        );

        let normal = nested(&[(3, 30), (1, 10), (2, 20)]);
        let collision = forced_collision_store(
            &domains.vm,
            vec![
                (small(1), small(10)),
                (small(2), small(20)),
                (small(3), small(30)),
            ],
        )
        .into_nested_root(&domains.vm)
        .unwrap();
        assert_eq!(
            workspace.compare_roots(&normal, &collision).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &normal).unwrap(),
            workspace.hash_root(&FixedMapKeyState, &collision).unwrap()
        );

        let shared_leaf = nested(&[(7, 70)]);
        let shared = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), shared_leaf.clone()), (small(2), shared_leaf)],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let duplicated = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![
                (small(1), nested(&[(7, 70)])),
                (small(2), nested(&[(7, 70)])),
            ],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        assert_eq!(
            workspace.compare_roots(&shared, &duplicated).unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &shared).unwrap(),
            workspace.hash_root(&FixedMapKeyState, &duplicated).unwrap()
        );

        let map_rank = nested(&[(1, 10)]);
        let (record, record_probe) = domains.native_record_of_smalls(
            "nested_rank_module",
            "nested_rank_record",
            true,
            &[("field", 1)],
        );
        let current_record = native_record_term(
            "nested_rank_module",
            "nested_rank_record",
            true,
            &[("field", 1)],
        );
        assert_eq!(
            workspace.compare_roots(&record, &map_rank).unwrap(),
            current_record.cmp(&current(&[(1, 10)]))
        );
        assert_eq!(
            workspace.compare_roots(&map_rank, &nil()).unwrap(),
            current(&[(1, 10)]).cmp(&Term::nil())
        );
        drop(record);
        assert!(record_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_nested_store_census_dedupes_aliases_and_shared_hamt_allocations() {
        let domains = TestDomains::new();
        let alias = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let aliases = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), alias.clone()), (small(2), alias)],
        )
        .unwrap();
        let alias_observation = aliases.observe().unwrap();
        assert_eq!(alias_observation.store_count, 2);
        assert_eq!(alias_observation.nested_store_arc_edges, 2);
        assert_eq!(alias_observation.entry_allocations, 3);
        drop(aliases);

        let shared_payload = Arc::<[u8]>::from(vec![0x11; 65]);
        let first_storage = BinaryStorage::ordinary(Arc::clone(&shared_payload));
        let second_storage = BinaryStorage::ordinary(Arc::clone(&shared_payload));
        let (first_binary, first_probe) =
            domains.leased_binary(first_storage, ObjectKind::Binary, 520, 0);
        let (second_binary, second_probe) =
            domains.leased_binary(second_storage, ObjectKind::Binary, 520, 0);
        drop(shared_payload);
        let mut base_pairs = Vec::new();
        base_pairs.push((small(0), first_binary));
        base_pairs.extend((1_i64..64).map(|value| (small(value), small(value * 10))));
        let base =
            PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), base_pairs).unwrap();
        let base_physical_event_visits = base.map.physical_events().count();
        let changed = base
            .scope(&domains.vm)
            .unwrap()
            .put(small(64), second_binary)
            .unwrap()
            .store;
        let changed_physical_event_visits = changed.map.physical_events().count();
        let base_root = base.into_nested_root(&domains.vm).unwrap();
        let changed_root = changed.into_nested_root(&domains.vm).unwrap();
        let outer = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), base_root), (small(2), changed_root)],
        )
        .unwrap();
        let outer_physical_event_visits = outer.map.physical_events().count();
        let census = outer.external_lease_census().unwrap();
        assert_eq!(census.physical.store_count, 3);
        assert_eq!(census.physical.nested_store_arc_edges, 2);
        assert_eq!(census.physical.unique_fragment_backings, 2);
        assert_eq!(census.physical.entries, 131);
        assert_eq!(census.physical.entry_allocations, 67);
        assert!(census.physical.skipped_hamt_containers > 0);
        assert_eq!(
            census.physical.physical_event_visits,
            census.scratch.physical_event_visits
        );
        assert_eq!(
            census.physical.skipped_hamt_containers,
            census.scratch.skipped_hamt_containers
        );
        assert!(
            census.physical.physical_event_visits
                < base_physical_event_visits
                    + changed_physical_event_visits
                    + outer_physical_event_visits,
            "shared HAMT containers must be skipped rather than retraversed"
        );
        assert_eq!(census.observation.lease_count, 2);
        assert_eq!(
            census.observation.retained_words,
            (65 / size_of::<u64>()) * 2
        );
        assert_eq!(census.scratch, census.physical.census_scratch_report());
        assert_eq!(census.scratch.physical_event_walker_inline_bytes, 832);
        assert_eq!(
            census.scratch.census_control_inline_bytes,
            size_of::<HashSet<PersistentNestedStoreIdentity>>()
                + size_of::<HashSet<super::super::UniqueFragmentIdentity>>()
                + size_of::<HashSet<OtpHamtAllocationIdentity>>()
                + size_of::<Vec<&'static PersistentMapStore>>()
        );
        let expected_payload = payload_bytes(
            census.scratch.store_identity_capacity,
            size_of::<PersistentNestedStoreIdentity>(),
        )
        .unwrap()
        .checked_add(
            payload_bytes(
                census.scratch.fragment_identity_capacity,
                size_of::<super::super::UniqueFragmentIdentity>(),
            )
            .unwrap(),
        )
        .and_then(|bytes| {
            bytes.checked_add(
                payload_bytes(
                    census.scratch.hamt_identity_capacity,
                    size_of::<OtpHamtAllocationIdentity>(),
                )
                .ok()?,
            )
        })
        .and_then(|bytes| {
            bytes.checked_add(
                payload_bytes(
                    census.scratch.store_worklist_capacity,
                    size_of::<&PersistentMapStore>(),
                )
                .ok()?,
            )
        })
        .unwrap();
        assert_eq!(census.scratch.known_payload_bytes, expected_payload);
        assert_eq!(census.scratch.hash_table_bucket_bytes, None);
        assert_eq!(census.scratch.allocator_header_bytes, None);
        assert_eq!(census.scratch.rss_bytes, None);
        drop(outer);
        assert!(first_probe.upgrade().is_none());
        assert!(second_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_nested_store_miri_fault_census_and_retirement_matrix() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let (leaf, leaf_probe) = domains.resource(resource.clone());
        let stored_key = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), leaf), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, small(90))],
        )
        .unwrap();
        let (query_leaf, query_probe) = domains.resource(resource.clone());
        let query = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), query_leaf), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let (mutation_leaf, mutation_key_probe) = domains.resource(resource.clone());
        let mutation_key = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), mutation_leaf), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let mutation_key_identity = mutation_key
            .nested_store_edge()
            .expect("mutation key is a nested Store")
            .identity();
        let (candidate_leaf, candidate_probe) = domains.tuple_of_smalls(&[7, 8, 9]);
        let candidate = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(7), candidate_leaf)],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let candidate_identity = candidate
            .nested_store_edge()
            .expect("mutation value is a nested Store")
            .identity();
        drop(resource);
        let before = store.observe().unwrap();
        let baseline_census = store.external_lease_census().unwrap();
        assert!(baseline_census.scratch.reserve_attempts > 0);

        for ordinal in 0..baseline_census.scratch.reserve_attempts {
            let fault = PersistentMapFault::BeforeTransitiveCensusReserve { ordinal };
            arm_fault(fault);
            assert_eq!(
                store.external_lease_census().unwrap_err(),
                PersistentMapRejection::FaultInjected(fault)
            );
            assert_eq!(store.observe().unwrap(), before);
            assert!(leaf_probe.upgrade().is_some());
            assert!(query_probe.upgrade().is_some());
        }

        arm_semantic_reserve_fault(usize::MAX);
        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .is_some()
        );
        let (still_armed, semantic_attempts) = clear_semantic_reserve_fault();
        assert!(still_armed);
        assert!(semantic_attempts > 0);
        for ordinal in 0..semantic_attempts {
            arm_semantic_reserve_fault(ordinal);
            assert!(matches!(
                store.scope(&domains.vm).unwrap().get(&query),
                Err(PersistentMapRejection::Storage { .. })
            ));
            assert!(!clear_semantic_reserve_fault().0);
            assert_eq!(store.observe().unwrap(), before);
            assert!(leaf_probe.upgrade().is_some());
            assert!(query_probe.upgrade().is_some());
        }

        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let error = store
            .scope(&domains.vm)
            .unwrap()
            .put(mutation_key, candidate)
            .err()
            .expect("faulted nested mutation must return its roots");
        let (cause, returned_key, returned_value) = error.into_parts();
        assert_eq!(
            cause,
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert_eq!(store.observe().unwrap(), before);
        assert!(
            returned_key
                .nested_store_edge()
                .expect("returned mutation key stays nested")
                .identity()
                == mutation_key_identity
        );
        assert!(
            returned_value
                .nested_store_edge()
                .expect("returned mutation value stays nested")
                .identity()
                == candidate_identity
        );
        assert!(mutation_key_probe.upgrade().is_some());
        assert!(candidate_probe.upgrade().is_some());
        drop((returned_key, returned_value));
        assert!(mutation_key_probe.upgrade().is_none());
        assert!(candidate_probe.upgrade().is_none());
        assert_eq!(store.observe().unwrap(), before);

        assert!(
            store
                .scope(&domains.vm)
                .unwrap()
                .get(&query)
                .unwrap()
                .0
                .is_some()
        );
        drop((query, store));
        assert!(leaf_probe.upgrade().is_none());
        assert!(query_probe.upgrade().is_none());
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_nested_store_terminal_is_stack_bounded_and_dag_safe() {
        const DEPTH: usize = 10_000;

        let domains = TestDomains::new();
        let integer = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(91_u8);
        let (leaf, leaf_probe) = domains.boxed_bigint(&integer);
        let mut chain = terminal_store_with_value(&domains.vm, leaf);
        for _ in 0..DEPTH {
            let nested = chain.into_nested_root(&domains.vm).unwrap();
            chain = terminal_store_with_value(&domains.vm, nested);
        }
        std::thread::Builder::new()
            .name("persistent-map-nested-terminal".into())
            .stack_size(64 * 1024)
            .spawn(move || drop(chain))
            .unwrap()
            .join()
            .unwrap();
        assert!(leaf_probe.upgrade().is_none());

        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let (leaf, probe) = domains.resource(resource.clone());
        let nested = terminal_store_with_value(&domains.vm, leaf)
            .into_nested_root(&domains.vm)
            .unwrap();
        let shared = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), nested.clone()), (small(2), nested)],
        )
        .unwrap();
        let old = shared.clone();
        let new = shared
            .scope(&domains.vm)
            .unwrap()
            .put(small(3), small(30))
            .unwrap()
            .store;
        drop(resource);
        drop(shared);
        assert!(probe.upgrade().is_some());
        drop(old);
        assert!(probe.upgrade().is_some());
        drop(new);
        assert!(probe.upgrade().is_none());
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_nested_store_semantics_are_stack_bounded_at_ten_thousand_maps() {
        const DEPTH: usize = 10_000;

        let domains = TestDomains::new();
        let mut left = terminal_store_with_sorted_pair(&domains.vm, small(91));
        let mut right = terminal_store_with_sorted_pair(&domains.vm, small(91));
        for _ in 0..DEPTH {
            left = terminal_store_with_sorted_pair(
                &domains.vm,
                left.into_nested_root(&domains.vm).unwrap(),
            );
            right = terminal_store_with_sorted_pair(
                &domains.vm,
                right.into_nested_root(&domains.vm).unwrap(),
            );
        }
        let vm = domains.vm.clone();
        std::thread::Builder::new()
            .name("persistent-map-nested-semantics".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let left = left.into_nested_root(&vm).unwrap();
                let right = right.into_nested_root(&vm).unwrap();
                let mut workspace = PersistentSemanticWorkspace::default();
                let left_hash = workspace.hash_root(&FixedMapKeyState, &left).unwrap();
                let right_hash = workspace.hash_root(&FixedMapKeyState, &right).unwrap();
                assert_eq!(left_hash, right_hash);
                assert_eq!(
                    workspace.compare_roots(&left, &right).unwrap(),
                    Ordering::Equal
                );
                let work = workspace.work();
                assert!(
                    work.exact_comparisons >= u64::try_from(DEPTH).unwrap(),
                    "every two-entry nested map must enter the iterative key sort"
                );
                assert!(work.nested_store_edge_capacity >= u64::try_from(DEPTH).unwrap());
                assert!(work.nested_entry_checkpoint_capacity >= u64::try_from(DEPTH * 2).unwrap());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn lexical_atom_map_scalar_is_bounded_and_distinguishes_value_families() {
        enum ScalarValue {
            Atom(Atom),
            Small(i64),
            Other,
        }

        struct AtomMapSource {
            rows: Vec<(Atom, ScalarValue)>,
        }

        impl ExactMapKeySemanticSource for AtomMapSource {
            type Object = ();

            fn root_value(
                &self,
            ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
                Ok(SemanticValue::Object(()))
            }

            fn object_header(
                &self,
                (): Self::Object,
            ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
                Ok(SemanticObjectHeader::Map {
                    pair_count: self.rows.len(),
                    field_count: self.rows.len() * 2,
                })
            }

            fn native_record_field_name(
                &self,
                (): Self::Object,
                _index: usize,
            ) -> Result<&str, PersistentMapRejection> {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }

            fn object_field_value(
                &self,
                (): Self::Object,
                index: usize,
            ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
                if index < self.rows.len() {
                    return Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                        self.rows[index].0.as_str(),
                    )));
                }
                match &self.rows[index - self.rows.len()].1 {
                    ScalarValue::Atom(value) => {
                        Ok(SemanticValue::Scalar(SemanticScalar::Atom(value.as_str())))
                    }
                    ScalarValue::Small(value) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                        CanonicalSmall::new(*value)?,
                    ))),
                    ScalarValue::Other => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
                }
            }
        }

        let source = AtomMapSource {
            rows: vec![
                (
                    Atom::known("name_domain"),
                    ScalarValue::Atom(Atom::known("shortnames")),
                ),
                (Atom::known("net_ticktime"), ScalarValue::Small(11)),
                (Atom::known("hidden"), ScalarValue::Other),
            ],
        };
        assert_eq!(
            lexical_atom_map_scalar(&source, "name_domain", 3).unwrap(),
            Some((Some(Atom::known("shortnames")), None))
        );
        assert_eq!(
            lexical_atom_map_scalar(&source, "net_ticktime", 3).unwrap(),
            Some((None, Some(11)))
        );
        assert_eq!(
            lexical_atom_map_scalar(&source, "hidden", 3).unwrap(),
            Some((None, None))
        );
        assert_eq!(
            lexical_atom_map_scalar(&source, "missing", 3).unwrap(),
            None
        );
        assert_eq!(
            lexical_atom_map_scalar(&source, "name_domain", 2).unwrap(),
            None
        );
    }

    #[test]
    fn persistent_map_nested_store_concurrent_final_edges_retire_once() {
        let domains = TestDomains::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(Arc::clone(&drops));
        let (leaf, probe) = domains.resource(resource.clone());
        let nested = terminal_store_with_value(&domains.vm, leaf)
            .into_nested_root(&domains.vm)
            .unwrap();
        let left = terminal_store_with_value(&domains.vm, nested.clone());
        let right = terminal_store_with_value(&domains.vm, nested);
        drop(resource);

        let barrier = Arc::new(Barrier::new(3));
        let left_barrier = Arc::clone(&barrier);
        let left = std::thread::spawn(move || {
            left_barrier.wait();
            drop(left);
        });
        let right_barrier = Arc::clone(&barrier);
        let right = std::thread::spawn(move || {
            right_barrier.wait();
            drop(right);
        });
        barrier.wait();
        left.join().unwrap();
        right.join().unwrap();
        assert!(probe.upgrade().is_none());
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn persistent_map_fragment_fun_chain_is_iterative_on_small_stack() {
        const DEPTH: usize = 10_000;
        let domains = TestDomains::new();
        let (left, left_probe) = domains.nested_fun_chain(DEPTH);
        let (right, right_probe) = domains.nested_fun_chain(DEPTH);
        std::thread::Builder::new()
            .name("persistent-map-fragment-fun-semantics".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut workspace = PersistentSemanticWorkspace::default();
                let left_hash = workspace.hash_root(&FixedMapKeyState, &left).unwrap();
                let right_hash = workspace.hash_root(&FixedMapKeyState, &right).unwrap();
                assert_eq!(left_hash, right_hash);
                assert_eq!(
                    workspace.compare_roots(&left, &right).unwrap(),
                    Ordering::Equal
                );
                let work = workspace.work();
                assert!(work.object_visits >= u64::try_from(DEPTH).unwrap());
                assert!(work.field_visits >= u64::try_from(DEPTH).unwrap());
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(left_probe.upgrade().is_none());
        assert!(right_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_fragment_maps_match_current_term_and_direct_nested_store() {
        let domains = TestDomains::new();
        for pairs in [
            Vec::<(i64, i64)>::new(),
            vec![(1, 10)],
            (0..40_i64).rev().map(|key| (key, key * 10)).collect(),
        ] {
            let (fragment, probe) = domains.flat_map_of_small_pairs(&pairs);
            let direct = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            let mut workspace = PersistentSemanticWorkspace::default();
            assert_eq!(
                workspace.hash_root(&FixedMapKeyState, &fragment).unwrap(),
                workspace.hash_root(&FixedMapKeyState, &direct).unwrap()
            );
            assert_eq!(
                workspace.compare_roots(&fragment, &direct).unwrap(),
                Ordering::Equal
            );
            drop(fragment);
            drop(direct);
            assert!(probe.upgrade().is_none());
        }

        let ordering_cases = [
            (vec![(1, 10)], vec![(1, 10), (2, 20)]),
            (vec![(3, 0), (1, 9)], vec![(2, 9), (1, 0)]),
            (vec![(2, 0), (1, 5)], vec![(1, 0), (2, 9)]),
            (
                (0..32_i64).rev().map(|key| (key, key * 10)).collect(),
                (0..33_i64).map(|key| (key, key * 10)).collect(),
            ),
        ];
        for (left_pairs, right_pairs) in ordering_cases {
            let expected = Term::map_from_pairs(
                left_pairs
                    .iter()
                    .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                    .collect(),
            )
            .cmp(&Term::map_from_pairs(
                right_pairs
                    .iter()
                    .map(|(key, value)| (Term::int(*key), Term::int(*value)))
                    .collect(),
            ));
            let (left, left_probe) = domains.flat_map_of_small_pairs(&left_pairs);
            let (right, right_probe) = domains.flat_map_of_small_pairs(&right_pairs);
            let left_direct = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                left_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            let right_direct = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                right_pairs
                    .iter()
                    .map(|(key, value)| (small(*key), small(*value)))
                    .collect(),
            )
            .unwrap()
            .into_nested_root(&domains.vm)
            .unwrap();
            let mut workspace = PersistentSemanticWorkspace::default();
            assert_eq!(workspace.compare_roots(&left, &right).unwrap(), expected);
            assert_eq!(
                workspace.compare_roots(&right, &left).unwrap(),
                expected.reverse()
            );
            assert_eq!(
                workspace.compare_roots(&left, &right_direct).unwrap(),
                expected
            );
            assert_eq!(
                workspace.compare_roots(&right_direct, &left).unwrap(),
                expected.reverse()
            );
            assert_eq!(
                workspace.compare_roots(&left_direct, &right).unwrap(),
                expected
            );
            assert_eq!(
                workspace.compare_roots(&right, &left_direct).unwrap(),
                expected.reverse()
            );
            drop((left, right, left_direct, right_direct));
            assert!(left_probe.upgrade().is_none());
            assert!(right_probe.upgrade().is_none());
        }

        let (map, map_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
        let (record, record_probe) = domains.native_record_of_smalls(
            "fragment_map_rank_module",
            "fragment_map_rank_record",
            false,
            &[("value", 1)],
        );
        let record_term = native_record_term(
            "fragment_map_rank_module",
            "fragment_map_rank_record",
            false,
            &[("value", 1)],
        );
        let map_term = Term::map_from_pairs(vec![(Term::int(1), Term::int(10))]);
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.compare_roots(&record, &map).unwrap(),
            record_term.cmp(&map_term)
        );
        assert_eq!(
            workspace.compare_roots(&map, &nil()).unwrap(),
            map_term.cmp(&Term::nil())
        );
        drop((map, record));
        assert!(map_probe.upgrade().is_none());
        assert!(record_probe.upgrade().is_none());

        let (fragment, fragment_probe) = domains.flat_map_of_small_pairs(&[(2, 20), (1, 10)]);
        let direct = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10)), (small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace.hash_root(&FixedMapKeyState, &fragment).unwrap(),
            workspace.hash_root(&FixedMapKeyState, &direct).unwrap()
        );
        assert_eq!(
            workspace.compare_roots(&fragment, &direct).unwrap(),
            Ordering::Equal
        );

        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(fragment, small(77))],
        )
        .unwrap();
        let (found, _) = store.scope(&domains.vm).unwrap().get(&direct).unwrap();
        assert_eq!(
            workspace
                .compare_roots(found.unwrap().value(), &small(77))
                .unwrap(),
            Ordering::Equal
        );
        drop(store);
        drop(direct);
        assert!(fragment_probe.upgrade().is_none());

        let (duplicate, duplicate_probe) = domains.hamt_map_of_small_pairs(&[(1, 10), (1, 20)]);
        let error = match PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(duplicate, small(1))],
        ) {
            Ok(_) => panic!("duplicate Fragment map keys must reject"),
            Err(error) => error,
        };
        let (cause, pairs) = error.into_parts();
        assert_eq!(cause, PersistentMapRejection::DuplicateKey);
        drop(pairs);
        assert!(duplicate_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_fragment_schedule_prunes_to_selected_key_graphs_before_latch() {
        let domains = TestDomains::new();
        let (selected_map, selected_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
        let selected_identity = selected_map.fragment_storage_identity().unwrap();
        let (duplicate_loser, duplicate_probe) = domains.flat_map_of_small_pairs(&[(1, 10)]);
        let duplicate_identity = duplicate_loser.fragment_storage_identity().unwrap();
        let (transitive_map, transitive_probe) = domains.flat_map_of_small_pairs(&[(2, 20)]);
        let transitive_identity = transitive_map.fragment_storage_identity().unwrap();
        let selected_nested = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(0), transitive_map)],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let (selected_nonmap, nonmap_probe) = domains.tuple_of_smalls(&[7]);
        let nonmap_identity = selected_nonmap.fragment_storage_identity().unwrap();
        let (value_only, value_probe) = domains.flat_map_of_small_pairs(&[(9, 90)]);
        let value_identity = value_only.fragment_storage_identity().unwrap();
        let pairs = vec![
            (selected_map, value_only),
            (duplicate_loser, small(11)),
            (selected_nested, small(22)),
            (selected_nonmap, small(33)),
        ];

        let mut workspace = PersistentSemanticWorkspace::default();
        workspace.begin_bulk_operation();
        let mut signatures = Vec::with_capacity(pairs.len());
        for (key, value) in &pairs {
            signatures.push(
                workspace
                    .hash_root_with_signature(&FixedMapKeyState, key)
                    .unwrap()
                    .1,
            );
            workspace.hash_root(&FixedMapKeyState, value).unwrap();
        }
        assert_eq!(
            workspace.compare_roots(&pairs[0].0, &pairs[1].0).unwrap(),
            Ordering::Equal
        );
        let selected = [(0, 1), (2, 2), (3, 3)];
        let mut indices = Vec::with_capacity(selected.len());
        let mut scratch = vec![0; selected.len()];
        let pair_bounds =
            prepare_semantic_pair_bounds(&selected, &signatures, &mut indices, &mut scratch)
                .unwrap();
        let nested_bounds = prepare_nested_semantic_bounds(&selected, &signatures).unwrap();
        workspace
            .prune_fragment_schedules_to_selected(&selected, &signatures)
            .unwrap();

        assert_eq!(workspace.fragment_schedules.len(), 2);
        assert!(matches!(
            workspace.fragment_schedule_indices.get(&selected_identity),
            Some(Some(_))
        ));
        assert!(matches!(
            workspace
                .fragment_schedule_indices
                .get(&transitive_identity),
            Some(Some(_))
        ));
        assert_eq!(
            workspace.fragment_schedule_indices.get(&nonmap_identity),
            Some(&None)
        );
        assert!(
            !workspace
                .fragment_schedule_indices
                .contains_key(&duplicate_identity)
        );
        assert!(
            !workspace
                .fragment_schedule_indices
                .contains_key(&value_identity)
        );
        assert!(workspace.fragment_signature_identities.is_empty());

        workspace
            .finish_bulk_preparation(
                pair_bounds.0,
                pair_bounds.1,
                nested_bounds,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            )
            .unwrap();
        arm_semantic_reserve_fault(0);
        assert_eq!(
            workspace.compare_roots(&pairs[0].0, &pairs[2].0).unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            workspace.compare_roots(&pairs[2].0, &pairs[3].0).unwrap(),
            Ordering::Greater
        );
        assert_eq!(clear_semantic_reserve_fault(), (true, 0));
        workspace.finish_bulk_operation();
        assert!(workspace.fragment_schedules.is_empty());
        assert!(workspace.fragment_schedule_indices.is_empty());
        drop(pairs);
        for probe in [
            selected_probe,
            duplicate_probe,
            transitive_probe,
            nonmap_probe,
            value_probe,
        ] {
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_fragment_maps_remain_semantic_inside_compound_roots() {
        let domains = TestDomains::new();
        for container in [
            FragmentObjectShape::Tuple,
            FragmentObjectShape::Cons,
            FragmentObjectShape::NativeRecord,
        ] {
            let (stored, stored_probe) =
                domains.compound_with_flat_map(container, &[(2, 20), (1, 10)]);
            let (query, query_probe) =
                domains.compound_with_flat_map(container, &[(1, 10), (2, 20)]);
            let mut workspace = PersistentSemanticWorkspace::default();
            assert_eq!(
                workspace.compare_roots(&stored, &query).unwrap(),
                Ordering::Equal
            );
            assert_eq!(
                workspace.hash_root(&FixedMapKeyState, &stored).unwrap(),
                workspace.hash_root(&FixedMapKeyState, &query).unwrap()
            );
            let store = PersistentMapStore::from_hamt_pairs_last_wins(
                domains.vm.clone(),
                vec![(stored, small(77))],
            )
            .unwrap();
            assert!(
                store
                    .scope(&domains.vm)
                    .unwrap()
                    .get(&query)
                    .unwrap()
                    .0
                    .is_some()
            );
            drop((query, store));
            assert!(stored_probe.upgrade().is_none());
            assert!(query_probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_fragment_hamt_miri_fault_replace_remove_and_retirement_matrix() {
        let domains = TestDomains::new();
        let (stored_key, stored_key_probe) = domains.hamt_map_of_small_pairs(&[(1, 10)]);
        let (stored_value, stored_value_probe) = domains.hamt_map_of_small_pairs(&[(2, 20)]);
        let first = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(stored_key, stored_value)],
        )
        .unwrap();
        let direct_key = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(1), small(10))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let direct_value = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(small(2), small(20))],
        )
        .unwrap()
        .into_nested_root(&domains.vm)
        .unwrap();
        let (found, _) = first.scope(&domains.vm).unwrap().get(&direct_key).unwrap();
        let mut workspace = PersistentSemanticWorkspace::default();
        assert_eq!(
            workspace
                .compare_roots(found.unwrap().value(), &direct_value)
                .unwrap(),
            Ordering::Equal
        );
        let before = first.observe().unwrap();

        let (fault_key, fault_key_probe) = domains.hamt_map_of_small_pairs(&[(3, 30)]);
        let fault_key_identity = fault_key.fragment_storage_identity().unwrap();
        let (fault_value, fault_value_probe) = domains.hamt_map_of_small_pairs(&[(4, 40)]);
        let fault_value_identity = fault_value.fragment_storage_identity().unwrap();
        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let failure = first
            .scope(&domains.vm)
            .unwrap()
            .put(fault_key, fault_value)
            .err()
            .expect("faulted Fragment map mutation must return both roots");
        let (cause, returned_key, returned_value) = failure.into_parts();
        assert_eq!(
            cause,
            PersistentMapRejection::FaultInjected(PersistentMapFault::BeforeKernelMutation)
        );
        assert_eq!(first.observe().unwrap(), before);
        assert_eq!(
            returned_key.fragment_storage_identity(),
            Some(fault_key_identity)
        );
        assert_eq!(
            returned_value.fragment_storage_identity(),
            Some(fault_value_identity)
        );
        assert!(fault_key_probe.upgrade().is_some());
        assert!(fault_value_probe.upgrade().is_some());
        drop((returned_key, returned_value));
        assert!(fault_key_probe.upgrade().is_none());
        assert!(fault_value_probe.upgrade().is_none());

        let (replacement_key, replacement_key_probe) = domains.hamt_map_of_small_pairs(&[(1, 10)]);
        let (replacement_value, replacement_value_probe) =
            domains.hamt_map_of_small_pairs(&[(5, 50)]);
        let second = first
            .scope(&domains.vm)
            .unwrap()
            .put(replacement_key, replacement_value)
            .unwrap()
            .store;
        drop(first);
        assert!(stored_key_probe.upgrade().is_none());
        assert!(stored_value_probe.upgrade().is_none());
        assert!(replacement_key_probe.upgrade().is_some());
        assert!(replacement_value_probe.upgrade().is_some());

        let (removal_key, removal_key_probe) = domains.hamt_map_of_small_pairs(&[(1, 10)]);
        let removed = second
            .scope(&domains.vm)
            .unwrap()
            .remove(&removal_key)
            .unwrap();
        assert!(removed.store.is_empty());
        assert!(removed.removed.is_some());
        drop(removal_key);
        assert!(removal_key_probe.upgrade().is_none());
        drop((second, removed));
        assert!(replacement_key_probe.upgrade().is_none());
        assert!(replacement_value_probe.upgrade().is_none());
    }

    #[test]
    fn persistent_map_fragment_structural_map_semantics_are_iterative_in_128k_debug_stack() {
        let domains = TestDomains::new();
        let mut observations = Vec::new();
        for (shape, depth) in [
            (FragmentObjectShape::FlatMap, 1),
            (FragmentObjectShape::HamtMap, 1),
            (FragmentObjectShape::FlatMap, 10_000),
            (FragmentObjectShape::HamtMap, 10_000),
        ] {
            let (left, left_probe) = domains.nested_structural_map_chain(shape, depth);
            let (right, right_probe) = domains.nested_structural_map_chain(shape, depth);
            let observation = std::thread::Builder::new()
                .name(format!("persistent-map-fragment-semantics-{depth}"))
                .stack_size(128 * 1024)
                .spawn(move || {
                    let mut workspace = PersistentSemanticWorkspace::default();
                    let left_hash = workspace.hash_root(&FixedMapKeyState, &left).unwrap();
                    let right_hash = workspace.hash_root(&FixedMapKeyState, &right).unwrap();
                    assert_eq!(left_hash, right_hash);
                    assert_eq!(
                        workspace.compare_roots(&left, &right).unwrap(),
                        Ordering::Equal
                    );
                    let work = workspace.work();
                    assert_eq!(work.fragment_schedule_count, 2);
                    (
                        work.object_visits,
                        work.fragment_schedule_known_payload_bytes,
                    )
                })
                .unwrap()
                .join()
                .unwrap();
            assert!(left_probe.upgrade().is_none());
            assert!(right_probe.upgrade().is_none());
            observations.push(observation);
        }
        assert!(observations[2].0 > observations[0].0);
        assert!(observations[3].0 > observations[1].0);
        assert!(observations[2].1 > observations[0].1);
        assert!(observations[3].1 > observations[1].1);
    }

    #[test]
    fn module_literal_map_lineage_freezes_one_threshold_and_public_root_partition() {
        let domains = TestDomains::new();
        let before = domains.fragment_domain.lifecycle_snapshot();
        let (building, top, nested, leaf) = domains.module_literal_nested_map_building();
        let registered = domains.fragment_domain.lifecycle_snapshot();
        let schedule = prepare_module_literal_fragment_map_schedule(&building).unwrap();
        assert_eq!(schedule.report.map_count, 2);
        assert_eq!(schedule.report.pair_count, 34);
        assert_eq!(
            schedule.report.retained_postorder_bytes,
            2 * size_of::<usize>() as u64
        );

        let lineage = schedule
            .compact_module_literal_lineage(&building, 1)
            .unwrap();
        let report = lineage[0].report();
        assert_eq!(report.public_root_count, 1);
        assert_eq!(report.internal_root_count, 2);
        assert_eq!(report.map_count, 2);
        assert_eq!(report.flat_pair_count, 1);
        assert_eq!(report.hamt_map_count, 1);
        assert_eq!(lineage[0].flat_order(nested), Some(&[0][..]));
        assert_eq!(lineage[0].large_postorder(), &[0]);
        assert_eq!(lineage[0].large_map(0), Some((top, 33)));
        assert_eq!(lineage[0].internal_root_ordinal(nested).unwrap().get(), 2);
        assert_eq!(lineage[0].internal_root_ordinal(leaf).unwrap().get(), 3);
        assert!(matches!(
            lineage[0].representation(top),
            Some(ModuleLiteralMapRepresentation::Hamt {
                state_index: 0,
                pair_count: 33
            })
        ));
        assert!(matches!(
            lineage[0].representation(nested),
            Some(ModuleLiteralMapRepresentation::Flat {
                order_start: 0,
                pair_count: 1
            })
        ));
        let expected_retained_bytes = size_of::<ModuleLiteralMapLineage>()
            + 2 * size_of::<ModuleLiteralMapLineageEntry>()
            + size_of::<usize>()
            + size_of::<usize>()
            + size_of::<usize>()
            + 2 * size_of::<ModuleLiteralInternalRootEntry>();
        assert_eq!(
            report.retained_requested_bytes,
            expected_retained_bytes as u64
        );
        assert_eq!(report.retained_requested_allocations, 6);
        assert_eq!(
            report.planner_retained_known_payload_bytes,
            schedule.report.retained_known_payload_bytes
        );
        assert!(
            report.compaction_peak_known_payload_bytes
                >= report
                    .planner_retained_known_payload_bytes
                    .checked_add(report.retained_requested_bytes)
                    .unwrap()
        );
        assert!(report.hash_table_bucket_bytes.is_none());
        assert!(report.allocator_header_bytes.is_none());
        assert!(report.rss_bytes.is_none());

        let retained_bytes = report.retained_requested_bytes;
        let retained_allocations = report.retained_requested_allocations;
        let building = building.retain_module_literal_map_lineage(lineage).unwrap();
        let retained = domains.fragment_domain.lifecycle_snapshot();
        assert_eq!(
            retained.live_backing_requested_bytes,
            registered.live_backing_requested_bytes + retained_bytes
        );
        assert_eq!(
            retained.live_backing_requested_allocations,
            registered.live_backing_requested_allocations + retained_allocations
        );
        let shared = building.seal().unwrap().into_shared().unwrap();
        assert_eq!(
            shared.publish_roots().unwrap_err(),
            super::super::fragment_lifecycle::SharedRootPublicationRejection::InvalidRoot
        );
        let roots = shared.publish_module_literal_public_roots().unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots.get(0).unwrap().resolve().unwrap(), top);
        drop((roots, shared));
        let retired = domains.fragment_domain.lifecycle_snapshot();
        assert_eq!(
            retired.live_backing_requested_bytes,
            before.live_backing_requested_bytes
        );
        assert_eq!(
            retired.live_backing_requested_allocations,
            before.live_backing_requested_allocations
        );
        assert_eq!(retired.live_registrations, before.live_registrations);
        assert_eq!(retired.retirements, before.retirements + 1);
    }

    #[test]
    fn module_literal_map_lineage_reserve_faults_leave_building_authority_intact() {
        let domains = TestDomains::new();
        let before = domains.fragment_domain.lifecycle_snapshot();
        let (baseline_building, _, _, _) = domains.module_literal_nested_map_building();
        let baseline_schedule =
            prepare_module_literal_fragment_map_schedule(&baseline_building).unwrap();
        arm_semantic_reserve_fault(usize::MAX);
        let baseline_lineage = baseline_schedule
            .compact_module_literal_lineage(&baseline_building, 1)
            .unwrap();
        let (armed, reserve_attempts) = clear_semantic_reserve_fault();
        assert!(armed);
        assert!(reserve_attempts > 0);
        drop((baseline_lineage, baseline_schedule, baseline_building));

        for ordinal in 0..reserve_attempts {
            let (building, _, _, _) = domains.module_literal_nested_map_building();
            let identity = building.module_literal_identity();
            let schedule = prepare_module_literal_fragment_map_schedule(&building).unwrap();
            arm_semantic_reserve_fault(ordinal);
            assert!(matches!(
                schedule.compact_module_literal_lineage(&building, 1),
                Err(PersistentMapRejection::Storage { .. })
            ));
            assert!(!clear_semantic_reserve_fault().0);
            assert_eq!(building.module_literal_identity(), identity);
            assert_eq!(building.module_literal_root_count(), 3);
            drop((schedule, building));
            let live = domains.fragment_domain.lifecycle_snapshot();
            assert_eq!(
                live.live_backing_requested_bytes,
                before.live_backing_requested_bytes
            );
            assert_eq!(
                live.live_backing_requested_allocations,
                before.live_backing_requested_allocations
            );
            assert_eq!(live.live_registrations, before.live_registrations);
        }
    }

    #[test]
    fn module_literal_map_lineage_source_guard_keeps_one_ownerless_authority() {
        let store_source = include_str!("persistent_map_store.rs");
        let lifecycle_source = include_str!("fragment_lifecycle.rs");
        let store_production = store_source
            .split_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        let lifecycle_production = lifecycle_source
            .split_once("\n#[cfg(test)]\nmod tests {")
            .unwrap()
            .0;
        let lineage_start = store_production
            .find("pub(super) struct ModuleLiteralMapLineage {")
            .unwrap();
        let lineage_end = store_production[lineage_start..]
            .find("pub(super) type ModuleLiteralMapLineageOwner")
            .map(|offset| lineage_start + offset)
            .unwrap();
        let lineage = &store_production[lineage_start..lineage_end];
        for forbidden in [
            "Arc<",
            "PersistentMapStore",
            "PersistentRoot",
            "SharedFragmentRoot",
            "FragmentHeapCopySource",
        ] {
            assert!(
                !lineage.contains(forbidden),
                "module literal lineage must not own {forbidden}"
            );
        }
        assert_eq!(size_of::<ModuleLiteralMapRepresentation>(), 24);
        assert_eq!(size_of::<ModuleLiteralMapLineageEntry>(), 40);
        assert_eq!(size_of::<ModuleLiteralInternalRootEntry>(), 24);
        assert_eq!(size_of::<ModuleLiteralMapLineageReport>(), 120);
        assert_eq!(size_of::<ModuleLiteralMapLineage>(), 248);
        assert_eq!(size_of::<ModuleLiteralMapLineageOwner>(), 8);
        assert_eq!(
            store_production
                .matches(
                    "pub(super) type ModuleLiteralMapLineageOwner = Box<[ModuleLiteralMapLineage; 1]>;"
                )
                .count(),
            1
        );
        let compact_start = store_production
            .find("pub(super) fn compact_module_literal_lineage(")
            .unwrap();
        let compact_end = store_production[compact_start..]
            .find("\n    fn map_index(")
            .map(|offset| compact_start + offset)
            .unwrap();
        assert_eq!(
            store_production[compact_start..compact_end]
                .matches("PERSISTENT_FLAT_MAP_LIMIT")
                .count(),
            2,
            "the count pass and representation pass must use the sole Store threshold"
        );
        assert_eq!(
            lifecycle_production
                .matches("module_literal_map_lineage: Option<ModuleLiteralMapLineageOwner>,")
                .count(),
            1
        );
        assert_eq!(
            lifecycle_production
                .matches("pub(super) fn publish_module_literal_public_roots(")
                .count(),
            1
        );
        assert_eq!(
            lifecycle_production
                .matches("pub(super) fn mint_module_literal_internal_root(")
                .count(),
            1
        );
        assert_eq!(
            store_production
                .matches("PersistentRoot::from_module_literal_fragment(root)")
                .count(),
            1
        );
        assert_eq!(
            store_production
                .matches("PersistentNestedStoreEdge::from_shared(store)")
                .count(),
            2,
            "module literals and the prepared semantic forest own the only shared Store imports"
        );
        let literal_store_start = store_production
            .find("pub(super) fn build_module_literal_hamt_store(")
            .unwrap();
        let literal_store_end = store_production[literal_store_start..]
            .find("\n#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]")
            .map(|offset| literal_store_start + offset)
            .unwrap();
        let literal_store = &store_production[literal_store_start..literal_store_end];
        assert_eq!(
            literal_store
                .matches("PersistentMapStore::from_pair_vec(")
                .count(),
            1,
            "module literal HAMTs must use the sole bulk Store authority"
        );
        assert_eq!(
            literal_store
                .matches("PersistentMapBulkCohortPolicy::ModuleLiteralShared {")
                .count(),
            1,
            "only the purpose Store constructor may select shared literal cohorts"
        );
        assert_eq!(
            store_production
                .matches("PersistentMapBulkCohortPolicy::ModuleLiteralShared {")
                .count(),
            2,
            "the shared literal cohort policy must have one mint and one validation role"
        );
        assert_eq!(
            store_production
                .matches("cohort_policy: PersistentMapBulkCohortPolicy")
                .count(),
            1,
            "the sole bulk Store authority owns the cohort policy"
        );
    }

    #[test]
    fn module_literal_hamt_store_census_deduplicates_multi_root_graphs() {
        let domains = TestDomains::new();
        let inner = Arc::new(
            PersistentMapStore::from_hamt_pairs_reject_duplicates(
                domains.vm.clone(),
                vec![(small(1), small(11))],
            )
            .unwrap(),
        );
        let left = Arc::new(
            PersistentMapStore::from_hamt_pairs_reject_duplicates(
                domains.vm.clone(),
                vec![(
                    small(2),
                    PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
                        Arc::clone(&inner),
                    )),
                )],
            )
            .unwrap(),
        );
        let right = Arc::new(
            PersistentMapStore::from_hamt_pairs_reject_duplicates(
                domains.vm.clone(),
                vec![(
                    small(3),
                    PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
                        Arc::clone(&inner),
                    )),
                )],
            )
            .unwrap(),
        );
        let stores = [
            Arc::clone(&left),
            Arc::clone(&inner),
            Arc::clone(&right),
            Arc::clone(&inner),
        ];
        let report = observe_module_literal_hamt_stores(&stores).unwrap();
        assert_eq!(report.store_count, 3);
        assert_eq!(report.retained_requested_allocations, 12);
        assert!(
            report.retained_requested_payload_bytes > 3 * size_of::<PersistentMapStore>() as u64
        );
        assert!(report.transient_census_known_payload_bytes > 0);
        assert!(report.transient_census_known_allocations > 0);
        assert_eq!(
            report.simultaneous_known_payload_bytes,
            report.retained_requested_payload_bytes + report.transient_census_known_payload_bytes
        );
        assert!(report.physical_event_walker_inline_bytes > 0);
        assert!(report.census_control_inline_bytes > 0);
        assert!(report.hash_table_bucket_bytes.is_none());
        assert!(report.allocator_header_bytes.is_none());
        assert!(report.rss_bytes.is_none());
        let unique_only = observe_module_literal_hamt_stores([&left, &right]).unwrap();
        assert_eq!(unique_only, report);

        let forest = PersistentSemanticForest::from_store_cohort(&stores).unwrap();
        assert_eq!(
            forest.cohort_census(),
            PersistentSemanticRootCensus {
                objects: 3,
                fields: 6,
            }
        );
        for root in 0..stores.len() {
            forest.validate_root(root).unwrap();
        }
        assert_eq!(forest.retained_store_arc_edges(), 7);
    }

    #[test]
    fn persistent_map_fragment_schedule_reserve_faults_return_exact_bulk_source() {
        let domains = TestDomains::new();
        let (baseline_key, baseline_probe) =
            domains.flat_map_of_small_pairs(&[(3, 30), (1, 10), (2, 20)]);
        arm_semantic_reserve_fault(usize::MAX);
        let baseline = PersistentMapStore::from_hamt_pairs_last_wins(
            domains.vm.clone(),
            vec![(baseline_key, small(99))],
        )
        .unwrap();
        let (armed, reserve_attempts) = clear_semantic_reserve_fault();
        assert!(armed);
        assert!(reserve_attempts > 0);
        drop(baseline);
        assert!(baseline_probe.upgrade().is_none());

        for ordinal in 0..reserve_attempts {
            let (key, probe) = domains.flat_map_of_small_pairs(&[(3, 30), (1, 10), (2, 20)]);
            let pairs = vec![(key, small(99))];
            let source_ptr = pairs.as_ptr();
            let source_capacity = pairs.capacity();
            arm_semantic_reserve_fault(ordinal);
            let error =
                match PersistentMapStore::from_hamt_pairs_last_wins(domains.vm.clone(), pairs) {
                    Ok(_) => panic!("Fragment schedule reserve ordinal {ordinal} must reject"),
                    Err(error) => error,
                };
            let (cause, pairs) = error.into_parts();
            assert!(matches!(cause, PersistentMapRejection::Storage { .. }));
            assert_eq!(pairs.as_ptr(), source_ptr);
            assert_eq!(pairs.capacity(), source_capacity);
            assert!(probe.upgrade().is_some());
            assert!(!clear_semantic_reserve_fault().0);
            drop(pairs);
            assert!(probe.upgrade().is_none());
        }
    }

    #[test]
    fn persistent_map_nested_store_contains_hostile_retirement_during_drop_and_unwind() {
        struct DropStore(Option<PersistentMapStore>);

        impl Drop for DropStore {
            fn drop(&mut self) {
                drop(self.0.take());
            }
        }

        let normal_domains = TestDomains::new();
        let normal_hostile_drops = Arc::new(AtomicUsize::new(0));
        let normal_sibling_drops = Arc::new(AtomicUsize::new(0));
        let hostile = hostile_resource(Arc::clone(&normal_hostile_drops));
        let sibling = counted_resource(Arc::clone(&normal_sibling_drops));
        let (hostile_root, hostile_probe) = normal_domains.resource(hostile.clone());
        let (sibling_root, sibling_probe) = normal_domains.resource(sibling.clone());
        let inner = PersistentMapStore::from_hamt_pairs_last_wins(
            normal_domains.vm.clone(),
            vec![(small(1), hostile_root), (small(2), sibling_root)],
        )
        .unwrap()
        .into_nested_root(&normal_domains.vm)
        .unwrap();
        let outer = terminal_store_with_value(&normal_domains.vm, inner);
        drop((hostile, sibling));
        assert!(catch_unwind(AssertUnwindSafe(|| drop(outer))).is_ok());
        assert!(hostile_probe.upgrade().is_none());
        assert!(sibling_probe.upgrade().is_none());
        assert_eq!(normal_hostile_drops.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(normal_sibling_drops.load(AtomicOrdering::Relaxed), 1);

        let unwind_domains = TestDomains::new();
        let unwind_hostile_drops = Arc::new(AtomicUsize::new(0));
        let hostile = hostile_resource(Arc::clone(&unwind_hostile_drops));
        let (hostile_root, hostile_probe) = unwind_domains.resource(hostile.clone());
        let nested = terminal_store_with_value(&unwind_domains.vm, hostile_root)
            .into_nested_root(&unwind_domains.vm)
            .unwrap();
        let outer = terminal_store_with_value(&unwind_domains.vm, nested);
        drop(hostile);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _drop_store = DropStore(Some(outer));
            panic!("outer unwind sentinel");
        }));
        assert!(result.is_err());
        assert!(hostile_probe.upgrade().is_none());
        assert_eq!(unwind_hostile_drops.load(AtomicOrdering::Relaxed), 1);
    }
}
