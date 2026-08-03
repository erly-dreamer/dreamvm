//! Safe, shadow-only RA-6 running-register storage tournament.
//!
//! This module consumes stopped current-native diagnostics and VM-neutral
//! execution facts. It never installs a frame, spill, cache, or execution
//! policy in the production interpreter or native emitter.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use core::mem::size_of;
use std::num::{NonZeroU32, NonZeroU64};

use dreamvm_interp::X_REG_INITIAL;
use dreamvm_ir::{
    CompilerExecutionBindingError, CompilerExecutionIr, ControlFlowEdgeKind, DreamModule,
    ExecutionAction, ExecutionStatepoint, FunctionSourceIdentity, InstructionSource,
    InstructionSubsite, Register, SemanticEffect, SemanticEffectKind, StatepointReason,
    StatepointRoots,
};
use dreamvm_native_code::{
    NativeDiagnosticProduct, NativeExitKind, NativeFunctionIdentity, NativeSourceLocation,
};
use dreamvm_term::Term;
use thiserror::Error;

use crate::{
    JitCompileSourceIdentity, JitCurrentNativeObservationPacket, JitCurrentNativeUnavailable,
    JitNativePublicationSite,
};

pub const REGISTER_WORD_BYTES: u64 = size_of::<u64>() as u64;
pub const FULL_SCHEDULER_X_WORDS: usize = 1_024;
pub const PROCESS_INLINE_X_WORDS: usize = 8;
pub const DIRTY_CACHE_X_WORDS: usize = 16;
pub const TOURNAMENT_SCHEDULERS_PER_VM: u64 = 4;
pub const DENSITY_PROCESS_COUNTS: [u64; 2] = [10_000, 100_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterStorageCandidate {
    SchedulerBankCompactSpill,
    ProcessInlinePooledOverflow,
    HybridDirtySchedulerCache,
}

impl RegisterStorageCandidate {
    pub const ALL: [Self; 3] = [
        Self::SchedulerBankCompactSpill,
        Self::ProcessInlinePooledOverflow,
        Self::HybridDirtySchedulerCache,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SchedulerBankCompactSpill => "scheduler_bank_compact_spill",
            Self::ProcessInlinePooledOverflow => "process_inline_pooled_overflow",
            Self::HybridDirtySchedulerCache => "hybrid_dirty_scheduler_cache",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterStorageVerdict {
    ProvisionalLeader,
    RetainedCounterfactual,
    RetainedChallenger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RegisterBoundaryKind {
    Entry,
    GarbageCollection,
    Call,
    OpaqueRuntime,
    Suspension,
    MailboxCommit,
    SendCommit,
    Return,
    ReductionExit,
    YieldExit,
    ErrorExit,
    DeoptExit,
}

impl RegisterBoundaryKind {
    pub const ALL: [Self; 12] = [
        Self::Entry,
        Self::GarbageCollection,
        Self::Call,
        Self::OpaqueRuntime,
        Self::Suspension,
        Self::MailboxCommit,
        Self::SendCommit,
        Self::Return,
        Self::ReductionExit,
        Self::YieldExit,
        Self::ErrorExit,
        Self::DeoptExit,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::GarbageCollection => "gc",
            Self::Call => "call",
            Self::OpaqueRuntime => "opaque_runtime",
            Self::Suspension => "suspension",
            Self::MailboxCommit => "mailbox_commit",
            Self::SendCommit => "send_commit",
            Self::Return => "return",
            Self::ReductionExit => "reduction_exit",
            Self::YieldExit => "yield_exit",
            Self::ErrorExit => "error_exit",
            Self::DeoptExit => "deopt_exit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterBoundaryReplayPhase {
    Entry,
    AfterLogicalInstructionAccesses,
    AfterInstructionStatepoints,
    UnattributedNativeExit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterRootRewriteCapability {
    NoRewrite,
    MayRewrite,
    ConservativeMayRewrite,
    LeavesNativeActivation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisterBoundaryReplaySite {
    pub replay_ordinal: u64,
    pub kind: RegisterBoundaryKind,
    pub instruction_source: Option<InstructionSource>,
    pub native_source: Option<NativeSourceLocation>,
    pub subsite: Option<InstructionSubsite>,
    pub phase: RegisterBoundaryReplayPhase,
    pub rewrite_capability: RegisterRootRewriteCapability,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterStatepointMask {
    pub statepoint: ExecutionStatepoint,
    pub exact_x_roots: Vec<u16>,
    pub exact_y_roots: Vec<u16>,
    pub x_mask_words: Vec<u64>,
    pub y_mask_words: Vec<u64>,
    pub backend_dataflow_unavailable: bool,
}

impl RegisterStatepointMask {
    #[must_use]
    pub fn exact_root_words(&self) -> u64 {
        (self.exact_x_roots.len() + self.exact_y_roots.len()) as u64
    }

    #[must_use]
    pub fn synchronization_mask_words(&self) -> u64 {
        (self.x_mask_words.len() + self.y_mask_words.len()) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisterBoundaryWork {
    pub kind: RegisterBoundaryKind,
    pub sites: u64,
    pub exact_mask_sites: u64,
    pub conservative_fallback_sites: u64,
    pub synchronization_mask_words: u64,
    pub exact_x_root_words: u64,
    pub exact_y_root_words: u64,
    pub conservative_x_words: u64,
    pub conservative_y_words: u64,
    pub root_rewrite_sites: u64,
    pub conservative_root_rewrite_sites: u64,
    pub synchronized_x_words: u64,
    pub reloaded_x_words: u64,
    pub cache_invalidations: u64,
}

impl RegisterBoundaryWork {
    const fn empty(kind: RegisterBoundaryKind) -> Self {
        Self {
            kind,
            sites: 0,
            exact_mask_sites: 0,
            conservative_fallback_sites: 0,
            synchronization_mask_words: 0,
            exact_x_root_words: 0,
            exact_y_root_words: 0,
            conservative_x_words: 0,
            conservative_y_words: 0,
            root_rewrite_sites: 0,
            conservative_root_rewrite_sites: 0,
            synchronized_x_words: 0,
            reloaded_x_words: 0,
            cache_invalidations: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterStorageWork {
    pub logical_x_loads: u64,
    pub logical_x_stores: u64,
    pub logical_y_loads: u64,
    pub logical_y_stores: u64,
    pub scheduler_hot_x_loads: u64,
    pub scheduler_hot_x_stores: u64,
    pub process_inline_x_loads: u64,
    pub process_inline_x_stores: u64,
    pub pooled_cold_x_loads: u64,
    pub pooled_cold_x_stores: u64,
    pub direct_pooled_x_loads: u64,
    pub direct_pooled_x_stores: u64,
    pub process_stack_loads: u64,
    pub process_stack_stores: u64,
    pub cache_validity_tests: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_fills: u64,
    pub cache_reloads_after_boundary: u64,
    pub activation_exit_fork_sites: u64,
    pub activation_exit_fork_invalidated_words: u64,
    pub dirty_bit_tests: u64,
    pub dirty_bit_sets: u64,
    pub dirty_bit_clears: u64,
    pub modeled_root_rewrite_x_words: u64,
    pub modeled_root_rewrite_y_words: u64,
    pub pool_size_class_lookups: u64,
    pub pool_allocations: u64,
    pub pool_reuses: u64,
    pub pool_releases: u64,
    pub allocated_payload_words: u64,
    pub compacted_payload_words: u64,
    pub boundaries: Vec<RegisterBoundaryWork>,
    pub replay_checksum: u64,
}

impl Default for RegisterStorageWork {
    fn default() -> Self {
        Self {
            logical_x_loads: 0,
            logical_x_stores: 0,
            logical_y_loads: 0,
            logical_y_stores: 0,
            scheduler_hot_x_loads: 0,
            scheduler_hot_x_stores: 0,
            process_inline_x_loads: 0,
            process_inline_x_stores: 0,
            pooled_cold_x_loads: 0,
            pooled_cold_x_stores: 0,
            direct_pooled_x_loads: 0,
            direct_pooled_x_stores: 0,
            process_stack_loads: 0,
            process_stack_stores: 0,
            cache_validity_tests: 0,
            cache_hits: 0,
            cache_misses: 0,
            cache_fills: 0,
            cache_reloads_after_boundary: 0,
            activation_exit_fork_sites: 0,
            activation_exit_fork_invalidated_words: 0,
            dirty_bit_tests: 0,
            dirty_bit_sets: 0,
            dirty_bit_clears: 0,
            modeled_root_rewrite_x_words: 0,
            modeled_root_rewrite_y_words: 0,
            pool_size_class_lookups: 0,
            pool_allocations: 0,
            pool_reuses: 0,
            pool_releases: 0,
            allocated_payload_words: 0,
            compacted_payload_words: 0,
            boundaries: RegisterBoundaryKind::ALL
                .into_iter()
                .map(RegisterBoundaryWork::empty)
                .collect(),
            replay_checksum: 0,
        }
    }
}

impl RegisterStorageWork {
    /// Returns the retained work for one boundary class.
    ///
    /// # Panics
    ///
    /// Panics if a caller has removed the requested class from the public
    /// `boundaries` collection. Tournament-produced values contain every
    /// class.
    #[must_use]
    pub fn boundary(&self, kind: RegisterBoundaryKind) -> &RegisterBoundaryWork {
        self.boundaries
            .iter()
            .find(|work| work.kind == kind)
            .expect("every boundary class is initialized")
    }

    fn boundary_mut(&mut self, kind: RegisterBoundaryKind) -> &mut RegisterBoundaryWork {
        self.boundaries
            .iter_mut()
            .find(|work| work.kind == kind)
            .expect("every boundary class is initialized")
    }

    #[must_use]
    pub fn conserves(&self) -> bool {
        self.pool_allocations + self.pool_reuses == self.pool_releases
            && self.cache_hits + self.cache_misses == self.cache_validity_tests
    }

    fn has_same_semantic_denominator(&self, other: &Self) -> bool {
        self.logical_x_loads == other.logical_x_loads
            && self.logical_x_stores == other.logical_x_stores
            && self.logical_y_loads == other.logical_y_loads
            && self.logical_y_stores == other.logical_y_stores
            && self.boundaries.len() == other.boundaries.len()
            && self
                .boundaries
                .iter()
                .zip(&other.boundaries)
                .all(|(left, right)| {
                    left.kind == right.kind
                        && left.sites == right.sites
                        && left.exact_mask_sites == right.exact_mask_sites
                        && left.conservative_fallback_sites == right.conservative_fallback_sites
                        && left.synchronization_mask_words == right.synchronization_mask_words
                        && left.exact_x_root_words == right.exact_x_root_words
                        && left.exact_y_root_words == right.exact_y_root_words
                        && left.conservative_x_words == right.conservative_x_words
                        && left.conservative_y_words == right.conservative_y_words
                        && left.root_rewrite_sites == right.root_rewrite_sites
                        && left.conservative_root_rewrite_sites
                            == right.conservative_root_rewrite_sites
                })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterDensityPopulation {
    InterpreterOnlyShadow,
    SelectedFunctionSuspendedReplacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterDensityRelationship {
    AdditiveToCurrentInterpreter,
    ReplacesCurrentXStorage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisterStorageDensity {
    pub population: RegisterDensityPopulation,
    pub relationship: RegisterDensityRelationship,
    pub processes: u64,
    pub process_layout_bytes: u64,
    pub process_cold_payload_bytes: u64,
    pub retained_pool_slots: u64,
    pub per_vm_pool_control_bytes: u64,
    pub per_vm_pool_slot_metadata_bytes: u64,
    pub per_vm_pool_bytes: u64,
    pub per_vm_scheduler_bytes: u64,
    pub candidate_attributed_bytes: u64,
    pub effective_attributed_bytes: u64,
    pub first_touch_allocations: u64,
    pub current_control_x_owner_bytes: u64,
    pub current_control_x_payload_bytes: u64,
    pub current_control_x_attributed_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterStorageMemory {
    pub scheduler_ownership: &'static str,
    pub process_ownership_seam: &'static str,
    pub current_x_storage_dependency: &'static str,
    pub pool_ownership: &'static str,
    pub pool_synchronization: &'static str,
    pub pool_lookup_strategy: &'static str,
    pub schedulers_per_vm: u64,
    pub interpreter_shadow_process_layout_bytes: u64,
    pub selected_suspended_process_layout_bytes: u64,
    pub process_inline_x_payload_bytes: u64,
    pub suspension_spill_words: u64,
    pub suspension_spill_payload_bytes: u64,
    pub running_pool_words: u64,
    pub running_pool_payload_bytes: u64,
    pub per_vm_pool_control_bytes: u64,
    pub retained_pool_slot_metadata_bytes: u64,
    pub per_scheduler_hot_layout_bytes: u64,
    pub densities: Vec<RegisterStorageDensity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterStorageCandidatePacket {
    pub candidate: RegisterStorageCandidate,
    pub verdict: RegisterStorageVerdict,
    pub work: RegisterStorageWork,
    pub memory: RegisterStorageMemory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterSemanticEffectSite {
    pub source: InstructionSource,
    pub effect: SemanticEffect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentRegisterStorageControl {
    pub interpreter_initial_x_words: u64,
    pub interpreter_initial_x_bytes: u64,
    pub interpreter_initial_x_attributed_bytes: u64,
    pub process_x_home_owner_bytes: u64,
    pub process_x_home_words: u64,
    pub process_x_home_bytes: u64,
    pub process_x_home_attributed_bytes: u64,
    pub scratch_y_home_words: u64,
    pub scratch_y_home_bytes: u64,
    pub scratch_continuation_words: u64,
    pub scratch_continuation_bytes: u64,
    pub emitted_memory_loads: u64,
    pub emitted_memory_stores: u64,
    pub full_publications: u64,
    pub partial_publications: Vec<JitNativePublicationSite>,
    pub unavailable: Vec<JitCurrentNativeUnavailable>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterStorageUnavailable {
    BackendDataflowRootMasks,
    NativeExitRootMasks,
    BackendPhysicalSpills,
    BackendStackMaps,
    DynamicSiteFrequency,
    AllocatorOverhead,
    PoolSlotVectorCapacitySlack,
    PoolPayloadVectorCapacitySlack,
    PoolAllocationHeaders,
    PoolSynchronization,
    RemotePoolReleaseRouting,
    ResidentSetBytes,
    CollectorRewriteCount,
    ContinuationStorageCandidate,
    CallOpaqueRewriteCapability,
    NativeExitSubsitePhase,
    InterpreterProcessXExtentDistribution,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterStorageTournamentPacket {
    pub replay_semantics: &'static str,
    pub identity: JitCompileSourceIdentity,
    pub function_source: FunctionSourceIdentity,
    pub definition: NativeFunctionIdentity,
    pub product: NativeDiagnosticProduct,
    pub canonical_execution_instructions: u64,
    pub reachable_execution_instructions: u64,
    pub logical_x_extent_words: u64,
    pub logical_y_extent_words: u64,
    pub exact_continuation_x_words: u64,
    pub conservative_fallback_x_words: u64,
    pub suspension_spill_words: u64,
    pub actions: Vec<ExecutionAction>,
    pub effects: Vec<RegisterSemanticEffectSite>,
    pub statepoints: Vec<RegisterStatepointMask>,
    pub boundary_schedule: Vec<RegisterBoundaryReplaySite>,
    pub unresolved_outcomes: u64,
    pub current: CurrentRegisterStorageControl,
    pub candidates: Vec<RegisterStorageCandidatePacket>,
    pub unavailable: Vec<RegisterStorageUnavailable>,
}

impl RegisterStorageTournamentPacket {
    /// Returns the retained packet for one comparison candidate.
    ///
    /// # Panics
    ///
    /// Panics if a caller has removed the requested candidate from the public
    /// `candidates` collection. Tournament-produced packets contain all three
    /// candidates.
    #[must_use]
    pub fn candidate(
        &self,
        candidate: RegisterStorageCandidate,
    ) -> &RegisterStorageCandidatePacket {
        self.candidates
            .iter()
            .find(|packet| packet.candidate == candidate)
            .expect("every register-storage candidate is present")
    }

    #[must_use]
    pub fn conserves(&self) -> bool {
        self.candidates.len() == RegisterStorageCandidate::ALL.len()
            && self
                .candidates
                .iter()
                .all(|candidate| candidate.work.conserves())
            && self.candidates.windows(2).all(|pair| {
                pair[0].work.has_same_semantic_denominator(&pair[1].work)
                    && pair[0].work.replay_checksum == pair[1].work.replay_checksum
                    && pair[0].work.modeled_root_rewrite_x_words
                        == pair[1].work.modeled_root_rewrite_x_words
                    && pair[0].work.modeled_root_rewrite_y_words
                        == pair[1].work.modeled_root_rewrite_y_words
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum RegisterStorageTournamentError {
    #[error("compiler execution binding failed: {0}")]
    Binding(#[from] CompilerExecutionBindingError),
    #[error("current-native packet names a different function")]
    FunctionMismatch,
    #[error("current-native packet statepoints differ from compiler execution facts")]
    StatepointMismatch,
    #[error("current-native packet unresolved-outcome count differs from execution facts")]
    UnresolvedOutcomeMismatch,
    #[error("current-native packet must contain exactly one selected definition")]
    DefinitionShape,
    #[error("current-native X-home layout is internally inconsistent")]
    CurrentLayout,
    #[error("logical X extent {words} exceeds the current 1,024-word control")]
    XExtentTooLarge { words: u64 },
    #[error("shadow pool domain must be nonzero")]
    ZeroVmDomain,
    #[error("shadow storage arithmetic overflow")]
    ArithmeticOverflow,
    #[error("shadow pool cannot represent another slot index")]
    PoolIndexExhausted,
    #[error("shadow pool slot generation is exhausted")]
    PoolGenerationExhausted,
    #[error("shadow storage invariant failed: {0}")]
    ShadowInvariant(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PoolLease {
    domain: NonZeroU64,
    slot_plus_one: NonZeroU32,
    generation: NonZeroU32,
}

#[derive(Debug)]
struct PoolSlot {
    generation: NonZeroU32,
    leased: bool,
    retired: bool,
    next_free: Option<NonZeroU32>,
    words: Vec<u64>,
}

#[derive(Debug)]
struct ShadowWordPool {
    domain: NonZeroU64,
    slots: Vec<PoolSlot>,
    free_heads: [Option<NonZeroU32>; FULL_SCHEDULER_X_WORDS + 1],
}

impl ShadowWordPool {
    fn new(domain: NonZeroU64) -> Self {
        Self {
            domain,
            slots: Vec::new(),
            free_heads: [None; FULL_SCHEDULER_X_WORDS + 1],
        }
    }

    fn slot_plus_one(index: usize) -> Result<NonZeroU32, RegisterStorageTournamentError> {
        let index = index
            .checked_add(1)
            .ok_or(RegisterStorageTournamentError::PoolIndexExhausted)?;
        let index =
            u32::try_from(index).map_err(|_| RegisterStorageTournamentError::PoolIndexExhausted)?;
        NonZeroU32::new(index).ok_or(RegisterStorageTournamentError::PoolIndexExhausted)
    }

    fn acquire(
        &mut self,
        words: usize,
        work: &mut RegisterStorageWork,
    ) -> Result<PoolLease, RegisterStorageTournamentError> {
        if words > FULL_SCHEDULER_X_WORDS {
            return Err(RegisterStorageTournamentError::XExtentTooLarge {
                words: words as u64,
            });
        }
        work.pool_size_class_lookups += 1;
        if let Some(slot_plus_one) = self.free_heads[words].take() {
            let index = slot_plus_one.get() as usize - 1;
            let slot = self.slots.get_mut(index).ok_or(
                RegisterStorageTournamentError::ShadowInvariant(
                    "size-class head names an unknown pool slot",
                ),
            )?;
            if slot.leased || slot.retired || slot.words.len() != words {
                return Err(RegisterStorageTournamentError::ShadowInvariant(
                    "size-class head names an ineligible pool slot",
                ));
            }
            self.free_heads[words] = slot.next_free.take();
            slot.leased = true;
            work.pool_reuses += 1;
            return Ok(PoolLease {
                domain: self.domain,
                slot_plus_one,
                generation: slot.generation,
            });
        }

        let slot_plus_one = Self::slot_plus_one(self.slots.len())?;
        let generation = NonZeroU32::new(1).expect("one is nonzero");
        self.slots.push(PoolSlot {
            generation,
            leased: true,
            retired: false,
            next_free: None,
            words: vec![0; words],
        });
        work.pool_allocations += 1;
        work.allocated_payload_words += words as u64;
        Ok(PoolLease {
            domain: self.domain,
            slot_plus_one,
            generation,
        })
    }

    fn slot(&self, lease: PoolLease) -> Result<&PoolSlot, RegisterStorageTournamentError> {
        if lease.domain != self.domain {
            return Err(RegisterStorageTournamentError::ShadowInvariant(
                "cross-VM pool lease",
            ));
        }
        let index = lease.slot_plus_one.get() as usize - 1;
        let slot = self
            .slots
            .get(index)
            .ok_or(RegisterStorageTournamentError::ShadowInvariant(
                "unknown pool lease",
            ))?;
        if !slot.leased || slot.generation != lease.generation {
            return Err(RegisterStorageTournamentError::ShadowInvariant(
                "stale pool lease",
            ));
        }
        Ok(slot)
    }

    fn slot_mut(
        &mut self,
        lease: PoolLease,
    ) -> Result<&mut PoolSlot, RegisterStorageTournamentError> {
        if lease.domain != self.domain {
            return Err(RegisterStorageTournamentError::ShadowInvariant(
                "cross-VM pool lease",
            ));
        }
        let index = lease.slot_plus_one.get() as usize - 1;
        let slot =
            self.slots
                .get_mut(index)
                .ok_or(RegisterStorageTournamentError::ShadowInvariant(
                    "unknown pool lease",
                ))?;
        if !slot.leased || slot.generation != lease.generation {
            return Err(RegisterStorageTournamentError::ShadowInvariant(
                "stale pool lease",
            ));
        }
        Ok(slot)
    }

    fn read(&self, lease: PoolLease, index: usize) -> Result<u64, RegisterStorageTournamentError> {
        self.slot(lease)?.words.get(index).copied().ok_or(
            RegisterStorageTournamentError::ShadowInvariant("pool read outside extent"),
        )
    }

    fn write(
        &mut self,
        lease: PoolLease,
        index: usize,
        value: u64,
    ) -> Result<(), RegisterStorageTournamentError> {
        let word = self.slot_mut(lease)?.words.get_mut(index).ok_or(
            RegisterStorageTournamentError::ShadowInvariant("pool write outside extent"),
        )?;
        *word = value;
        Ok(())
    }

    fn release(
        &mut self,
        lease: PoolLease,
        work: &mut RegisterStorageWork,
    ) -> Result<(), RegisterStorageTournamentError> {
        let words = self.slot(lease)?.words.len();
        let prior_head = self.free_heads[words];
        let slot = self.slot_mut(lease)?;
        let next_generation = slot
            .generation
            .get()
            .checked_add(1)
            .and_then(NonZeroU32::new);
        let Some(next_generation) = next_generation else {
            slot.leased = false;
            slot.retired = true;
            slot.next_free = None;
            return Err(RegisterStorageTournamentError::PoolGenerationExhausted);
        };
        slot.next_free = prior_head;
        slot.generation = next_generation;
        slot.leased = false;
        self.free_heads[words] = Some(lease.slot_plus_one);
        work.pool_releases += 1;
        Ok(())
    }
}

#[repr(C)]
struct CompactSpillProcessLayout {
    lease: Option<PoolLease>,
    live_words: u16,
    capacity_words: u16,
}

#[repr(C)]
struct InlineProcessLayout {
    inline: [u64; PROCESS_INLINE_X_WORDS],
    overflow: Option<PoolLease>,
    live_words: u16,
    overflow_words: u16,
}

#[repr(C)]
struct FullSchedulerLayout {
    words: [u64; FULL_SCHEDULER_X_WORDS],
    owner: Option<NonZeroU64>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DirtySchedulerLayout {
    words: [u64; DIRTY_CACHE_X_WORDS],
    valid: u16,
    dirty: u16,
    rewrite_invalidated: u16,
    owner: Option<NonZeroU64>,
}

#[derive(Clone, Debug)]
struct BoundarySpec {
    site: RegisterBoundaryReplaySite,
    exact_x: Vec<u16>,
    exact_y: Vec<u16>,
    fallback: bool,
    mask_words: u64,
}

impl BoundarySpec {
    fn entry(arity: u32) -> Self {
        let exact_x = (0..arity)
            .map(|index| u16::try_from(index).expect("BEAM arity fits u16"))
            .collect::<Vec<_>>();
        let mask_words = dense_mask(&exact_x).len() as u64;
        Self {
            site: RegisterBoundaryReplaySite {
                replay_ordinal: 0,
                kind: RegisterBoundaryKind::Entry,
                instruction_source: None,
                native_source: None,
                subsite: None,
                phase: RegisterBoundaryReplayPhase::Entry,
                rewrite_capability: RegisterRootRewriteCapability::NoRewrite,
            },
            exact_x,
            exact_y: Vec::new(),
            fallback: false,
            mask_words,
        }
    }

    fn roots(&self, fallback_extent: usize) -> Vec<usize> {
        if self.fallback {
            (0..fallback_extent).collect()
        } else {
            self.exact_x.iter().map(|index| *index as usize).collect()
        }
    }

    fn y_roots(&self, fallback_extent: usize) -> Vec<usize> {
        if self.fallback {
            (0..fallback_extent).collect()
        } else {
            self.exact_y.iter().map(|index| *index as usize).collect()
        }
    }

    fn may_rewrite_roots(&self) -> bool {
        matches!(
            self.site.rewrite_capability,
            RegisterRootRewriteCapability::MayRewrite
                | RegisterRootRewriteCapability::ConservativeMayRewrite
        )
    }

    fn invalidates_hot_state(&self) -> bool {
        self.may_rewrite_roots()
            || self.site.rewrite_capability == RegisterRootRewriteCapability::LeavesNativeActivation
    }
}

#[derive(Debug)]
struct TournamentFacts<'a> {
    execution: &'a CompilerExecutionIr,
    current: &'a JitCurrentNativeObservationPacket,
    definition: &'a crate::JitCurrentNativeDefinitionSnapshot,
    statepoint_masks: Vec<RegisterStatepointMask>,
    boundaries: Vec<BoundarySpec>,
    logical_x_extent: usize,
    logical_y_extent: usize,
    exact_continuation_x_words: usize,
    conservative_fallback_x_words: usize,
    suspension_spill_words: usize,
}

impl TournamentFacts<'_> {
    fn entry_boundary(&self) -> &BoundarySpec {
        self.boundaries
            .first()
            .expect("the boundary schedule begins with entry")
    }

    fn boundaries_after(&self, source: InstructionSource) -> impl Iterator<Item = &BoundarySpec> {
        self.boundaries.iter().filter(move |boundary| {
            boundary.site.instruction_source == Some(source)
                && boundary.site.phase != RegisterBoundaryReplayPhase::Entry
        })
    }

    fn unattributed_boundaries(&self) -> impl Iterator<Item = &BoundarySpec> {
        self.boundaries.iter().filter(|boundary| {
            boundary.site.phase == RegisterBoundaryReplayPhase::UnattributedNativeExit
        })
    }
}

fn boundary_kind_for_reason(reason: StatepointReason) -> RegisterBoundaryKind {
    match reason {
        StatepointReason::GarbageCollection => RegisterBoundaryKind::GarbageCollection,
        StatepointReason::Call => RegisterBoundaryKind::Call,
        StatepointReason::OpaqueRuntime => RegisterBoundaryKind::OpaqueRuntime,
        StatepointReason::Suspension => RegisterBoundaryKind::Suspension,
        StatepointReason::MailboxCommit => RegisterBoundaryKind::MailboxCommit,
        StatepointReason::SendCommit => RegisterBoundaryKind::SendCommit,
    }
}

fn boundary_kind_for_exit(kind: NativeExitKind) -> RegisterBoundaryKind {
    match kind {
        NativeExitKind::Return => RegisterBoundaryKind::Return,
        NativeExitKind::Reduction => RegisterBoundaryKind::ReductionExit,
        NativeExitKind::Yield => RegisterBoundaryKind::YieldExit,
        NativeExitKind::Error => RegisterBoundaryKind::ErrorExit,
        NativeExitKind::Deopt => RegisterBoundaryKind::DeoptExit,
    }
}

fn dense_mask(indices: &[u16]) -> Vec<u64> {
    let Some(maximum) = indices.iter().copied().max() else {
        return Vec::new();
    };
    let mut words = vec![0_u64; maximum as usize / 64 + 1];
    for index in indices {
        words[*index as usize / 64] |= 1_u64 << (*index as usize % 64);
    }
    words
}

fn normalize_roots(roots: &StatepointRoots) -> (Vec<u16>, Vec<u16>, bool) {
    let mut x = Vec::new();
    let mut y = Vec::new();
    let unavailable = match roots {
        StatepointRoots::BackendDataflow => true,
        StatepointRoots::LiveXPrefix(live) => {
            x.extend((0..*live).map(|index| u16::try_from(index).expect("live X prefix fits u16")));
            false
        }
        StatepointRoots::Exact(registers) => {
            for register in registers.iter().copied() {
                match register {
                    Register::X(index) => x.push(index),
                    Register::Y(index) => y.push(index),
                }
            }
            false
        }
    };
    x.sort_unstable();
    x.dedup();
    y.sort_unstable();
    y.dedup();
    (x, y, unavailable)
}

fn source_offset(source: NativeSourceLocation) -> Option<usize> {
    match source {
        NativeSourceLocation::BeamInstruction { offset } => usize::try_from(offset).ok(),
        NativeSourceLocation::Synthetic {
            nearest_beam_offset,
            ..
        } => nearest_beam_offset.and_then(|offset| usize::try_from(offset).ok()),
    }
}

fn logical_extents(execution: &CompilerExecutionIr) -> (usize, usize) {
    fn observe(register: Register, x: &mut usize, y: &mut usize) {
        match register {
            Register::X(index) => *x = (*x).max(index as usize + 1),
            Register::Y(index) => *y = (*y).max(index as usize + 1),
        }
    }

    let mut x = execution.function.arity as usize;
    let mut y = 0_usize;
    for node in execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable())
    {
        for register in node
            .term_uses()
            .iter()
            .chain(node.term_definitions())
            .copied()
        {
            observe(register, &mut x, &mut y);
        }
        for action in node.actions() {
            for register in action.transfer.term_definitions().iter().copied() {
                observe(register, &mut x, &mut y);
            }
        }
        for statepoint in node.statepoints() {
            if let StatepointRoots::Exact(registers) = &statepoint.roots {
                for register in registers.iter().copied() {
                    observe(register, &mut x, &mut y);
                }
            }
            if let StatepointRoots::LiveXPrefix(live) = statepoint.roots {
                x = x.max(live as usize);
            }
        }
    }
    (x, y)
}

fn exact_return_mask(
    execution: &CompilerExecutionIr,
    offset: usize,
) -> Option<(Vec<u16>, Vec<u16>)> {
    let node = execution.instruction(dreamvm_ir::InstructionOffset::new(offset))?;
    if !node
        .actions()
        .iter()
        .any(|action| matches!(action.kind, ControlFlowEdgeKind::Return))
    {
        return None;
    }
    let mut x = Vec::new();
    let mut y = Vec::new();
    for register in node.term_uses().iter().copied() {
        match register {
            Register::X(index) => x.push(index),
            Register::Y(index) => y.push(index),
        }
    }
    x.sort_unstable();
    x.dedup();
    y.sort_unstable();
    y.dedup();
    Some((x, y))
}

fn statepoint_rewrite_capability(
    execution: &CompilerExecutionIr,
    statepoint: &ExecutionStatepoint,
) -> RegisterRootRewriteCapability {
    let has_heap_effect = execution
        .instruction(statepoint.source.offset)
        .is_some_and(|node| {
            node.effects().iter().any(|effect| {
                effect.subsite == statepoint.subsite
                    && matches!(effect.kind, SemanticEffectKind::Heap(_))
            })
        });
    if has_heap_effect || statepoint.reason == StatepointReason::GarbageCollection {
        return RegisterRootRewriteCapability::MayRewrite;
    }
    match statepoint.reason {
        StatepointReason::Call | StatepointReason::OpaqueRuntime | StatepointReason::Suspension => {
            RegisterRootRewriteCapability::ConservativeMayRewrite
        }
        StatepointReason::MailboxCommit | StatepointReason::SendCommit => {
            RegisterRootRewriteCapability::NoRewrite
        }
        StatepointReason::GarbageCollection => RegisterRootRewriteCapability::MayRewrite,
    }
}

fn exit_boundary_spec(
    execution: &CompilerExecutionIr,
    statepoint_masks: &[RegisterStatepointMask],
    exit: &crate::JitNativeSemanticExitSite,
    logical_x_extent: usize,
    logical_y_extent: usize,
    replay_ordinal: u64,
) -> BoundarySpec {
    let kind = boundary_kind_for_exit(exit.kind);
    let offset = source_offset(exit.source);
    let mut matching = offset
        .into_iter()
        .flat_map(|offset| {
            statepoint_masks
                .iter()
                .filter(move |mask| mask.statepoint.source.offset.index() == offset)
        })
        .collect::<Vec<_>>();
    let (exact_x, exact_y, fallback) = if matching.is_empty() {
        if exit.kind == NativeExitKind::Return {
            offset
                .and_then(|offset| exact_return_mask(execution, offset))
                .map_or((Vec::new(), Vec::new(), true), |(x, y)| (x, y, false))
        } else {
            (Vec::new(), Vec::new(), true)
        }
    } else if matching
        .iter()
        .any(|mask| mask.backend_dataflow_unavailable)
    {
        (Vec::new(), Vec::new(), true)
    } else {
        let mut x = matching
            .drain(..)
            .flat_map(|mask| mask.exact_x_roots.iter().copied())
            .collect::<Vec<_>>();
        let mut y = statepoint_masks
            .iter()
            .filter(|mask| {
                offset.is_some_and(|offset| mask.statepoint.source.offset.index() == offset)
            })
            .flat_map(|mask| mask.exact_y_roots.iter().copied())
            .collect::<Vec<_>>();
        x.sort_unstable();
        x.dedup();
        y.sort_unstable();
        y.dedup();
        (x, y, false)
    };
    let mask_words = if fallback {
        (logical_x_extent.div_ceil(64) + logical_y_extent.div_ceil(64)) as u64
    } else {
        (dense_mask(&exact_x).len() + dense_mask(&exact_y).len()) as u64
    };
    let instruction =
        offset.and_then(|offset| execution.instruction(dreamvm_ir::InstructionOffset::new(offset)));
    let instruction_source = instruction.map(|node| node.source);
    let attributed_to_replay = instruction.is_some_and(|node| node.is_reachable());
    BoundarySpec {
        site: RegisterBoundaryReplaySite {
            replay_ordinal,
            kind,
            instruction_source,
            native_source: Some(exit.source),
            subsite: None,
            phase: if attributed_to_replay {
                RegisterBoundaryReplayPhase::AfterInstructionStatepoints
            } else {
                RegisterBoundaryReplayPhase::UnattributedNativeExit
            },
            rewrite_capability: RegisterRootRewriteCapability::LeavesNativeActivation,
        },
        exact_x,
        exact_y,
        fallback,
        mask_words,
    }
}

fn facts<'a>(
    module: &'a DreamModule,
    execution: &'a CompilerExecutionIr,
    current: &'a JitCurrentNativeObservationPacket,
) -> Result<TournamentFacts<'a>, RegisterStorageTournamentError> {
    execution.bind(module)?;
    if current.identity.entry_label() != Some(execution.source.entry.0)
        || current.identity.arity() != execution.function.arity
        || current.identity.function().atom().as_str() != execution.function.function.as_str()
        || current.identity.module().atom().as_str() != execution.function.module.as_str()
    {
        return Err(RegisterStorageTournamentError::FunctionMismatch);
    }
    let semantic_statepoints = execution.statepoints().cloned().collect::<Vec<_>>();
    if current.semantic_statepoints != semantic_statepoints {
        return Err(RegisterStorageTournamentError::StatepointMismatch);
    }
    if current.unresolved_outcomes != execution.unresolved_outcomes().len() as u64 {
        return Err(RegisterStorageTournamentError::UnresolvedOutcomeMismatch);
    }
    let [definition] = current.definitions.as_slice() else {
        return Err(RegisterStorageTournamentError::DefinitionShape);
    };
    let expected_bytes = current
        .layouts
        .fixed_x_home_words
        .checked_mul(current.layouts.register_home_word.size() as u64)
        .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
    if expected_bytes != current.layouts.fixed_x_home_bytes
        || current.layouts.fixed_x_home_words != FULL_SCHEDULER_X_WORDS as u64
    {
        return Err(RegisterStorageTournamentError::CurrentLayout);
    }

    let (logical_x_extent, logical_y_extent) = logical_extents(execution);
    if logical_x_extent > FULL_SCHEDULER_X_WORDS {
        return Err(RegisterStorageTournamentError::XExtentTooLarge {
            words: logical_x_extent as u64,
        });
    }

    let statepoint_masks = semantic_statepoints
        .iter()
        .cloned()
        .map(|statepoint| {
            let (exact_x_roots, exact_y_roots, backend_dataflow_unavailable) =
                normalize_roots(&statepoint.roots);
            let x_mask_words = dense_mask(&exact_x_roots);
            let y_mask_words = dense_mask(&exact_y_roots);
            RegisterStatepointMask {
                statepoint,
                exact_x_roots,
                exact_y_roots,
                x_mask_words,
                y_mask_words,
                backend_dataflow_unavailable,
            }
        })
        .collect::<Vec<_>>();

    let mut boundaries = vec![BoundarySpec::entry(execution.function.arity)];
    for node in execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable())
    {
        for mask in statepoint_masks
            .iter()
            .filter(|mask| mask.statepoint.source == node.source)
        {
            boundaries.push(BoundarySpec {
                site: RegisterBoundaryReplaySite {
                    replay_ordinal: boundaries.len() as u64,
                    kind: boundary_kind_for_reason(mask.statepoint.reason),
                    instruction_source: Some(mask.statepoint.source),
                    native_source: None,
                    subsite: Some(mask.statepoint.subsite),
                    phase: RegisterBoundaryReplayPhase::AfterLogicalInstructionAccesses,
                    rewrite_capability: statepoint_rewrite_capability(execution, &mask.statepoint),
                },
                exact_x: mask.exact_x_roots.clone(),
                exact_y: mask.exact_y_roots.clone(),
                fallback: mask.backend_dataflow_unavailable,
                mask_words: if mask.backend_dataflow_unavailable {
                    (logical_x_extent.div_ceil(64) + logical_y_extent.div_ceil(64)) as u64
                } else {
                    mask.synchronization_mask_words()
                },
            });
        }
        for exit in definition
            .semantic_exits
            .iter()
            .filter(|exit| source_offset(exit.source) == Some(node.source.offset.index()))
        {
            boundaries.push(exit_boundary_spec(
                execution,
                &statepoint_masks,
                exit,
                logical_x_extent,
                logical_y_extent,
                boundaries.len() as u64,
            ));
        }
    }
    for exit in definition.semantic_exits.iter().filter(|exit| {
        let Some(offset) = source_offset(exit.source) else {
            return true;
        };
        !execution
            .instruction(dreamvm_ir::InstructionOffset::new(offset))
            .is_some_and(|node| node.is_reachable())
    }) {
        boundaries.push(exit_boundary_spec(
            execution,
            &statepoint_masks,
            exit,
            logical_x_extent,
            logical_y_extent,
            boundaries.len() as u64,
        ));
    }

    let exact_continuation_x_words = boundaries
        .iter()
        .filter(|boundary| !boundary.fallback)
        .flat_map(|boundary| boundary.exact_x.iter().copied())
        .max()
        .map_or(0, |index| index as usize + 1);
    let conservative_fallback_x_words = if boundaries.iter().any(|boundary| boundary.fallback) {
        logical_x_extent
    } else {
        0
    };
    let suspension_spill_words = exact_continuation_x_words.max(conservative_fallback_x_words);

    Ok(TournamentFacts {
        execution,
        current,
        definition,
        statepoint_masks,
        boundaries,
        logical_x_extent,
        logical_y_extent,
        exact_continuation_x_words,
        conservative_fallback_x_words,
        suspension_spill_words,
    })
}

fn initial_value(index: usize) -> u64 {
    0x1100_0000_0000_0000_u64 ^ index as u64
}

fn definition_value(source: InstructionSource, ordinal: usize, register: Register) -> u64 {
    let register_bits = match register {
        Register::X(index) => index as u64,
        Register::Y(index) => (1_u64 << 32) | index as u64,
    };
    0x2200_0000_0000_0000_u64
        ^ (source.offset.index() as u64).rotate_left(17)
        ^ (ordinal as u64).rotate_left(37)
        ^ register_bits
}

fn modeled_rewrite_value(boundary: &BoundarySpec, index: usize, is_y: bool, value: u64) -> u64 {
    let register_tag = if is_y { 1_u64 << 63 } else { 0 };
    value.rotate_left(11)
        ^ 0x3300_0000_0000_0000_u64
        ^ boundary.site.replay_ordinal.rotate_left(23)
        ^ register_tag
        ^ index as u64
}

fn rewrite_y_roots(
    facts: &TournamentFacts<'_>,
    boundary: &BoundarySpec,
    y: &mut [u64],
    work: &mut RegisterStorageWork,
) -> Result<(), RegisterStorageTournamentError> {
    for index in boundary.y_roots(facts.logical_y_extent) {
        let value = y
            .get_mut(index)
            .ok_or(RegisterStorageTournamentError::ShadowInvariant(
                "rewrite root exceeds logical Y extent",
            ))?;
        *value = modeled_rewrite_value(boundary, index, true, *value);
        work.modeled_root_rewrite_y_words += 1;
    }
    Ok(())
}

fn mix_checksum(checksum: &mut u64, value: u64) {
    *checksum = checksum.rotate_left(9) ^ value.wrapping_mul(0x9e37_79b9_7f4a_7c15);
}

fn record_boundary_shape(
    work: &mut RegisterStorageWork,
    boundary: &BoundarySpec,
    fallback_x_extent: usize,
    fallback_y_extent: usize,
) {
    let item = work.boundary_mut(boundary.site.kind);
    item.sites += 1;
    item.synchronization_mask_words += boundary.mask_words;
    if boundary.fallback {
        item.conservative_fallback_sites += 1;
        item.conservative_x_words += fallback_x_extent as u64;
        item.conservative_y_words += fallback_y_extent as u64;
    } else {
        item.exact_mask_sites += 1;
        item.exact_x_root_words += boundary.exact_x.len() as u64;
        item.exact_y_root_words += boundary.exact_y.len() as u64;
    }
    if boundary.may_rewrite_roots() {
        item.root_rewrite_sites += 1;
    }
    if boundary.site.rewrite_capability == RegisterRootRewriteCapability::ConservativeMayRewrite {
        item.conservative_root_rewrite_sites += 1;
    }
}

fn replay_y(
    y: &mut [u64],
    register: Register,
    value: Option<u64>,
    work: &mut RegisterStorageWork,
) -> Result<u64, RegisterStorageTournamentError> {
    let Register::Y(index) = register else {
        return Err(RegisterStorageTournamentError::ShadowInvariant(
            "X register reached Y replay",
        ));
    };
    let slot = y
        .get_mut(index as usize)
        .ok_or(RegisterStorageTournamentError::ShadowInvariant(
            "Y register outside logical extent",
        ))?;
    if let Some(value) = value {
        *slot = value;
        work.logical_y_stores += 1;
        work.process_stack_stores += 1;
    } else {
        work.logical_y_loads += 1;
        work.process_stack_loads += 1;
    }
    Ok(*slot)
}

fn reload_scheduler_bank_roots(
    roots: &[usize],
    suspension_spill_words: usize,
    pool: &ShadowWordPool,
    lease: PoolLease,
    bank: &mut FullSchedulerLayout,
    kind: RegisterBoundaryKind,
    work: &mut RegisterStorageWork,
) -> Result<(), RegisterStorageTournamentError> {
    for index in roots.iter().copied() {
        if index >= suspension_spill_words {
            return Err(RegisterStorageTournamentError::ShadowInvariant(
                "reload root exceeds suspension spill",
            ));
        }
        bank.words[index] = pool.read(lease, index)?;
        work.pooled_cold_x_loads += 1;
        work.scheduler_hot_x_stores += 1;
        work.boundary_mut(kind).reloaded_x_words += 1;
    }
    Ok(())
}

fn replay_scheduler_bank_boundary(
    facts: &TournamentFacts<'_>,
    boundary: &BoundarySpec,
    pool: &mut ShadowWordPool,
    lease: PoolLease,
    bank: &mut FullSchedulerLayout,
    y: &mut [u64],
    work: &mut RegisterStorageWork,
) -> Result<(), RegisterStorageTournamentError> {
    record_boundary_shape(
        work,
        boundary,
        facts.logical_x_extent,
        facts.logical_y_extent,
    );
    let roots = boundary.roots(facts.logical_x_extent);
    if boundary.site.kind == RegisterBoundaryKind::Entry {
        reload_scheduler_bank_roots(
            &roots,
            facts.suspension_spill_words,
            pool,
            lease,
            bank,
            boundary.site.kind,
            work,
        )?;
        return Ok(());
    }
    for index in roots.iter().copied() {
        if index >= facts.suspension_spill_words {
            return Err(RegisterStorageTournamentError::ShadowInvariant(
                "publication root exceeds suspension spill",
            ));
        }
        pool.write(lease, index, bank.words[index])?;
        work.scheduler_hot_x_loads += 1;
        work.pooled_cold_x_stores += 1;
        work.boundary_mut(boundary.site.kind).synchronized_x_words += 1;
    }
    if boundary.may_rewrite_roots() {
        for index in roots.iter().copied() {
            let value = pool.read(lease, index)?;
            pool.write(
                lease,
                index,
                modeled_rewrite_value(boundary, index, false, value),
            )?;
            work.modeled_root_rewrite_x_words += 1;
        }
        rewrite_y_roots(facts, boundary, y, work)?;
        reload_scheduler_bank_roots(
            &roots,
            facts.suspension_spill_words,
            pool,
            lease,
            bank,
            boundary.site.kind,
            work,
        )?;
    }
    Ok(())
}

fn replay_inline_boundary(
    facts: &TournamentFacts<'_>,
    boundary: &BoundarySpec,
    process: &mut InlineProcessLayout,
    pool: &mut ShadowWordPool,
    lease: Option<PoolLease>,
    y: &mut [u64],
    work: &mut RegisterStorageWork,
) -> Result<(), RegisterStorageTournamentError> {
    record_boundary_shape(
        work,
        boundary,
        facts.logical_x_extent,
        facts.logical_y_extent,
    );
    if boundary.may_rewrite_roots() {
        for index in boundary.roots(facts.logical_x_extent) {
            if index < PROCESS_INLINE_X_WORDS {
                process.inline[index] =
                    modeled_rewrite_value(boundary, index, false, process.inline[index]);
            } else {
                let lease = lease.ok_or(RegisterStorageTournamentError::ShadowInvariant(
                    "rewrite root requires an overflow lease",
                ))?;
                let overflow_index = index - PROCESS_INLINE_X_WORDS;
                let value = pool.read(lease, overflow_index)?;
                pool.write(
                    lease,
                    overflow_index,
                    modeled_rewrite_value(boundary, index, false, value),
                )?;
            }
            work.modeled_root_rewrite_x_words += 1;
        }
        rewrite_y_roots(facts, boundary, y, work)?;
    }
    Ok(())
}

fn replay_dirty_cache_boundary(
    facts: &TournamentFacts<'_>,
    boundary: &BoundarySpec,
    pool: &mut ShadowWordPool,
    lease: PoolLease,
    cache: &mut DirtySchedulerLayout,
    y: &mut [u64],
    work: &mut RegisterStorageWork,
) -> Result<(), RegisterStorageTournamentError> {
    record_boundary_shape(
        work,
        boundary,
        facts.logical_x_extent,
        facts.logical_y_extent,
    );
    let roots = boundary.roots(facts.logical_x_extent);
    for index in roots
        .iter()
        .copied()
        .filter(|index| *index < DIRTY_CACHE_X_WORDS)
    {
        let bit = 1_u16 << index;
        work.dirty_bit_tests += 1;
        if cache.dirty & bit != 0 {
            pool.write(lease, index, cache.words[index])?;
            cache.dirty &= !bit;
            work.dirty_bit_clears += 1;
            work.scheduler_hot_x_loads += 1;
            work.pooled_cold_x_stores += 1;
            work.boundary_mut(boundary.site.kind).synchronized_x_words += 1;
        }
    }
    if boundary.may_rewrite_roots() {
        for index in roots.iter().copied() {
            let value = pool.read(lease, index)?;
            pool.write(
                lease,
                index,
                modeled_rewrite_value(boundary, index, false, value),
            )?;
            work.modeled_root_rewrite_x_words += 1;
        }
        rewrite_y_roots(facts, boundary, y, work)?;
    }
    if boundary.site.rewrite_capability == RegisterRootRewriteCapability::LeavesNativeActivation {
        let mut exited = *cache;
        let invalidated = exited.valid.count_ones() as u64;
        exited.valid = 0;
        exited.dirty = 0;
        exited.rewrite_invalidated = 0;
        exited.owner = None;
        debug_assert_eq!(exited.valid, 0);
        debug_assert!(exited.owner.is_none());
        work.activation_exit_fork_sites += 1;
        work.activation_exit_fork_invalidated_words += invalidated;
        work.boundary_mut(boundary.site.kind).cache_invalidations += invalidated;
    } else if boundary.invalidates_hot_state() {
        let mut invalidated = 0_u64;
        for index in roots
            .into_iter()
            .filter(|index| *index < DIRTY_CACHE_X_WORDS)
        {
            let bit = 1_u16 << index;
            if cache.valid & bit != 0 {
                cache.valid &= !bit;
                cache.dirty &= !bit;
                if boundary.may_rewrite_roots() {
                    cache.rewrite_invalidated |= bit;
                }
                invalidated += 1;
            }
        }
        work.boundary_mut(boundary.site.kind).cache_invalidations += invalidated;
    }
    Ok(())
}

fn run_scheduler_bank(
    facts: &TournamentFacts<'_>,
    domain: NonZeroU64,
) -> Result<RegisterStorageWork, RegisterStorageTournamentError> {
    let mut work = RegisterStorageWork::default();
    let mut pool = ShadowWordPool::new(domain);
    let lease = pool.acquire(facts.suspension_spill_words, &mut work)?;
    for index in 0..facts.suspension_spill_words {
        pool.write(lease, index, initial_value(index))?;
    }
    let mut bank = Box::new(FullSchedulerLayout {
        words: [0; FULL_SCHEDULER_X_WORDS],
        owner: Some(domain),
    });
    for index in 0..facts.logical_x_extent {
        bank.words[index] = initial_value(index);
    }
    let mut y = (0..facts.logical_y_extent)
        .map(initial_value)
        .collect::<Vec<_>>();

    replay_scheduler_bank_boundary(
        facts,
        facts.entry_boundary(),
        &mut pool,
        lease,
        &mut bank,
        &mut y,
        &mut work,
    )?;

    for node in facts
        .execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable())
    {
        for register in node.term_uses().iter().copied() {
            let value = match register {
                Register::X(index) => {
                    work.logical_x_loads += 1;
                    work.scheduler_hot_x_loads += 1;
                    bank.words[index as usize]
                }
                Register::Y(_) => replay_y(&mut y, register, None, &mut work)?,
            };
            mix_checksum(&mut work.replay_checksum, value);
        }
        for (ordinal, register) in node.term_definitions().iter().copied().enumerate() {
            let value = definition_value(node.source, ordinal, register);
            match register {
                Register::X(index) => {
                    work.logical_x_stores += 1;
                    work.scheduler_hot_x_stores += 1;
                    bank.words[index as usize] = value;
                }
                Register::Y(_) => {
                    replay_y(&mut y, register, Some(value), &mut work)?;
                }
            }
        }
        for boundary in facts.boundaries_after(node.source) {
            replay_scheduler_bank_boundary(
                facts, boundary, &mut pool, lease, &mut bank, &mut y, &mut work,
            )?;
        }
    }
    for boundary in facts.unattributed_boundaries() {
        replay_scheduler_bank_boundary(
            facts, boundary, &mut pool, lease, &mut bank, &mut y, &mut work,
        )?;
    }
    pool.release(lease, &mut work)?;
    Ok(work)
}

fn run_inline_overflow(
    facts: &TournamentFacts<'_>,
    domain: NonZeroU64,
) -> Result<RegisterStorageWork, RegisterStorageTournamentError> {
    let mut work = RegisterStorageWork::default();
    let mut pool = ShadowWordPool::new(domain);
    let overflow_words = facts
        .logical_x_extent
        .saturating_sub(PROCESS_INLINE_X_WORDS);
    let lease = if overflow_words > 0 {
        Some(pool.acquire(overflow_words, &mut work)?)
    } else {
        None
    };
    let mut process = InlineProcessLayout {
        inline: [0; PROCESS_INLINE_X_WORDS],
        overflow: lease,
        live_words: facts.suspension_spill_words as u16,
        overflow_words: overflow_words as u16,
    };
    for index in 0..facts.logical_x_extent {
        if index < PROCESS_INLINE_X_WORDS {
            process.inline[index] = initial_value(index);
        } else {
            pool.write(
                lease.expect("overflow lease exists"),
                index - PROCESS_INLINE_X_WORDS,
                initial_value(index),
            )?;
        }
    }
    let mut y = (0..facts.logical_y_extent)
        .map(initial_value)
        .collect::<Vec<_>>();

    replay_inline_boundary(
        facts,
        facts.entry_boundary(),
        &mut process,
        &mut pool,
        lease,
        &mut y,
        &mut work,
    )?;

    for node in facts
        .execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable())
    {
        for register in node.term_uses().iter().copied() {
            let value = match register {
                Register::X(index) if (index as usize) < PROCESS_INLINE_X_WORDS => {
                    work.logical_x_loads += 1;
                    work.process_inline_x_loads += 1;
                    process.inline[index as usize]
                }
                Register::X(index) => {
                    work.logical_x_loads += 1;
                    work.pooled_cold_x_loads += 1;
                    work.direct_pooled_x_loads += 1;
                    pool.read(
                        lease.expect("overflow lease exists"),
                        index as usize - PROCESS_INLINE_X_WORDS,
                    )?
                }
                Register::Y(_) => replay_y(&mut y, register, None, &mut work)?,
            };
            mix_checksum(&mut work.replay_checksum, value);
        }
        for (ordinal, register) in node.term_definitions().iter().copied().enumerate() {
            let value = definition_value(node.source, ordinal, register);
            match register {
                Register::X(index) if (index as usize) < PROCESS_INLINE_X_WORDS => {
                    work.logical_x_stores += 1;
                    work.process_inline_x_stores += 1;
                    process.inline[index as usize] = value;
                }
                Register::X(index) => {
                    work.logical_x_stores += 1;
                    work.pooled_cold_x_stores += 1;
                    work.direct_pooled_x_stores += 1;
                    pool.write(
                        lease.expect("overflow lease exists"),
                        index as usize - PROCESS_INLINE_X_WORDS,
                        value,
                    )?;
                }
                Register::Y(_) => {
                    replay_y(&mut y, register, Some(value), &mut work)?;
                }
            }
        }
        for boundary in facts.boundaries_after(node.source) {
            replay_inline_boundary(
                facts,
                boundary,
                &mut process,
                &mut pool,
                lease,
                &mut y,
                &mut work,
            )?;
        }
    }
    for boundary in facts.unattributed_boundaries() {
        replay_inline_boundary(
            facts,
            boundary,
            &mut process,
            &mut pool,
            lease,
            &mut y,
            &mut work,
        )?;
    }
    if let Some(lease) = lease {
        pool.release(lease, &mut work)?;
    }
    Ok(work)
}

fn run_dirty_cache(
    facts: &TournamentFacts<'_>,
    domain: NonZeroU64,
) -> Result<RegisterStorageWork, RegisterStorageTournamentError> {
    let mut work = RegisterStorageWork::default();
    let mut pool = ShadowWordPool::new(domain);
    let running_words = facts.logical_x_extent.max(facts.suspension_spill_words);
    let lease = pool.acquire(running_words, &mut work)?;
    for index in 0..running_words {
        pool.write(lease, index, initial_value(index))?;
    }
    let mut cache = DirtySchedulerLayout {
        words: [0; DIRTY_CACHE_X_WORDS],
        valid: 0,
        dirty: 0,
        rewrite_invalidated: 0,
        owner: Some(domain),
    };
    let mut y = (0..facts.logical_y_extent)
        .map(initial_value)
        .collect::<Vec<_>>();

    replay_dirty_cache_boundary(
        facts,
        facts.entry_boundary(),
        &mut pool,
        lease,
        &mut cache,
        &mut y,
        &mut work,
    )?;

    for node in facts
        .execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable())
    {
        for register in node.term_uses().iter().copied() {
            let value = match register {
                Register::X(index) if (index as usize) < DIRTY_CACHE_X_WORDS => {
                    let bit = 1_u16 << index;
                    work.logical_x_loads += 1;
                    work.cache_validity_tests += 1;
                    if cache.valid & bit == 0 {
                        cache.words[index as usize] = pool.read(lease, index as usize)?;
                        cache.valid |= bit;
                        if cache.rewrite_invalidated & bit != 0 {
                            cache.rewrite_invalidated &= !bit;
                            work.cache_reloads_after_boundary += 1;
                        }
                        work.cache_misses += 1;
                        work.cache_fills += 1;
                        work.pooled_cold_x_loads += 1;
                        work.scheduler_hot_x_stores += 1;
                    } else {
                        work.cache_hits += 1;
                    }
                    work.scheduler_hot_x_loads += 1;
                    cache.words[index as usize]
                }
                Register::X(index) => {
                    work.logical_x_loads += 1;
                    work.pooled_cold_x_loads += 1;
                    work.direct_pooled_x_loads += 1;
                    pool.read(lease, index as usize)?
                }
                Register::Y(_) => replay_y(&mut y, register, None, &mut work)?,
            };
            mix_checksum(&mut work.replay_checksum, value);
        }
        for (ordinal, register) in node.term_definitions().iter().copied().enumerate() {
            let value = definition_value(node.source, ordinal, register);
            match register {
                Register::X(index) if (index as usize) < DIRTY_CACHE_X_WORDS => {
                    let bit = 1_u16 << index;
                    work.logical_x_stores += 1;
                    work.scheduler_hot_x_stores += 1;
                    cache.words[index as usize] = value;
                    cache.valid |= bit;
                    cache.rewrite_invalidated &= !bit;
                    if cache.dirty & bit == 0 {
                        cache.dirty |= bit;
                        work.dirty_bit_sets += 1;
                    }
                }
                Register::X(index) => {
                    work.logical_x_stores += 1;
                    work.pooled_cold_x_stores += 1;
                    work.direct_pooled_x_stores += 1;
                    pool.write(lease, index as usize, value)?;
                }
                Register::Y(_) => {
                    replay_y(&mut y, register, Some(value), &mut work)?;
                }
            }
        }
        for boundary in facts.boundaries_after(node.source) {
            replay_dirty_cache_boundary(
                facts, boundary, &mut pool, lease, &mut cache, &mut y, &mut work,
            )?;
        }
    }
    for boundary in facts.unattributed_boundaries() {
        replay_dirty_cache_boundary(
            facts, boundary, &mut pool, lease, &mut cache, &mut y, &mut work,
        )?;
    }

    if running_words > facts.suspension_spill_words {
        work.compacted_payload_words += (running_words - facts.suspension_spill_words) as u64;
    }
    pool.release(lease, &mut work)?;
    Ok(work)
}

fn checked_bytes(words: u64) -> Result<u64, RegisterStorageTournamentError> {
    words
        .checked_mul(REGISTER_WORD_BYTES)
        .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)
}

fn candidate_memory(
    candidate: RegisterStorageCandidate,
    facts: &TournamentFacts<'_>,
) -> Result<RegisterStorageMemory, RegisterStorageTournamentError> {
    let (
        interpreter_shadow_process_layout_bytes,
        selected_suspended_process_layout_bytes,
        process_inline_x_payload_bytes,
        suspension_spill_words,
        running_pool_words,
        per_scheduler_hot_layout_bytes,
    ) = match candidate {
        RegisterStorageCandidate::SchedulerBankCompactSpill => (
            size_of::<CompactSpillProcessLayout>() as u64,
            size_of::<CompactSpillProcessLayout>() as u64,
            0,
            facts.suspension_spill_words as u64,
            facts.suspension_spill_words as u64,
            size_of::<FullSchedulerLayout>() as u64,
        ),
        RegisterStorageCandidate::ProcessInlinePooledOverflow => (
            size_of::<InlineProcessLayout>() as u64,
            size_of::<InlineProcessLayout>() as u64,
            checked_bytes(PROCESS_INLINE_X_WORDS as u64)?,
            facts.suspension_spill_words as u64,
            facts
                .logical_x_extent
                .saturating_sub(PROCESS_INLINE_X_WORDS) as u64,
            0,
        ),
        RegisterStorageCandidate::HybridDirtySchedulerCache => (
            size_of::<CompactSpillProcessLayout>() as u64,
            size_of::<CompactSpillProcessLayout>() as u64,
            0,
            facts.suspension_spill_words as u64,
            facts.logical_x_extent.max(facts.suspension_spill_words) as u64,
            size_of::<DirtySchedulerLayout>() as u64,
        ),
    };
    let suspension_spill_payload_bytes = checked_bytes(suspension_spill_words)?;
    let running_pool_payload_bytes = checked_bytes(running_pool_words)?;
    let suspended_pool_words = match candidate {
        RegisterStorageCandidate::ProcessInlinePooledOverflow => {
            suspension_spill_words.saturating_sub(PROCESS_INLINE_X_WORDS as u64)
        }
        RegisterStorageCandidate::SchedulerBankCompactSpill
        | RegisterStorageCandidate::HybridDirtySchedulerCache => suspension_spill_words,
    };
    let suspended_pool_payload_bytes = checked_bytes(suspended_pool_words)?;
    let per_vm_pool_control_bytes = size_of::<ShadowWordPool>() as u64;
    let retained_pool_slot_metadata_bytes = size_of::<PoolSlot>() as u64;
    let per_vm_scheduler_bytes = per_scheduler_hot_layout_bytes
        .checked_mul(TOURNAMENT_SCHEDULERS_PER_VM)
        .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
    let current_x_bytes = facts.current.layouts.fixed_x_home_bytes;
    let current_x_owner_bytes = size_of::<Vec<Term>>() as u64;
    let current_interpreter_payload_bytes = checked_bytes(X_REG_INITIAL as u64)?;
    let retains_pool_slot = suspended_pool_words > 0;
    let mut densities = Vec::new();
    for processes in DENSITY_PROCESS_COUNTS {
        for population in [
            RegisterDensityPopulation::InterpreterOnlyShadow,
            RegisterDensityPopulation::SelectedFunctionSuspendedReplacement,
        ] {
            let (
                relationship,
                process_layout,
                cold_payload,
                retained_pool_slots,
                first_touch_allocations,
                current_control_payload,
            ) = match population {
                RegisterDensityPopulation::InterpreterOnlyShadow => (
                    RegisterDensityRelationship::AdditiveToCurrentInterpreter,
                    interpreter_shadow_process_layout_bytes,
                    0,
                    0,
                    0,
                    current_interpreter_payload_bytes,
                ),
                RegisterDensityPopulation::SelectedFunctionSuspendedReplacement => (
                    RegisterDensityRelationship::ReplacesCurrentXStorage,
                    selected_suspended_process_layout_bytes,
                    suspended_pool_payload_bytes,
                    u64::from(retains_pool_slot) * processes,
                    u64::from(retains_pool_slot),
                    current_x_bytes,
                ),
            };
            let process_layout_bytes = process_layout
                .checked_mul(processes)
                .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
            let process_cold_payload_bytes = cold_payload
                .checked_mul(processes)
                .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
            let per_vm_pool_slot_metadata_bytes = retained_pool_slot_metadata_bytes
                .checked_mul(retained_pool_slots)
                .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
            let per_vm_pool_bytes = per_vm_pool_control_bytes
                .checked_add(per_vm_pool_slot_metadata_bytes)
                .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
            let candidate_attributed_bytes = process_layout_bytes
                .checked_add(process_cold_payload_bytes)
                .and_then(|bytes| bytes.checked_add(per_vm_pool_bytes))
                .and_then(|bytes| bytes.checked_add(per_vm_scheduler_bytes))
                .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
            let current_control_x_attributed_bytes = current_x_owner_bytes
                .checked_add(current_control_payload)
                .and_then(|bytes| bytes.checked_mul(processes))
                .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?;
            let effective_attributed_bytes = match relationship {
                RegisterDensityRelationship::AdditiveToCurrentInterpreter => {
                    candidate_attributed_bytes
                        .checked_add(current_control_x_attributed_bytes)
                        .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?
                }
                RegisterDensityRelationship::ReplacesCurrentXStorage => candidate_attributed_bytes,
            };
            densities.push(RegisterStorageDensity {
                population,
                relationship,
                processes,
                process_layout_bytes,
                process_cold_payload_bytes,
                retained_pool_slots,
                per_vm_pool_control_bytes,
                per_vm_pool_slot_metadata_bytes,
                per_vm_pool_bytes,
                per_vm_scheduler_bytes,
                candidate_attributed_bytes,
                effective_attributed_bytes,
                first_touch_allocations: first_touch_allocations * processes,
                current_control_x_owner_bytes: current_x_owner_bytes
                    .checked_mul(processes)
                    .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?,
                current_control_x_payload_bytes: current_control_payload
                    .checked_mul(processes)
                    .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?,
                current_control_x_attributed_bytes,
            });
        }
    }
    Ok(RegisterStorageMemory {
        scheduler_ownership: "per_vm_scheduler",
        process_ownership_seam: "inline_optional_pool_lease",
        current_x_storage_dependency: "shadow_is_additive_replacement_requires_interpreter_and_native_migration",
        pool_ownership: "per_vm_shared_shadow_pool",
        pool_synchronization: "unmodeled",
        pool_lookup_strategy: "direct_exact_extent_free_head_local_shadow_only",
        schedulers_per_vm: TOURNAMENT_SCHEDULERS_PER_VM,
        interpreter_shadow_process_layout_bytes,
        selected_suspended_process_layout_bytes,
        process_inline_x_payload_bytes,
        suspension_spill_words,
        suspension_spill_payload_bytes,
        running_pool_words,
        running_pool_payload_bytes,
        per_vm_pool_control_bytes,
        retained_pool_slot_metadata_bytes,
        per_scheduler_hot_layout_bytes,
        densities,
    })
}

fn verdict(candidate: RegisterStorageCandidate) -> RegisterStorageVerdict {
    match candidate {
        RegisterStorageCandidate::SchedulerBankCompactSpill => {
            RegisterStorageVerdict::ProvisionalLeader
        }
        RegisterStorageCandidate::ProcessInlinePooledOverflow => {
            RegisterStorageVerdict::RetainedCounterfactual
        }
        RegisterStorageCandidate::HybridDirtySchedulerCache => {
            RegisterStorageVerdict::RetainedChallenger
        }
    }
}

/// Runs the safe, stopped-boundary storage comparison.
///
/// # Errors
///
/// Returns an error when the semantic and current-native packets do not bind
/// to the same module definition, when a layout or arithmetic bound fails, or
/// when a shadow ownership invariant is violated.
pub fn run_register_storage_tournament(
    module: &DreamModule,
    execution: &CompilerExecutionIr,
    current: &JitCurrentNativeObservationPacket,
    vm_domain: u64,
) -> Result<RegisterStorageTournamentPacket, RegisterStorageTournamentError> {
    let domain = NonZeroU64::new(vm_domain).ok_or(RegisterStorageTournamentError::ZeroVmDomain)?;
    let facts = facts(module, execution, current)?;
    let mut candidates = Vec::new();
    for candidate in RegisterStorageCandidate::ALL {
        let work = match candidate {
            RegisterStorageCandidate::SchedulerBankCompactSpill => {
                run_scheduler_bank(&facts, domain)?
            }
            RegisterStorageCandidate::ProcessInlinePooledOverflow => {
                run_inline_overflow(&facts, domain)?
            }
            RegisterStorageCandidate::HybridDirtySchedulerCache => run_dirty_cache(&facts, domain)?,
        };
        candidates.push(RegisterStorageCandidatePacket {
            candidate,
            verdict: verdict(candidate),
            work,
            memory: candidate_memory(candidate, &facts)?,
        });
    }

    let effects = execution
        .instructions()
        .iter()
        .flat_map(|node| {
            node.effects()
                .iter()
                .copied()
                .map(move |effect| RegisterSemanticEffectSite {
                    source: node.source,
                    effect,
                })
        })
        .collect::<Vec<_>>();
    let current_control = CurrentRegisterStorageControl {
        interpreter_initial_x_words: X_REG_INITIAL as u64,
        interpreter_initial_x_bytes: checked_bytes(X_REG_INITIAL as u64)?,
        interpreter_initial_x_attributed_bytes: (size_of::<Vec<Term>>() as u64)
            .checked_add(checked_bytes(X_REG_INITIAL as u64)?)
            .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?,
        process_x_home_owner_bytes: size_of::<Vec<Term>>() as u64,
        process_x_home_words: current.layouts.fixed_x_home_words,
        process_x_home_bytes: current.layouts.fixed_x_home_bytes,
        process_x_home_attributed_bytes: (size_of::<Vec<Term>>() as u64)
            .checked_add(current.layouts.fixed_x_home_bytes)
            .ok_or(RegisterStorageTournamentError::ArithmeticOverflow)?,
        scratch_y_home_words: current.layouts.scratch_y_home_words,
        scratch_y_home_bytes: current.layouts.scratch_y_home_bytes,
        scratch_continuation_words: current.layouts.scratch_continuation_words,
        scratch_continuation_bytes: current.layouts.scratch_continuation_bytes,
        emitted_memory_loads: facts.definition.memory_load_instructions,
        emitted_memory_stores: facts.definition.memory_store_instructions,
        full_publications: facts.definition.full_register_publications,
        partial_publications: facts.definition.partial_publications.clone(),
        unavailable: current.unavailable.clone(),
    };
    let has_backend_dataflow = facts
        .statepoint_masks
        .iter()
        .any(|mask| mask.backend_dataflow_unavailable);
    let has_unknown_exit = facts.boundaries.iter().any(|boundary| {
        boundary.fallback
            && matches!(
                boundary.site.kind,
                RegisterBoundaryKind::Return
                    | RegisterBoundaryKind::ReductionExit
                    | RegisterBoundaryKind::YieldExit
                    | RegisterBoundaryKind::ErrorExit
                    | RegisterBoundaryKind::DeoptExit
            )
    });
    let has_conservative_rewrite = facts.boundaries.iter().any(|boundary| {
        boundary.site.rewrite_capability == RegisterRootRewriteCapability::ConservativeMayRewrite
    });
    let boundary_schedule = facts
        .boundaries
        .iter()
        .map(|boundary| boundary.site)
        .collect::<Vec<_>>();
    let mut unavailable = vec![
        RegisterStorageUnavailable::BackendPhysicalSpills,
        RegisterStorageUnavailable::BackendStackMaps,
        RegisterStorageUnavailable::DynamicSiteFrequency,
        RegisterStorageUnavailable::AllocatorOverhead,
        RegisterStorageUnavailable::PoolSlotVectorCapacitySlack,
        RegisterStorageUnavailable::PoolPayloadVectorCapacitySlack,
        RegisterStorageUnavailable::PoolAllocationHeaders,
        RegisterStorageUnavailable::PoolSynchronization,
        RegisterStorageUnavailable::RemotePoolReleaseRouting,
        RegisterStorageUnavailable::ResidentSetBytes,
        RegisterStorageUnavailable::CollectorRewriteCount,
        RegisterStorageUnavailable::ContinuationStorageCandidate,
        RegisterStorageUnavailable::InterpreterProcessXExtentDistribution,
    ];
    if has_backend_dataflow {
        unavailable.insert(0, RegisterStorageUnavailable::BackendDataflowRootMasks);
    }
    if has_unknown_exit {
        unavailable.insert(1, RegisterStorageUnavailable::NativeExitRootMasks);
    }
    if has_conservative_rewrite {
        unavailable.push(RegisterStorageUnavailable::CallOpaqueRewriteCapability);
    }
    if !facts.definition.semantic_exits.is_empty() {
        unavailable.push(RegisterStorageUnavailable::NativeExitSubsitePhase);
    }

    let packet = RegisterStorageTournamentPacket {
        replay_semantics: "one_static_visit_per_reachable_site_in_canonical_source_order",
        identity: current.identity.clone(),
        function_source: execution.source,
        definition: facts.definition.definition,
        product: facts.definition.product,
        canonical_execution_instructions: execution.instructions().len() as u64,
        reachable_execution_instructions: execution
            .instructions()
            .iter()
            .filter(|node| node.is_reachable())
            .count() as u64,
        logical_x_extent_words: facts.logical_x_extent as u64,
        logical_y_extent_words: facts.logical_y_extent as u64,
        exact_continuation_x_words: facts.exact_continuation_x_words as u64,
        conservative_fallback_x_words: facts.conservative_fallback_x_words as u64,
        suspension_spill_words: facts.suspension_spill_words as u64,
        actions: execution.actions().cloned().collect(),
        effects,
        statepoints: facts.statepoint_masks,
        boundary_schedule,
        unresolved_outcomes: execution.unresolved_outcomes().len() as u64,
        current: current_control,
        candidates,
        unavailable,
    };
    if !packet.conserves() {
        return Err(RegisterStorageTournamentError::ShadowInvariant(
            "candidate replay conservation",
        ));
    }
    Ok(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_rejects_cross_vm_and_stale_leases_and_reuses_exact_extents() {
        let domain_a = NonZeroU64::new(1).unwrap();
        let domain_b = NonZeroU64::new(2).unwrap();
        let mut work = RegisterStorageWork::default();
        let mut pool_a = ShadowWordPool::new(domain_a);
        let pool_b = ShadowWordPool::new(domain_b);
        let lease_a = pool_a.acquire(17, &mut work).unwrap();
        assert!(matches!(
            pool_b.read(lease_a, 0),
            Err(RegisterStorageTournamentError::ShadowInvariant(
                "cross-VM pool lease"
            ))
        ));
        pool_a.release(lease_a, &mut work).unwrap();
        assert!(matches!(
            pool_a.read(lease_a, 0),
            Err(RegisterStorageTournamentError::ShadowInvariant(
                "stale pool lease"
            ))
        ));
        let lease_b = pool_a.acquire(17, &mut work).unwrap();
        assert_ne!(lease_a.generation, lease_b.generation);
        assert_eq!(work.pool_allocations, 1);
        assert_eq!(work.pool_reuses, 1);
        assert_eq!(work.pool_size_class_lookups, 2);
        pool_a.release(lease_b, &mut work).unwrap();
        assert_eq!(work.pool_releases, 2);
    }

    #[test]
    fn pool_terminalizes_an_exhausted_generation() {
        let domain = NonZeroU64::new(1).unwrap();
        let mut work = RegisterStorageWork::default();
        let mut pool = ShadowWordPool::new(domain);
        let lease = pool.acquire(9, &mut work).unwrap();
        let exhausted_generation = NonZeroU32::new(u32::MAX).unwrap();
        pool.slots[0].generation = exhausted_generation;
        let exhausted_lease = PoolLease {
            generation: exhausted_generation,
            ..lease
        };

        assert_eq!(
            pool.release(exhausted_lease, &mut work),
            Err(RegisterStorageTournamentError::PoolGenerationExhausted)
        );
        assert!(pool.slots[0].retired);
        assert!(!pool.slots[0].leased);
        assert!(matches!(
            pool.read(exhausted_lease, 0),
            Err(RegisterStorageTournamentError::ShadowInvariant(
                "stale pool lease"
            ))
        ));

        let replacement = pool.acquire(9, &mut work).unwrap();
        assert_ne!(replacement.slot_plus_one, exhausted_lease.slot_plus_one);
        pool.release(replacement, &mut work).unwrap();
    }

    #[test]
    fn pool_rejects_unrepresentable_slot_indices() {
        let index = usize::try_from(u32::MAX).unwrap();
        assert_eq!(
            ShadowWordPool::slot_plus_one(index),
            Err(RegisterStorageTournamentError::PoolIndexExhausted)
        );
    }

    #[test]
    fn dense_masks_preserve_sparse_word_positions() {
        assert_eq!(dense_mask(&[]), Vec::<u64>::new());
        assert_eq!(dense_mask(&[0, 2, 65]), vec![0b101, 0b10]);
    }

    #[test]
    fn scheduler_entry_reload_uses_sparse_root_indices() {
        let domain = NonZeroU64::new(1).unwrap();
        let mut work = RegisterStorageWork::default();
        let mut pool = ShadowWordPool::new(domain);
        let lease = pool.acquire(8, &mut work).unwrap();
        pool.write(lease, 2, 0x22).unwrap();
        pool.write(lease, 7, 0x77).unwrap();
        let mut bank = Box::new(FullSchedulerLayout {
            words: [0; FULL_SCHEDULER_X_WORDS],
            owner: Some(domain),
        });

        reload_scheduler_bank_roots(
            &[2, 7],
            8,
            &pool,
            lease,
            &mut bank,
            RegisterBoundaryKind::Entry,
            &mut work,
        )
        .unwrap();

        assert_eq!(bank.words[0], 0);
        assert_eq!(bank.words[2], 0x22);
        assert_eq!(bank.words[7], 0x77);
        assert_eq!(work.pooled_cold_x_loads, 2);
        assert_eq!(work.scheduler_hot_x_stores, 2);
        assert_eq!(
            work.boundary(RegisterBoundaryKind::Entry).reloaded_x_words,
            2
        );
    }
}
