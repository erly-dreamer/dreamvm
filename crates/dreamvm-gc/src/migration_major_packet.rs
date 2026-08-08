//! Safe, counter-first major-collection and density-envelope packet.
//!
//! This maintainer-only module uses the selected [`ObjectStorageWord`] bits in
//! concrete fixed-size word blocks. It never constructs a production `Term`,
//! mutates [`crate::ProcessHeap`], or enters either production collector.

#![allow(missing_docs)]

use core::mem::size_of;
use std::collections::VecDeque;
use std::ptr::NonNull;

use dreamvm_term::{
    DecodedExecutionWord, DirectKind, ExecutionWord, ExecutionWordError, ExecutionWordProof,
    ExternalKind, ObjectKind, ObjectStorageControl, ObjectStorageWord, execution_word_proof,
};

fn word_proof() -> ExecutionWordProof {
    execution_word_proof()
}

trait ProofExecutionWordExt {
    fn raw(self) -> u64;
}

impl ProofExecutionWordExt for ExecutionWord {
    fn raw(self) -> u64 {
        word_proof().execution_bits(self)
    }
}

trait ProofObjectStorageWordExt {
    fn raw(self) -> u64;
    fn decode_control(self) -> Result<ObjectStorageControl, ExecutionWordError>;
    fn decode_execution(self) -> Result<ExecutionWord, ExecutionWordError>;
}

impl ProofObjectStorageWordExt for ObjectStorageWord {
    fn raw(self) -> u64 {
        word_proof().object_bits(self)
    }

    fn decode_control(self) -> Result<ObjectStorageControl, ExecutionWordError> {
        word_proof().classify_control(self)
    }

    fn decode_execution(self) -> Result<ExecutionWord, ExecutionWordError> {
        word_proof().classify_execution_storage(self)
    }
}

const SCHEMA: &str = "dreamvm-term-major-density-v1";
const WORD_BYTES: u64 = 8;
const BLOCK_WORDS: usize = 64;
const BLOCK_WORDS_U64: u64 = 64;
const BLOCK_BYTES: u64 = 512;
const FULL_CYCLES: usize = 3;
const FULL_CYCLES_U64: u64 = 3;
const FRAGMENT_OWNER_SLOT: u32 = 1;
const FRAGMENT_RETAINED_WORDS: usize = 64;
const FRAGMENT_LIVE_WORDS: usize = 4;
const MAX_OBJECTS: usize = 48;
const MAX_ROOTS: usize = 4;
const MAX_BLOCKS: usize = 8;
const DENSITY_POPULATIONS: [u64; 2] = [10_000, 100_000];

const _: () = {
    assert!(size_of::<ObjectStorageWord>() == 8);
    assert!(BLOCK_WORDS == 64);
    assert!(BLOCK_WORDS_U64 == 64);
    assert!(BLOCK_BYTES == 512);
    assert!(FULL_CYCLES == 3);
    assert!(FULL_CYCLES_U64 == 3);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MajorCandidate {
    MovingHybridFreeze,
    NonmovingHybridBorrow,
}

impl MajorCandidate {
    pub const ALL: [Self; 2] = [Self::MovingHybridFreeze, Self::NonmovingHybridBorrow];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::MovingHybridFreeze => "moving_hybrid_freeze",
            Self::NonmovingHybridBorrow => "nonmoving_hybrid_borrow",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MajorScenario {
    Empty,
    ImmediateOnly,
    OneCons,
    OneTuple,
    FragmentBearing,
    TransientPeak,
}

impl MajorScenario {
    pub const ALL: [Self; 6] = [
        Self::Empty,
        Self::ImmediateOnly,
        Self::OneCons,
        Self::OneTuple,
        Self::FragmentBearing,
        Self::TransientPeak,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::ImmediateOnly => "immediate_only",
            Self::OneCons => "one_cons",
            Self::OneTuple => "one_tuple",
            Self::FragmentBearing => "fragment_bearing",
            Self::TransientPeak => "transient_peak",
        }
    }

    const fn has_heap_borrow(self) -> bool {
        !matches!(self, Self::Empty | Self::ImmediateOnly)
    }
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkCounter {
    FullCollections,
    ApplicationObjectsAllocated,
    ApplicationWordsAllocated,
    RootsScanned,
    RootsRewritten,
    RootsPreserved,
    DirectOwnerProbes,
    ObjectsVisited,
    WordsVisited,
    FieldsScanned,
    ReferenceFieldsScanned,
    ExternalReferencesPreserved,
    ForwardingProbes,
    ForwardingInserts,
    ForwardingHits,
    ObjectsCopied,
    WordsCopied,
    InteriorReferencesRewritten,
    MarkProbes,
    MarkInserts,
    MarkHits,
    SweepObjectsVisited,
    YoungWordsReclaimed,
    OldWordsReclaimed,
    BlocksReleased,
    ApplicationBlockAllocations,
    ApplicationBlockBytesRequested,
    CollectorBlockAllocations,
    CollectorBlockBytesRequested,
    FragmentAllocations,
    FragmentBytesRequested,
    CallFragmentAllocations,
    CallFragmentBytesRequested,
    SourceBlocksTouched,
    DestinationBlocksTouched,
    BlockTransitions,
    SequentialWordRuns,
    StructuralBorrowsOpened,
    BorrowValidations,
    FreezeScopes,
    CollectionRequestsDeferred,
    ThawEvents,
    CallResultsIntegrated,
    StableBorrowsSurvived,
    AddressStabilityChecks,
    AddressStabilityFailures,
}

impl WorkCounter {
    const COUNT: usize = 46;

    const fn index(self) -> usize {
        // The fieldless repr(usize) discriminants and COUNT are compile-time
        // pinned by ALL_WORK_COUNTERS. This conversion indexes only that
        // fixed-size counter bank and never enters reported arithmetic.
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryField {
    ProcessPayload,
    RootPayload,
    FragmentPayload,
    SideMetadata,
    TransientPayload,
    TransientMetadata,
    Total,
    DensityInitial,
    DensityPeak,
    DensityPostShrink,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkRejection {
    TooManyObjects,
    TooManyRoots,
    TooManyBlocks,
    ObjectTooLarge,
    ObjectCrossesBlock,
    MissingObject(u8),
    DuplicateObject(u8),
    InvalidObjectKind,
    DirectAddressOutsideOwner(u64),
    InvalidForwardingOffset(u64),
    ExternalOwnerMismatch,
    FragmentOffsetOutsideOwner,
    BorrowSourceMissing,
    BorrowAddressChanged,
    GraphChanged,
    SharingChanged,
    AllocationDemandChanged,
    CollectionConservation,
    DensityEnvelopeMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MajorPacketError {
    Encoding(ExecutionWordError),
    CounterOverflow(WorkCounter),
    MemoryOverflow(MemoryField),
    Work(WorkRejection),
}

impl From<ExecutionWordError> for MajorPacketError {
    fn from(value: ExecutionWordError) -> Self {
        Self::Encoding(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkBank([u64; WorkCounter::COUNT]);

impl Default for WorkBank {
    fn default() -> Self {
        Self([0; WorkCounter::COUNT])
    }
}

impl WorkBank {
    fn add(&mut self, counter: WorkCounter, amount: u64) -> Result<(), MajorPacketError> {
        let slot = &mut self.0[counter.index()];
        *slot = slot
            .checked_add(amount)
            .ok_or(MajorPacketError::CounterOverflow(counter))?;
        Ok(())
    }

    fn get(self, counter: WorkCounter) -> u64 {
        self.0[counter.index()]
    }

    fn merge(&mut self, other: Self) -> Result<(), MajorPacketError> {
        for counter in ALL_WORK_COUNTERS {
            self.add(counter, other.get(counter))?;
        }
        Ok(())
    }
}

const ALL_WORK_COUNTERS: [WorkCounter; WorkCounter::COUNT] = [
    WorkCounter::FullCollections,
    WorkCounter::ApplicationObjectsAllocated,
    WorkCounter::ApplicationWordsAllocated,
    WorkCounter::RootsScanned,
    WorkCounter::RootsRewritten,
    WorkCounter::RootsPreserved,
    WorkCounter::DirectOwnerProbes,
    WorkCounter::ObjectsVisited,
    WorkCounter::WordsVisited,
    WorkCounter::FieldsScanned,
    WorkCounter::ReferenceFieldsScanned,
    WorkCounter::ExternalReferencesPreserved,
    WorkCounter::ForwardingProbes,
    WorkCounter::ForwardingInserts,
    WorkCounter::ForwardingHits,
    WorkCounter::ObjectsCopied,
    WorkCounter::WordsCopied,
    WorkCounter::InteriorReferencesRewritten,
    WorkCounter::MarkProbes,
    WorkCounter::MarkInserts,
    WorkCounter::MarkHits,
    WorkCounter::SweepObjectsVisited,
    WorkCounter::YoungWordsReclaimed,
    WorkCounter::OldWordsReclaimed,
    WorkCounter::BlocksReleased,
    WorkCounter::ApplicationBlockAllocations,
    WorkCounter::ApplicationBlockBytesRequested,
    WorkCounter::CollectorBlockAllocations,
    WorkCounter::CollectorBlockBytesRequested,
    WorkCounter::FragmentAllocations,
    WorkCounter::FragmentBytesRequested,
    WorkCounter::CallFragmentAllocations,
    WorkCounter::CallFragmentBytesRequested,
    WorkCounter::SourceBlocksTouched,
    WorkCounter::DestinationBlocksTouched,
    WorkCounter::BlockTransitions,
    WorkCounter::SequentialWordRuns,
    WorkCounter::StructuralBorrowsOpened,
    WorkCounter::BorrowValidations,
    WorkCounter::FreezeScopes,
    WorkCounter::CollectionRequestsDeferred,
    WorkCounter::ThawEvents,
    WorkCounter::CallResultsIntegrated,
    WorkCounter::StableBorrowsSurvived,
    WorkCounter::AddressStabilityChecks,
    WorkCounter::AddressStabilityFailures,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MajorWork {
    pub full_collections: u64,
    pub application_objects_allocated: u64,
    pub application_words_allocated: u64,
    pub roots_scanned: u64,
    pub roots_rewritten: u64,
    pub roots_preserved: u64,
    pub direct_owner_probes: u64,
    pub objects_visited: u64,
    pub words_visited: u64,
    pub fields_scanned: u64,
    pub reference_fields_scanned: u64,
    pub external_references_preserved: u64,
    pub forwarding_probes: u64,
    pub forwarding_inserts: u64,
    pub forwarding_hits: u64,
    pub objects_copied: u64,
    pub words_copied: u64,
    pub interior_references_rewritten: u64,
    pub mark_probes: u64,
    pub mark_inserts: u64,
    pub mark_hits: u64,
    pub sweep_objects_visited: u64,
    pub young_words_reclaimed: u64,
    pub old_words_reclaimed: u64,
    pub blocks_released: u64,
    pub application_block_allocations: u64,
    pub application_block_bytes_requested: u64,
    pub collector_block_allocations: u64,
    pub collector_block_bytes_requested: u64,
    pub fragment_allocations: u64,
    pub fragment_bytes_requested: u64,
    pub call_fragment_allocations: u64,
    pub call_fragment_bytes_requested: u64,
    pub source_blocks_touched: u64,
    pub destination_blocks_touched: u64,
    pub block_transitions: u64,
    pub sequential_word_runs: u64,
    pub structural_borrows_opened: u64,
    pub borrow_validations: u64,
    pub freeze_scopes: u64,
    pub collection_requests_deferred: u64,
    pub thaw_events: u64,
    pub call_results_integrated: u64,
    pub stable_borrows_survived: u64,
    pub address_stability_checks: u64,
    pub address_stability_failures: u64,
}

impl From<WorkBank> for MajorWork {
    fn from(bank: WorkBank) -> Self {
        Self {
            full_collections: bank.get(WorkCounter::FullCollections),
            application_objects_allocated: bank.get(WorkCounter::ApplicationObjectsAllocated),
            application_words_allocated: bank.get(WorkCounter::ApplicationWordsAllocated),
            roots_scanned: bank.get(WorkCounter::RootsScanned),
            roots_rewritten: bank.get(WorkCounter::RootsRewritten),
            roots_preserved: bank.get(WorkCounter::RootsPreserved),
            direct_owner_probes: bank.get(WorkCounter::DirectOwnerProbes),
            objects_visited: bank.get(WorkCounter::ObjectsVisited),
            words_visited: bank.get(WorkCounter::WordsVisited),
            fields_scanned: bank.get(WorkCounter::FieldsScanned),
            reference_fields_scanned: bank.get(WorkCounter::ReferenceFieldsScanned),
            external_references_preserved: bank.get(WorkCounter::ExternalReferencesPreserved),
            forwarding_probes: bank.get(WorkCounter::ForwardingProbes),
            forwarding_inserts: bank.get(WorkCounter::ForwardingInserts),
            forwarding_hits: bank.get(WorkCounter::ForwardingHits),
            objects_copied: bank.get(WorkCounter::ObjectsCopied),
            words_copied: bank.get(WorkCounter::WordsCopied),
            interior_references_rewritten: bank.get(WorkCounter::InteriorReferencesRewritten),
            mark_probes: bank.get(WorkCounter::MarkProbes),
            mark_inserts: bank.get(WorkCounter::MarkInserts),
            mark_hits: bank.get(WorkCounter::MarkHits),
            sweep_objects_visited: bank.get(WorkCounter::SweepObjectsVisited),
            young_words_reclaimed: bank.get(WorkCounter::YoungWordsReclaimed),
            old_words_reclaimed: bank.get(WorkCounter::OldWordsReclaimed),
            blocks_released: bank.get(WorkCounter::BlocksReleased),
            application_block_allocations: bank.get(WorkCounter::ApplicationBlockAllocations),
            application_block_bytes_requested: bank
                .get(WorkCounter::ApplicationBlockBytesRequested),
            collector_block_allocations: bank.get(WorkCounter::CollectorBlockAllocations),
            collector_block_bytes_requested: bank.get(WorkCounter::CollectorBlockBytesRequested),
            fragment_allocations: bank.get(WorkCounter::FragmentAllocations),
            fragment_bytes_requested: bank.get(WorkCounter::FragmentBytesRequested),
            call_fragment_allocations: bank.get(WorkCounter::CallFragmentAllocations),
            call_fragment_bytes_requested: bank.get(WorkCounter::CallFragmentBytesRequested),
            source_blocks_touched: bank.get(WorkCounter::SourceBlocksTouched),
            destination_blocks_touched: bank.get(WorkCounter::DestinationBlocksTouched),
            block_transitions: bank.get(WorkCounter::BlockTransitions),
            sequential_word_runs: bank.get(WorkCounter::SequentialWordRuns),
            structural_borrows_opened: bank.get(WorkCounter::StructuralBorrowsOpened),
            borrow_validations: bank.get(WorkCounter::BorrowValidations),
            freeze_scopes: bank.get(WorkCounter::FreezeScopes),
            collection_requests_deferred: bank.get(WorkCounter::CollectionRequestsDeferred),
            thaw_events: bank.get(WorkCounter::ThawEvents),
            call_results_integrated: bank.get(WorkCounter::CallResultsIntegrated),
            stable_borrows_survived: bank.get(WorkCounter::StableBorrowsSurvived),
            address_stability_checks: bank.get(WorkCounter::AddressStabilityChecks),
            address_stability_failures: bank.get(WorkCounter::AddressStabilityFailures),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryPoint {
    pub process_live_bytes: u64,
    pub process_allocated_bytes: u64,
    pub process_dead_bytes: u64,
    pub process_duplicate_live_bytes: u64,
    pub process_retained_bytes: u64,
    pub process_reserved_bytes: u64,
    pub root_payload_bytes: u64,
    pub fragment_live_bytes: u64,
    pub fragment_retained_bytes: u64,
    pub fragment_slack_bytes: u64,
    pub side_metadata_bytes: u64,
    pub transient_payload_bytes: u64,
    pub transient_metadata_bytes: u64,
    pub process_blocks: u64,
    pub total_retained_bytes: u64,
}

impl MemoryPoint {
    fn conserves(self) -> bool {
        let classified_process = [
            self.process_live_bytes,
            self.process_dead_bytes,
            self.process_duplicate_live_bytes,
        ]
        .into_iter()
        .try_fold(0_u64, u64::checked_add);
        let retained_total = [
            self.process_retained_bytes,
            self.root_payload_bytes,
            self.fragment_retained_bytes,
            self.side_metadata_bytes,
            self.transient_payload_bytes,
            self.transient_metadata_bytes,
        ]
        .into_iter()
        .try_fold(0_u64, u64::checked_add);

        classified_process == Some(self.process_allocated_bytes)
            && self
                .process_retained_bytes
                .checked_sub(self.process_allocated_bytes)
                == Some(self.process_reserved_bytes)
            && self
                .fragment_retained_bytes
                .checked_sub(self.fragment_live_bytes)
                == Some(self.fragment_slack_bytes)
            && self.process_blocks.checked_mul(BLOCK_BYTES) == Some(self.process_retained_bytes)
            && retained_total == Some(self.total_retained_bytes)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MajorMemory {
    pub execution_word_bytes: u64,
    pub block_words: u64,
    pub block_bytes: u64,
    pub initial: MemoryPoint,
    pub simultaneous_peak: MemoryPoint,
    pub post_shrink: MemoryPoint,
    pub allocator_header_bytes_available: bool,
    pub rss_available: bool,
    pub cache_or_tlb_cost_available: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SemanticSnapshot {
    pub digest: u64,
    pub process_objects: u64,
    pub process_words: u64,
    pub fragment_edges: u64,
    pub alias_edges: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PauseWorkSample {
    pub roots_scanned: u64,
    pub objects_visited: u64,
    pub words_visited: u64,
    pub words_copied: u64,
    pub reference_rewrites: u64,
    pub owner_probes: u64,
    pub blocks_touched: u64,
    pub block_transitions: u64,
    pub sequential_word_runs: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PauseWorkEnvelope {
    pub samples: u64,
    pub p50: PauseWorkSample,
    pub p95: PauseWorkSample,
    pub p99: PauseWorkSample,
    pub max: PauseWorkSample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DensityEnvelopeRow {
    pub candidate: MajorCandidate,
    pub scenario: MajorScenario,
    pub population: u64,
    pub derivation: &'static str,
    pub initial_bytes: u64,
    pub simultaneous_peak_bytes: u64,
    pub post_shrink_bytes: u64,
    pub allocator_header_bytes_available: bool,
    pub measured_rss: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MajorScenarioPacket {
    pub candidate: MajorCandidate,
    pub scenario: MajorScenario,
    pub cycles: u64,
    pub work: MajorWork,
    pub memory: MajorMemory,
    pub semantic_before: SemanticSnapshot,
    pub semantic_after: SemanticSnapshot,
    pub cycle_work: Vec<PauseWorkSample>,
    pub locality_trace_digest: u64,
}

impl MajorScenarioPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.cycles == FULL_CYCLES_U64
            && self.work.full_collections == self.cycles
            && self
                .work
                .roots_rewritten
                .checked_add(self.work.roots_preserved)
                == Some(self.work.roots_scanned)
            && self.semantic_before.digest == self.semantic_after.digest
            && self.semantic_before.process_objects == self.semantic_after.process_objects
            && self.semantic_before.process_words == self.semantic_after.process_words
            && self.semantic_before.fragment_edges == self.semantic_after.fragment_edges
            && self.semantic_before.alias_edges == self.semantic_after.alias_edges
            && self.work.address_stability_failures == 0
            && self.memory.execution_word_bytes == WORD_BYTES
            && self.memory.block_words == BLOCK_WORDS_U64
            && self.memory.block_bytes == BLOCK_BYTES
            && self.memory.initial.conserves()
            && self.memory.simultaneous_peak.conserves()
            && self.memory.post_shrink.conserves()
            && self.memory.initial.total_retained_bytes
                <= self.memory.simultaneous_peak.total_retained_bytes
            && self.memory.post_shrink.total_retained_bytes
                <= self.memory.simultaneous_peak.total_retained_bytes
            && u64::try_from(self.cycle_work.len()) == Ok(self.cycles)
            && !self.memory.allocator_header_bytes_available
            && !self.memory.rss_available
            && !self.memory.cache_or_tlb_cost_available
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MajorDensityPacket {
    pub schema: &'static str,
    pub rows: Vec<MajorScenarioPacket>,
    pub density: Vec<DensityEnvelopeRow>,
    pub moving_pause_work: PauseWorkEnvelope,
    pub nonmoving_pause_work: PauseWorkEnvelope,
    pub actual_allocator_and_rss_follow_on: bool,
    pub timed_pause_tail_follow_on: bool,
}

impl MajorDensityPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.schema == SCHEMA
            && MajorCandidate::ALL
                .len()
                .checked_mul(MajorScenario::ALL.len())
                == Some(self.rows.len())
            && self.rows.iter().all(MajorScenarioPacket::conserves)
            && MajorCandidate::ALL.into_iter().all(|candidate| {
                MajorScenario::ALL.into_iter().all(|scenario| {
                    exactly_one(
                        self.rows
                            .iter()
                            .filter(|row| row.candidate == candidate && row.scenario == scenario),
                    )
                })
            })
            && self.rows.len().checked_mul(DENSITY_POPULATIONS.len()) == Some(self.density.len())
            && self.rows.iter().all(|base| {
                DENSITY_POPULATIONS.into_iter().all(|population| {
                    exactly_one(
                        self.density
                            .iter()
                            .filter(|density| density.conserves_against(base, population)),
                    )
                })
            })
            && self.actual_allocator_and_rss_follow_on
            && self.timed_pause_tail_follow_on
    }
}

impl DensityEnvelopeRow {
    fn conserves_against(self, base: &MajorScenarioPacket, population: u64) -> bool {
        self.candidate == base.candidate
            && self.scenario == base.scenario
            && self.population == population
            && self.derivation == "checked_concrete_storage_envelope"
            && base
                .memory
                .initial
                .total_retained_bytes
                .checked_mul(population)
                == Some(self.initial_bytes)
            && base
                .memory
                .simultaneous_peak
                .total_retained_bytes
                .checked_mul(population)
                == Some(self.simultaneous_peak_bytes)
            && base
                .memory
                .post_shrink
                .total_retained_bytes
                .checked_mul(population)
                == Some(self.post_shrink_bytes)
            && !self.allocator_header_bytes_available
            && !self.measured_rss
    }
}

fn exactly_one<T>(mut values: impl Iterator<Item = T>) -> bool {
    values.next().is_some() && values.next().is_none()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Generation {
    Old,
    Young,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectShape {
    Cons,
    Tuple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogicalValue {
    Small(i64),
    Nil,
    Object(u8),
    Fragment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObjectSpec {
    id: u8,
    generation: Generation,
    shape: ObjectShape,
    fields: Vec<LogicalValue>,
}

impl ObjectSpec {
    fn words(&self) -> Result<usize, MajorPacketError> {
        match self.shape {
            ObjectShape::Cons => Ok(2),
            ObjectShape::Tuple => self
                .fields
                .len()
                .checked_add(1)
                .ok_or(MajorPacketError::Work(WorkRejection::ObjectTooLarge)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScenarioSpec {
    objects: Vec<ObjectSpec>,
    roots: Vec<LogicalValue>,
    fragment: bool,
    block_capacity: usize,
}

fn scenario_spec(scenario: MajorScenario) -> Result<ScenarioSpec, MajorPacketError> {
    let mut objects = Vec::new();
    let roots = match scenario {
        MajorScenario::Empty => Vec::new(),
        MajorScenario::ImmediateOnly => vec![
            LogicalValue::Small(1),
            LogicalValue::Small(2),
            LogicalValue::Nil,
        ],
        MajorScenario::OneCons => {
            objects.push(ObjectSpec {
                id: 0,
                generation: Generation::Young,
                shape: ObjectShape::Cons,
                fields: vec![LogicalValue::Small(7), LogicalValue::Nil],
            });
            vec![LogicalValue::Object(0), LogicalValue::Nil]
        }
        MajorScenario::OneTuple => {
            objects.push(ObjectSpec {
                id: 0,
                generation: Generation::Young,
                shape: ObjectShape::Tuple,
                fields: vec![LogicalValue::Small(11), LogicalValue::Small(13)],
            });
            vec![LogicalValue::Object(0), LogicalValue::Nil]
        }
        MajorScenario::FragmentBearing => {
            objects.extend([
                ObjectSpec {
                    id: 0,
                    generation: Generation::Old,
                    shape: ObjectShape::Tuple,
                    fields: vec![
                        LogicalValue::Object(2),
                        LogicalValue::Object(1),
                        LogicalValue::Fragment,
                    ],
                },
                ObjectSpec {
                    id: 1,
                    generation: Generation::Old,
                    shape: ObjectShape::Tuple,
                    fields: vec![LogicalValue::Small(17), LogicalValue::Fragment],
                },
                ObjectSpec {
                    id: 2,
                    generation: Generation::Young,
                    shape: ObjectShape::Tuple,
                    fields: vec![LogicalValue::Object(1), LogicalValue::Small(19)],
                },
                ObjectSpec {
                    id: 3,
                    generation: Generation::Old,
                    shape: ObjectShape::Tuple,
                    fields: vec![LogicalValue::Small(23)],
                },
                ObjectSpec {
                    id: 4,
                    generation: Generation::Young,
                    shape: ObjectShape::Cons,
                    fields: vec![LogicalValue::Small(29), LogicalValue::Nil],
                },
                ObjectSpec {
                    id: 5,
                    generation: Generation::Young,
                    shape: ObjectShape::Tuple,
                    fields: vec![LogicalValue::Small(31)],
                },
            ]);
            vec![
                LogicalValue::Object(0),
                LogicalValue::Object(1),
                LogicalValue::Object(4),
                LogicalValue::Nil,
            ]
        }
        MajorScenario::TransientPeak => {
            for id in 0_u8..24 {
                let generation = if id < 8 {
                    Generation::Old
                } else {
                    Generation::Young
                };
                let fields = match id {
                    0 => vec![
                        LogicalValue::Object(8),
                        LogicalValue::Object(1),
                        LogicalValue::Fragment,
                    ],
                    1 => vec![LogicalValue::Object(2), LogicalValue::Small(37)],
                    2 => vec![LogicalValue::Small(41), LogicalValue::Fragment],
                    8..=11 => vec![
                        if id == 11 {
                            LogicalValue::Object(2)
                        } else {
                            LogicalValue::Object(
                                id.checked_add(1)
                                    .ok_or(MajorPacketError::Work(WorkRejection::TooManyObjects))?,
                            )
                        },
                        LogicalValue::Object(2),
                        LogicalValue::Small(i64::from(id)),
                    ],
                    _ => vec![LogicalValue::Small(
                        i64::from(id)
                            .checked_mul(3)
                            .and_then(|value| value.checked_add(1))
                            .ok_or(MajorPacketError::Work(WorkRejection::TooManyObjects))?,
                    )],
                };
                objects.push(ObjectSpec {
                    id,
                    generation,
                    shape: ObjectShape::Tuple,
                    fields,
                });
            }
            vec![
                LogicalValue::Object(0),
                LogicalValue::Object(2),
                LogicalValue::Nil,
                LogicalValue::Nil,
            ]
        }
    };

    if objects.len() > MAX_OBJECTS {
        return Err(MajorPacketError::Work(WorkRejection::TooManyObjects));
    }
    if roots.len() > MAX_ROOTS {
        return Err(MajorPacketError::Work(WorkRejection::TooManyRoots));
    }
    for object in &objects {
        if object.words()? > BLOCK_WORDS {
            return Err(MajorPacketError::Work(WorkRejection::ObjectTooLarge));
        }
        if object.shape == ObjectShape::Cons && object.fields.len() != 2 {
            return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
        }
    }
    let application_words = objects.iter().try_fold(0_usize, |words, object| {
        words
            .checked_add(object.words()?)
            .ok_or(MajorPacketError::Work(WorkRejection::TooManyObjects))
    })?;
    let block_capacity = if application_words == 0 {
        0
    } else {
        let required = application_words
            .div_ceil(BLOCK_WORDS)
            .checked_add(FULL_CYCLES)
            .ok_or(MajorPacketError::Work(WorkRejection::TooManyBlocks))?;
        if required > MAX_BLOCKS {
            return Err(MajorPacketError::Work(WorkRejection::TooManyBlocks));
        }
        required.max(1)
    };
    Ok(ScenarioSpec {
        objects,
        roots,
        fragment: matches!(
            scenario,
            MajorScenario::FragmentBearing | MajorScenario::TransientPeak
        ),
        block_capacity,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObjectLocation {
    generation: Generation,
    block: usize,
    start: usize,
    shape: ObjectShape,
    words: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MovingBlockMeta {
    id: u16,
    generation: Generation,
    used_words: u8,
}

#[derive(Debug)]
// Each block owns direct-address words. Boxing keeps those addresses stable if
// the descriptor Vec reallocates while the process grows.
#[allow(clippy::vec_box)]
struct MovingBlockPool {
    words: Vec<Box<[ObjectStorageWord; BLOCK_WORDS]>>,
    metadata: Vec<MovingBlockMeta>,
    limit: usize,
    next_id: u16,
}

impl MovingBlockPool {
    fn new(capacity: usize) -> Result<Self, MajorPacketError> {
        if capacity > MAX_BLOCKS {
            return Err(MajorPacketError::Work(WorkRejection::TooManyBlocks));
        }
        Ok(Self {
            words: Vec::with_capacity(capacity),
            metadata: Vec::with_capacity(capacity),
            limit: capacity,
            next_id: 0,
        })
    }

    fn allocate(
        &mut self,
        generation: Generation,
        object_words: usize,
        allocation_kind: AllocationKind,
        work: &mut WorkBank,
    ) -> Result<(usize, usize), MajorPacketError> {
        if object_words == 0 || object_words > BLOCK_WORDS {
            return Err(MajorPacketError::Work(WorkRejection::ObjectTooLarge));
        }
        let existing = self
            .metadata
            .last()
            .filter(|meta| {
                meta.generation == generation
                    && usize::from(meta.used_words)
                        .checked_add(object_words)
                        .is_some_and(|end| end <= BLOCK_WORDS)
            })
            .and_then(|_| self.metadata.len().checked_sub(1));
        let block = if let Some(block) = existing {
            block
        } else {
            if self.words.len() >= self.limit || self.words.len() >= MAX_BLOCKS {
                return Err(MajorPacketError::Work(WorkRejection::TooManyBlocks));
            }
            let words = Box::new([word_proof().uninitialized(); BLOCK_WORDS]);
            self.words.push(words);
            self.metadata.push(MovingBlockMeta {
                id: self.next_id,
                generation,
                used_words: 0,
            });
            self.next_id = self
                .next_id
                .checked_add(1)
                .ok_or(MajorPacketError::Work(WorkRejection::TooManyBlocks))?;
            allocation_kind.record_block(work)?;
            self.words
                .len()
                .checked_sub(1)
                .ok_or(MajorPacketError::Work(WorkRejection::TooManyBlocks))?
        };
        let start = usize::from(self.metadata[block].used_words);
        let end = start
            .checked_add(object_words)
            .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?;
        if end > BLOCK_WORDS {
            return Err(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock));
        }
        self.metadata[block].used_words = u8::try_from(end)
            .map_err(|_| MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?;
        if allocation_kind == AllocationKind::Application {
            work.add(WorkCounter::ApplicationObjectsAllocated, 1)?;
            work.add(
                WorkCounter::ApplicationWordsAllocated,
                counter_usize(object_words, WorkCounter::ApplicationWordsAllocated)?,
            )?;
        }
        Ok((block, start))
    }

    fn pointer_word(
        &mut self,
        block: usize,
        start: usize,
        kind: DirectKind,
    ) -> Result<ExecutionWord, MajorPacketError> {
        let pointer = NonNull::from(&mut self.words[block][start]);
        Ok(word_proof().direct(pointer, kind)?)
    }

    fn allocated_words(&self) -> Result<usize, MajorPacketError> {
        self.metadata.iter().try_fold(0_usize, |total, meta| {
            checked_usize_add(total, usize::from(meta.used_words))
        })
    }

    fn retained_words(&self) -> Result<usize, MajorPacketError> {
        checked_usize_mul(self.words.len(), BLOCK_WORDS)
    }

    fn side_payload_bytes(&self) -> Result<u64, MajorPacketError> {
        let words = checked_mul(
            memory_usize(self.words.capacity(), MemoryField::SideMetadata)?,
            memory_usize(
                size_of::<Box<[ObjectStorageWord; BLOCK_WORDS]>>(),
                MemoryField::SideMetadata,
            )?,
            MemoryField::SideMetadata,
        )?;
        let metadata = checked_mul(
            memory_usize(self.metadata.capacity(), MemoryField::SideMetadata)?,
            memory_usize(size_of::<MovingBlockMeta>(), MemoryField::SideMetadata)?,
            MemoryField::SideMetadata,
        )?;
        checked_add(words, metadata, MemoryField::SideMetadata)
    }

    fn shrink_side_metadata(&mut self) {
        self.words.shrink_to_fit();
        self.metadata.shrink_to_fit();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NonmovingPageMeta {
    id: u16,
    allocated_words: u64,
    object_starts: u64,
    mark_starts: u64,
    old_starts: u64,
}

#[derive(Debug)]
// Stable structural borrows require page addresses to survive descriptor Vec
// reallocation, so each concrete page has its own Box owner.
#[allow(clippy::vec_box)]
struct NonmovingPagePool {
    words: Vec<Box<[ObjectStorageWord; BLOCK_WORDS]>>,
    metadata: Vec<NonmovingPageMeta>,
    limit: usize,
    next_id: u16,
}

impl NonmovingPagePool {
    fn new(capacity: usize) -> Result<Self, MajorPacketError> {
        if capacity > MAX_BLOCKS {
            return Err(MajorPacketError::Work(WorkRejection::TooManyBlocks));
        }
        Ok(Self {
            words: Vec::with_capacity(capacity),
            metadata: Vec::with_capacity(capacity),
            limit: capacity,
            next_id: 0,
        })
    }

    fn allocate(
        &mut self,
        generation: Generation,
        object_words: usize,
        allocation_kind: AllocationKind,
        work: &mut WorkBank,
    ) -> Result<(usize, usize), MajorPacketError> {
        if object_words == 0 || object_words > BLOCK_WORDS {
            return Err(MajorPacketError::Work(WorkRejection::ObjectTooLarge));
        }
        for page in 0..self.metadata.len() {
            if let Some(start) = first_fit(self.metadata[page].allocated_words, object_words) {
                self.mark_allocated(page, start, object_words, generation)?;
                if allocation_kind == AllocationKind::Application {
                    work.add(WorkCounter::ApplicationObjectsAllocated, 1)?;
                    work.add(
                        WorkCounter::ApplicationWordsAllocated,
                        counter_usize(object_words, WorkCounter::ApplicationWordsAllocated)?,
                    )?;
                }
                return Ok((page, start));
            }
        }
        if self.words.len() >= self.limit || self.words.len() >= MAX_BLOCKS {
            return Err(MajorPacketError::Work(WorkRejection::TooManyBlocks));
        }
        self.words
            .push(Box::new([word_proof().free(); BLOCK_WORDS]));
        self.metadata.push(NonmovingPageMeta {
            id: self.next_id,
            allocated_words: 0,
            object_starts: 0,
            mark_starts: 0,
            old_starts: 0,
        });
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(MajorPacketError::Work(WorkRejection::TooManyBlocks))?;
        allocation_kind.record_block(work)?;
        let page = self
            .words
            .len()
            .checked_sub(1)
            .ok_or(MajorPacketError::Work(WorkRejection::TooManyBlocks))?;
        self.mark_allocated(page, 0, object_words, generation)?;
        if allocation_kind == AllocationKind::Application {
            work.add(WorkCounter::ApplicationObjectsAllocated, 1)?;
            work.add(
                WorkCounter::ApplicationWordsAllocated,
                counter_usize(object_words, WorkCounter::ApplicationWordsAllocated)?,
            )?;
        }
        Ok((page, 0))
    }

    fn mark_allocated(
        &mut self,
        page: usize,
        start: usize,
        object_words: usize,
        generation: Generation,
    ) -> Result<(), MajorPacketError> {
        let end = start
            .checked_add(object_words)
            .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?;
        if end > BLOCK_WORDS {
            return Err(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock));
        }
        let mask = word_mask(start, object_words)?;
        if self.metadata[page].allocated_words & mask != 0 {
            return Err(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock));
        }
        self.metadata[page].allocated_words |= mask;
        let start_bit = word_mask(start, 1)?;
        self.metadata[page].object_starts |= start_bit;
        if generation == Generation::Old {
            self.metadata[page].old_starts |= start_bit;
        }
        Ok(())
    }

    fn pointer_word(
        &mut self,
        page: usize,
        start: usize,
        kind: DirectKind,
    ) -> Result<ExecutionWord, MajorPacketError> {
        let pointer = NonNull::from(&mut self.words[page][start]);
        Ok(word_proof().direct(pointer, kind)?)
    }

    fn allocated_words(&self) -> Result<usize, MajorPacketError> {
        self.metadata.iter().try_fold(0_usize, |total, meta| {
            let words = usize::try_from(meta.allocated_words.count_ones())
                .map_err(|_| MajorPacketError::Work(WorkRejection::CollectionConservation))?;
            checked_usize_add(total, words)
        })
    }

    fn retained_words(&self) -> Result<usize, MajorPacketError> {
        checked_usize_mul(self.words.len(), BLOCK_WORDS)
    }

    fn side_payload_bytes(&self) -> Result<u64, MajorPacketError> {
        let words = checked_mul(
            memory_usize(self.words.capacity(), MemoryField::SideMetadata)?,
            memory_usize(
                size_of::<Box<[ObjectStorageWord; BLOCK_WORDS]>>(),
                MemoryField::SideMetadata,
            )?,
            MemoryField::SideMetadata,
        )?;
        let metadata = checked_mul(
            memory_usize(self.metadata.capacity(), MemoryField::SideMetadata)?,
            memory_usize(size_of::<NonmovingPageMeta>(), MemoryField::SideMetadata)?,
            MemoryField::SideMetadata,
        )?;
        checked_add(words, metadata, MemoryField::SideMetadata)
    }

    fn shrink_side_metadata(&mut self) {
        self.words.shrink_to_fit();
        self.metadata.shrink_to_fit();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocationKind {
    Application,
    Collector,
}

impl AllocationKind {
    fn record_block(self, work: &mut WorkBank) -> Result<(), MajorPacketError> {
        match self {
            Self::Application => {
                work.add(WorkCounter::ApplicationBlockAllocations, 1)?;
                work.add(WorkCounter::ApplicationBlockBytesRequested, BLOCK_BYTES)
            }
            Self::Collector => {
                work.add(WorkCounter::CollectorBlockAllocations, 1)?;
                work.add(WorkCounter::CollectorBlockBytesRequested, BLOCK_BYTES)
            }
        }
    }
}

fn first_fit(allocated: u64, words: usize) -> Option<usize> {
    let last_start = BLOCK_WORDS.checked_sub(words)?;
    (0..=last_start).find(|start| word_mask(*start, words).is_ok_and(|mask| allocated & mask == 0))
}

fn word_mask(start: usize, words: usize) -> Result<u64, MajorPacketError> {
    let end = start
        .checked_add(words)
        .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?;
    if words == 0 || end > BLOCK_WORDS {
        return Err(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock));
    }
    let low = if words == 64 {
        u64::MAX
    } else {
        1_u64
            .checked_shl(
                u32::try_from(words)
                    .map_err(|_| MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?,
            )
            .and_then(|value| value.checked_sub(1))
            .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?
    };
    low.checked_shl(
        u32::try_from(start)
            .map_err(|_| MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?,
    )
    .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))
}

#[derive(Debug)]
struct FragmentOwner {
    words: Box<[ObjectStorageWord]>,
    live_words: usize,
    owner_slot: u32,
    generation: u64,
}

impl FragmentOwner {
    fn new(work: &mut WorkBank) -> Result<Self, MajorPacketError> {
        let mut words = vec![word_proof().free(); FRAGMENT_RETAINED_WORDS].into_boxed_slice();
        words[0] = word_proof().object_header(ObjectKind::Tuple, 3)?;
        words[1] = word_proof().execution_storage(word_proof().small(101)?);
        words[2] = word_proof().execution_storage(word_proof().small(103)?);
        words[3] = word_proof().execution_storage(word_proof().small(107)?);
        work.add(WorkCounter::FragmentAllocations, 1)?;
        work.add(
            WorkCounter::FragmentBytesRequested,
            checked_mul(
                counter_usize(FRAGMENT_RETAINED_WORDS, WorkCounter::FragmentBytesRequested)?,
                WORD_BYTES,
                MemoryField::FragmentPayload,
            )?,
        )?;
        Ok(Self {
            words,
            live_words: FRAGMENT_LIVE_WORDS,
            owner_slot: FRAGMENT_OWNER_SLOT,
            generation: 1,
        })
    }

    fn reference(&self) -> Result<ExecutionWord, MajorPacketError> {
        Ok(word_proof().external(ExternalKind::Boxed, self.owner_slot, 0)?)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct MovingFreezeToken {
    owner_generation: u64,
    borrowed_address: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct StableBorrowToken {
    owner_generation: u64,
    borrowed_address: u64,
}

#[derive(Debug)]
struct CallFragmentOwner {
    words: Box<[ObjectStorageWord]>,
}

impl CallFragmentOwner {
    fn new(cycle: usize, work: &mut WorkBank) -> Result<Self, MajorPacketError> {
        let words = vec![
            word_proof().object_header(ObjectKind::Tuple, 2)?,
            word_proof().execution_storage(word_proof().small(cycle_value(1_000, cycle)?)?),
            word_proof().execution_storage(word_proof().small(cycle_value(2_000, cycle)?)?),
        ]
        .into_boxed_slice();
        work.add(WorkCounter::CallFragmentAllocations, 1)?;
        work.add(
            WorkCounter::CallFragmentBytesRequested,
            checked_mul(
                counter_usize(words.len(), WorkCounter::CallFragmentBytesRequested)?,
                WORD_BYTES,
                MemoryField::TransientPayload,
            )?,
        )?;
        Ok(Self { words })
    }
}

fn checked_add(left: u64, right: u64, field: MemoryField) -> Result<u64, MajorPacketError> {
    left.checked_add(right)
        .ok_or(MajorPacketError::MemoryOverflow(field))
}

fn checked_mul(left: u64, right: u64, field: MemoryField) -> Result<u64, MajorPacketError> {
    left.checked_mul(right)
        .ok_or(MajorPacketError::MemoryOverflow(field))
}

fn counter_usize(value: usize, counter: WorkCounter) -> Result<u64, MajorPacketError> {
    u64::try_from(value).map_err(|_| MajorPacketError::CounterOverflow(counter))
}

fn memory_usize(value: usize, field: MemoryField) -> Result<u64, MajorPacketError> {
    u64::try_from(value).map_err(|_| MajorPacketError::MemoryOverflow(field))
}

fn checked_usize_add(left: usize, right: usize) -> Result<usize, MajorPacketError> {
    left.checked_add(right).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))
}

fn checked_usize_mul(left: usize, right: usize) -> Result<usize, MajorPacketError> {
    left.checked_mul(right).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))
}

fn address_u64(address: usize) -> Result<u64, MajorPacketError> {
    u64::try_from(address)
        .map_err(|_| MajorPacketError::Encoding(ExecutionWordError::UnsupportedPointerWidth))
}

fn cycle_value(base: i64, cycle: usize) -> Result<i64, MajorPacketError> {
    let cycle = i64::try_from(cycle)
        .map_err(|_| MajorPacketError::Work(WorkRejection::CollectionConservation))?;
    base.checked_add(cycle).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))
}

#[derive(Debug)]
struct MovingHeap {
    pool: MovingBlockPool,
    roots: Vec<ExecutionWord>,
    fragment: Option<FragmentOwner>,
    generation: u64,
}

impl MovingHeap {
    fn build(spec: &ScenarioSpec, work: &mut WorkBank) -> Result<Self, MajorPacketError> {
        let fragment = spec
            .fragment
            .then(|| FragmentOwner::new(work))
            .transpose()?;
        let mut heap = Self {
            pool: MovingBlockPool::new(spec.block_capacity)?,
            roots: Vec::with_capacity(spec.roots.len()),
            fragment,
            generation: 1,
        };
        let mut locations = [None; MAX_OBJECTS];
        for generation in [Generation::Old, Generation::Young] {
            for object in spec
                .objects
                .iter()
                .filter(|object| object.generation == generation)
            {
                let slot = usize::from(object.id);
                if locations[slot].is_some() {
                    return Err(MajorPacketError::Work(WorkRejection::DuplicateObject(
                        object.id,
                    )));
                }
                let (block, start) = heap.pool.allocate(
                    generation,
                    object.words()?,
                    AllocationKind::Application,
                    work,
                )?;
                locations[slot] = Some(ObjectLocation {
                    generation,
                    block,
                    start,
                    shape: object.shape,
                    words: object.words()?,
                });
            }
        }
        for object in &spec.objects {
            let location = locations[usize::from(object.id)].ok_or(MajorPacketError::Work(
                WorkRejection::MissingObject(object.id),
            ))?;
            write_object_moving(&mut heap, location, object, &locations)?;
        }
        for root in &spec.roots {
            let root = resolve_logical_moving(&mut heap, *root, &locations)?;
            heap.roots.push(root);
        }
        Ok(heap)
    }

    fn promote_all_to_old(&mut self) {
        for metadata in &mut self.pool.metadata {
            metadata.generation = Generation::Old;
        }
    }

    fn first_direct_root(&self) -> Result<ExecutionWord, MajorPacketError> {
        self.roots
            .iter()
            .copied()
            .find(|root| {
                matches!(
                    word_proof().classify_raw(root.raw()),
                    Ok(DecodedExecutionWord::Direct(_))
                )
            })
            .ok_or(MajorPacketError::Work(WorkRejection::BorrowSourceMissing))
    }

    fn install_call_result(
        &mut self,
        call: &CallFragmentOwner,
        work: &mut WorkBank,
    ) -> Result<ExecutionWord, MajorPacketError> {
        if call.words.len() != 3 {
            return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
        }
        let (block, start) = self.pool.allocate(
            Generation::Young,
            call.words.len(),
            AllocationKind::Application,
            work,
        )?;
        let end = checked_usize_add(start, call.words.len())?;
        self.pool.words[block][start..end].copy_from_slice(&call.words);
        let result = self.pool.pointer_word(block, start, DirectKind::Boxed)?;
        let slot = self
            .roots
            .last_mut()
            .ok_or(MajorPacketError::Work(WorkRejection::BorrowSourceMissing))?;
        *slot = result;
        Ok(result)
    }

    fn install_cycle_link(
        &mut self,
        cycle: usize,
        work: &mut WorkBank,
    ) -> Result<(), MajorPacketError> {
        let shared = self.roots.get(1).copied().unwrap_or(word_proof().nil());
        let (block, start) =
            self.pool
                .allocate(Generation::Young, 3, AllocationKind::Application, work)?;
        self.pool.words[block][start] = word_proof().object_header(ObjectKind::Tuple, 2)?;
        let field_one = checked_usize_add(start, 1)?;
        let field_two = checked_usize_add(start, 2)?;
        self.pool.words[block][field_one] = word_proof().execution_storage(shared);
        self.pool.words[block][field_two] =
            word_proof().execution_storage(word_proof().small(cycle_value(3_000, cycle)?)?);
        let link = self.pool.pointer_word(block, start, DirectKind::Boxed)?;
        let root = self.first_direct_root()?;
        let object = resolve_direct_in_blocks(&self.pool.words, root)?;
        let (_, field_start) = object_extent(&self.pool.words[object.block], object)?;
        self.pool.words[object.block][field_start] = word_proof().execution_storage(link);
        Ok(())
    }

    fn allocated_words(&self) -> Result<usize, MajorPacketError> {
        self.pool.allocated_words()
    }

    fn retained_words(&self) -> Result<usize, MajorPacketError> {
        self.pool.retained_words()
    }

    fn side_metadata_bytes(&self) -> Result<u64, MajorPacketError> {
        let heap = memory_usize(size_of::<Self>(), MemoryField::SideMetadata)?;
        let pool = self.pool.side_payload_bytes()?;
        // The Vec control is inline in Self. Its backing word capacity is
        // classified once as root payload by memory_point.
        checked_add(heap, pool, MemoryField::SideMetadata)
    }
}

fn write_object_moving(
    heap: &mut MovingHeap,
    location: ObjectLocation,
    object: &ObjectSpec,
    locations: &[Option<ObjectLocation>; MAX_OBJECTS],
) -> Result<(), MajorPacketError> {
    debug_assert_eq!(location.generation, object.generation);
    debug_assert_eq!(location.shape, object.shape);
    debug_assert_eq!(Some(location.words), object.words().ok());
    let field_start = match object.shape {
        ObjectShape::Cons => location.start,
        ObjectShape::Tuple => {
            heap.pool.words[location.block][location.start] = word_proof().object_header(
                ObjectKind::Tuple,
                counter_usize(object.fields.len(), WorkCounter::FieldsScanned)?,
            )?;
            checked_usize_add(location.start, 1)?
        }
    };
    for (index, field) in object.fields.iter().copied().enumerate() {
        let word = resolve_logical_moving(heap, field, locations)?;
        let slot = checked_usize_add(field_start, index)?;
        heap.pool.words[location.block][slot] = word_proof().execution_storage(word);
    }
    Ok(())
}

fn resolve_logical_moving(
    heap: &mut MovingHeap,
    value: LogicalValue,
    locations: &[Option<ObjectLocation>; MAX_OBJECTS],
) -> Result<ExecutionWord, MajorPacketError> {
    match value {
        LogicalValue::Small(value) => Ok(word_proof().small(value)?),
        LogicalValue::Nil => Ok(word_proof().nil()),
        LogicalValue::Fragment => heap
            .fragment
            .as_ref()
            .ok_or(MajorPacketError::Work(WorkRejection::ExternalOwnerMismatch))?
            .reference(),
        LogicalValue::Object(id) => {
            let location = locations[usize::from(id)]
                .ok_or(MajorPacketError::Work(WorkRejection::MissingObject(id)))?;
            heap.pool.pointer_word(
                location.block,
                location.start,
                match location.shape {
                    ObjectShape::Cons => DirectKind::Cons,
                    ObjectShape::Tuple => DirectKind::Boxed,
                },
            )
        }
    }
}

#[derive(Debug)]
struct NonmovingHeap {
    pool: NonmovingPagePool,
    roots: Vec<ExecutionWord>,
    fragment: Option<FragmentOwner>,
    generation: u64,
}

impl NonmovingHeap {
    fn build(spec: &ScenarioSpec, work: &mut WorkBank) -> Result<Self, MajorPacketError> {
        let fragment = spec
            .fragment
            .then(|| FragmentOwner::new(work))
            .transpose()?;
        let mut heap = Self {
            pool: NonmovingPagePool::new(spec.block_capacity)?,
            roots: Vec::with_capacity(spec.roots.len()),
            fragment,
            generation: 1,
        };
        let mut locations = [None; MAX_OBJECTS];
        for generation in [Generation::Old, Generation::Young] {
            for object in spec
                .objects
                .iter()
                .filter(|object| object.generation == generation)
            {
                let slot = usize::from(object.id);
                if locations[slot].is_some() {
                    return Err(MajorPacketError::Work(WorkRejection::DuplicateObject(
                        object.id,
                    )));
                }
                let (block, start) = heap.pool.allocate(
                    generation,
                    object.words()?,
                    AllocationKind::Application,
                    work,
                )?;
                locations[slot] = Some(ObjectLocation {
                    generation,
                    block,
                    start,
                    shape: object.shape,
                    words: object.words()?,
                });
            }
        }
        for object in &spec.objects {
            let location = locations[usize::from(object.id)].ok_or(MajorPacketError::Work(
                WorkRejection::MissingObject(object.id),
            ))?;
            write_object_nonmoving(&mut heap, location, object, &locations)?;
        }
        for root in &spec.roots {
            let root = resolve_logical_nonmoving(&mut heap, *root, &locations)?;
            heap.roots.push(root);
        }
        Ok(heap)
    }

    fn promote_all_to_old(&mut self) {
        for metadata in &mut self.pool.metadata {
            metadata.old_starts = metadata.object_starts;
        }
    }

    fn first_direct_root(&self) -> Result<ExecutionWord, MajorPacketError> {
        self.roots
            .iter()
            .copied()
            .find(|root| {
                matches!(
                    word_proof().classify_raw(root.raw()),
                    Ok(DecodedExecutionWord::Direct(_))
                )
            })
            .ok_or(MajorPacketError::Work(WorkRejection::BorrowSourceMissing))
    }

    fn reserve_and_install_call_result(
        &mut self,
        cycle: usize,
        work: &mut WorkBank,
    ) -> Result<ExecutionWord, MajorPacketError> {
        let (page, start) =
            self.pool
                .allocate(Generation::Young, 3, AllocationKind::Application, work)?;
        self.pool.words[page][start] = word_proof().object_header(ObjectKind::Tuple, 2)?;
        let field_one = checked_usize_add(start, 1)?;
        let field_two = checked_usize_add(start, 2)?;
        self.pool.words[page][field_one] =
            word_proof().execution_storage(word_proof().small(cycle_value(1_000, cycle)?)?);
        self.pool.words[page][field_two] =
            word_proof().execution_storage(word_proof().small(cycle_value(2_000, cycle)?)?);
        let result = self.pool.pointer_word(page, start, DirectKind::Boxed)?;
        let slot = self
            .roots
            .last_mut()
            .ok_or(MajorPacketError::Work(WorkRejection::BorrowSourceMissing))?;
        *slot = result;
        Ok(result)
    }

    fn install_cycle_link(
        &mut self,
        cycle: usize,
        work: &mut WorkBank,
    ) -> Result<(), MajorPacketError> {
        let shared = self.roots.get(1).copied().unwrap_or(word_proof().nil());
        let (page, start) =
            self.pool
                .allocate(Generation::Young, 3, AllocationKind::Application, work)?;
        self.pool.words[page][start] = word_proof().object_header(ObjectKind::Tuple, 2)?;
        let field_one = checked_usize_add(start, 1)?;
        let field_two = checked_usize_add(start, 2)?;
        self.pool.words[page][field_one] = word_proof().execution_storage(shared);
        self.pool.words[page][field_two] =
            word_proof().execution_storage(word_proof().small(cycle_value(3_000, cycle)?)?);
        let link = self.pool.pointer_word(page, start, DirectKind::Boxed)?;
        let root = self.first_direct_root()?;
        let object = resolve_direct_in_blocks(&self.pool.words, root)?;
        let (_, field_start) = object_extent(&self.pool.words[object.block], object)?;
        self.pool.words[object.block][field_start] = word_proof().execution_storage(link);
        Ok(())
    }

    fn allocated_words(&self) -> Result<usize, MajorPacketError> {
        self.pool.allocated_words()
    }

    fn retained_words(&self) -> Result<usize, MajorPacketError> {
        self.pool.retained_words()
    }

    fn side_metadata_bytes(&self) -> Result<u64, MajorPacketError> {
        let heap = memory_usize(size_of::<Self>(), MemoryField::SideMetadata)?;
        let pool = self.pool.side_payload_bytes()?;
        // The Vec control is inline in Self. Its backing word capacity is
        // classified once as root payload by memory_point.
        checked_add(heap, pool, MemoryField::SideMetadata)
    }
}

fn write_object_nonmoving(
    heap: &mut NonmovingHeap,
    location: ObjectLocation,
    object: &ObjectSpec,
    locations: &[Option<ObjectLocation>; MAX_OBJECTS],
) -> Result<(), MajorPacketError> {
    debug_assert_eq!(location.generation, object.generation);
    debug_assert_eq!(location.shape, object.shape);
    debug_assert_eq!(Some(location.words), object.words().ok());
    let field_start = match object.shape {
        ObjectShape::Cons => location.start,
        ObjectShape::Tuple => {
            heap.pool.words[location.block][location.start] = word_proof().object_header(
                ObjectKind::Tuple,
                counter_usize(object.fields.len(), WorkCounter::FieldsScanned)?,
            )?;
            checked_usize_add(location.start, 1)?
        }
    };
    for (index, field) in object.fields.iter().copied().enumerate() {
        let word = resolve_logical_nonmoving(heap, field, locations)?;
        let slot = checked_usize_add(field_start, index)?;
        heap.pool.words[location.block][slot] = word_proof().execution_storage(word);
    }
    Ok(())
}

fn resolve_logical_nonmoving(
    heap: &mut NonmovingHeap,
    value: LogicalValue,
    locations: &[Option<ObjectLocation>; MAX_OBJECTS],
) -> Result<ExecutionWord, MajorPacketError> {
    match value {
        LogicalValue::Small(value) => Ok(word_proof().small(value)?),
        LogicalValue::Nil => Ok(word_proof().nil()),
        LogicalValue::Fragment => heap
            .fragment
            .as_ref()
            .ok_or(MajorPacketError::Work(WorkRejection::ExternalOwnerMismatch))?
            .reference(),
        LogicalValue::Object(id) => {
            let location = locations[usize::from(id)]
                .ok_or(MajorPacketError::Work(WorkRejection::MissingObject(id)))?;
            heap.pool.pointer_word(
                location.block,
                location.start,
                match location.shape {
                    ObjectShape::Cons => DirectKind::Cons,
                    ObjectShape::Tuple => DirectKind::Boxed,
                },
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedObject {
    block: usize,
    start: usize,
    kind: DirectKind,
}

trait HeapView {
    fn roots(&self) -> &[ExecutionWord];
    fn fragment(&self) -> Option<&FragmentOwner>;
    fn blocks(&self) -> &[Box<[ObjectStorageWord; BLOCK_WORDS]>];
}

impl HeapView for MovingHeap {
    fn roots(&self) -> &[ExecutionWord] {
        &self.roots
    }

    fn fragment(&self) -> Option<&FragmentOwner> {
        self.fragment.as_ref()
    }

    fn blocks(&self) -> &[Box<[ObjectStorageWord; BLOCK_WORDS]>] {
        &self.pool.words
    }
}

impl HeapView for NonmovingHeap {
    fn roots(&self) -> &[ExecutionWord] {
        &self.roots
    }

    fn fragment(&self) -> Option<&FragmentOwner> {
        self.fragment.as_ref()
    }

    fn blocks(&self) -> &[Box<[ObjectStorageWord; BLOCK_WORDS]>] {
        &self.pool.words
    }
}

fn resolve_direct_in_blocks(
    blocks: &[Box<[ObjectStorageWord; BLOCK_WORDS]>],
    word: ExecutionWord,
) -> Result<ResolvedObject, MajorPacketError> {
    let DecodedExecutionWord::Direct(reference) = word_proof().classify_raw(word.raw())? else {
        return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
    };
    for (block, words) in blocks.iter().enumerate() {
        let base = address_u64(words.as_ptr().addr())?;
        let end = base.checked_add(BLOCK_BYTES).ok_or(MajorPacketError::Work(
            WorkRejection::DirectAddressOutsideOwner(base),
        ))?;
        if (base..end).contains(&reference.address()) {
            let byte_offset =
                reference
                    .address()
                    .checked_sub(base)
                    .ok_or(MajorPacketError::Work(
                        WorkRejection::DirectAddressOutsideOwner(reference.address()),
                    ))?;
            if !byte_offset.is_multiple_of(WORD_BYTES) {
                return Err(MajorPacketError::Work(
                    WorkRejection::DirectAddressOutsideOwner(reference.address()),
                ));
            }
            return Ok(ResolvedObject {
                block,
                start: usize::try_from(byte_offset / WORD_BYTES).map_err(|_| {
                    MajorPacketError::Work(WorkRejection::DirectAddressOutsideOwner(
                        reference.address(),
                    ))
                })?,
                kind: reference.kind(),
            });
        }
    }
    Err(MajorPacketError::Work(
        WorkRejection::DirectAddressOutsideOwner(reference.address()),
    ))
}

fn object_extent(
    words: &[ObjectStorageWord; BLOCK_WORDS],
    object: ResolvedObject,
) -> Result<(usize, usize), MajorPacketError> {
    match object.kind {
        DirectKind::Cons => {
            let end = object
                .start
                .checked_add(2)
                .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?;
            if end > BLOCK_WORDS {
                return Err(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock));
            }
            Ok((2, object.start))
        }
        DirectKind::Boxed => {
            let ObjectStorageControl::Header(header) = words[object.start].decode_control()? else {
                return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
            };
            if header.kind() != ObjectKind::Tuple {
                return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
            }
            let total = usize::try_from(header.total_words()?)
                .map_err(|_| MajorPacketError::Work(WorkRejection::ObjectTooLarge))?;
            let end = object
                .start
                .checked_add(total)
                .ok_or(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock))?;
            if end > BLOCK_WORDS {
                return Err(MajorPacketError::Work(WorkRejection::ObjectCrossesBlock));
            }
            Ok((total, checked_usize_add(object.start, 1)?))
        }
    }
}

fn semantic_snapshot(heap: &impl HeapView) -> Result<SemanticSnapshot, MajorPacketError> {
    let mut snapshot = SemanticSnapshot {
        digest: 0x6d61_6a6f_725f_7631,
        ..SemanticSnapshot::default()
    };
    let mut queue = VecDeque::new();
    let mut seen = Vec::<(u64, u64)>::new();
    for (index, root) in heap.roots().iter().copied().enumerate() {
        snapshot.digest = mix(
            snapshot.digest,
            counter_usize(index, WorkCounter::RootsScanned)?,
        );
        queue.push_back(root);
    }
    while let Some(word) = queue.pop_front() {
        match word_proof().classify_raw(word.raw())? {
            DecodedExecutionWord::Small(value) => {
                snapshot.digest = mix(
                    snapshot.digest,
                    u64::from_ne_bytes(value.to_ne_bytes()) ^ 0x11,
                );
            }
            DecodedExecutionWord::Atom(index) => {
                snapshot.digest = mix(snapshot.digest, u64::from(index) ^ 0x22);
            }
            DecodedExecutionWord::Nil => {
                snapshot.digest = mix(snapshot.digest, 0x33);
            }
            DecodedExecutionWord::NonValue => {
                return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
            }
            DecodedExecutionWord::External(reference) => {
                let fragment = heap
                    .fragment()
                    .ok_or(MajorPacketError::Work(WorkRejection::ExternalOwnerMismatch))?;
                let fragment_offset = usize::try_from(reference.word_offset()).map_err(|_| {
                    MajorPacketError::Work(WorkRejection::FragmentOffsetOutsideOwner)
                })?;
                if reference.owner_slot() != fragment.owner_slot
                    || fragment_offset >= fragment.live_words
                {
                    return Err(MajorPacketError::Work(
                        WorkRejection::FragmentOffsetOutsideOwner,
                    ));
                }
                snapshot.fragment_edges = snapshot.fragment_edges.checked_add(1).ok_or(
                    MajorPacketError::CounterOverflow(WorkCounter::ExternalReferencesPreserved),
                )?;
                snapshot.digest = mix(snapshot.digest, 0x44);
                snapshot.digest = mix(snapshot.digest, fragment.generation);
                for field in &fragment.words[1..fragment.live_words] {
                    let decoded = field.decode_execution()?;
                    let DecodedExecutionWord::Small(value) =
                        word_proof().classify_raw(decoded.raw())?
                    else {
                        return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
                    };
                    snapshot.digest = mix(snapshot.digest, u64::from_ne_bytes(value.to_ne_bytes()));
                }
            }
            DecodedExecutionWord::Direct(reference) => {
                if let Some((_, ordinal)) = seen
                    .iter()
                    .find(|(address, _)| *address == reference.address())
                {
                    snapshot.alias_edges = snapshot.alias_edges.checked_add(1).ok_or(
                        MajorPacketError::CounterOverflow(WorkCounter::ForwardingHits),
                    )?;
                    snapshot.digest = mix(snapshot.digest, *ordinal ^ 0x55);
                    continue;
                }
                let ordinal = counter_usize(seen.len(), WorkCounter::ObjectsVisited)?;
                seen.push((reference.address(), ordinal));
                snapshot.digest = mix(snapshot.digest, ordinal ^ 0x66);
                let object = resolve_direct_in_blocks(heap.blocks(), word)?;
                let (object_words, field_start) =
                    object_extent(&heap.blocks()[object.block], object)?;
                snapshot.process_objects = snapshot.process_objects.checked_add(1).ok_or(
                    MajorPacketError::CounterOverflow(WorkCounter::ObjectsVisited),
                )?;
                let object_words_u64 = counter_usize(object_words, WorkCounter::WordsVisited)?;
                snapshot.process_words = snapshot
                    .process_words
                    .checked_add(object_words_u64)
                    .ok_or(MajorPacketError::CounterOverflow(WorkCounter::WordsVisited))?;
                snapshot.digest = mix(snapshot.digest, object_words_u64);
                snapshot.digest = mix(
                    snapshot.digest,
                    match object.kind {
                        DirectKind::Boxed => 0x77,
                        DirectKind::Cons => 0x88,
                    },
                );
                let fields = match object.kind {
                    DirectKind::Cons => object_words,
                    DirectKind::Boxed => object_words
                        .checked_sub(1)
                        .ok_or(MajorPacketError::Work(WorkRejection::InvalidObjectKind))?,
                };
                let field_end = checked_usize_add(field_start, fields)?;
                for field in &heap.blocks()[object.block][field_start..field_end] {
                    queue.push_back(field.decode_execution()?);
                }
            }
        }
    }
    Ok(snapshot)
}

fn mix(state: u64, value: u64) -> u64 {
    // This is deliberately modular hash arithmetic. The digest is used only
    // for semantic/locality equality, never as a count, byte size, duration,
    // or other quantitative evidence.
    state
        .rotate_left(11)
        .wrapping_mul(0x9e37_79b1_85eb_ca87)
        .wrapping_add(value ^ 0xa076_1d64_78bd_642f)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalitySide {
    Source,
    Destination,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LocalityTracker {
    source_blocks: u64,
    destination_blocks: u64,
    transitions: u64,
    sequential_runs: u64,
    last_side: Option<LocalitySide>,
    last_block: usize,
    last_end: usize,
    digest: u64,
}

impl LocalityTracker {
    fn record(
        &mut self,
        side: LocalitySide,
        block: usize,
        start: usize,
        words: usize,
    ) -> Result<(), MajorPacketError> {
        if block >= 64 {
            return Err(MajorPacketError::Work(WorkRejection::TooManyBlocks));
        }
        let bit = word_mask(block, 1)?;
        match side {
            LocalitySide::Source => self.source_blocks |= bit,
            LocalitySide::Destination => self.destination_blocks |= bit,
        }
        let sequential =
            self.last_side == Some(side) && self.last_block == block && self.last_end == start;
        if !sequential {
            self.sequential_runs =
                self.sequential_runs
                    .checked_add(1)
                    .ok_or(MajorPacketError::CounterOverflow(
                        WorkCounter::SequentialWordRuns,
                    ))?;
        }
        if self.last_side.is_some() && (self.last_side != Some(side) || self.last_block != block) {
            self.transitions =
                self.transitions
                    .checked_add(1)
                    .ok_or(MajorPacketError::CounterOverflow(
                        WorkCounter::BlockTransitions,
                    ))?;
        }
        self.last_side = Some(side);
        self.last_block = block;
        self.last_end = checked_usize_add(start, words)?;
        let side_code = match side {
            LocalitySide::Source => 1_u64,
            LocalitySide::Destination => 2_u64,
        };
        let side_bits = side_code
            .checked_shl(56)
            .ok_or(MajorPacketError::CounterOverflow(
                WorkCounter::BlockTransitions,
            ))?;
        let block_bits = counter_usize(block, WorkCounter::SourceBlocksTouched)?
            .checked_shl(32)
            .ok_or(MajorPacketError::CounterOverflow(
                WorkCounter::SourceBlocksTouched,
            ))?;
        let start_bits = counter_usize(start, WorkCounter::WordsVisited)?
            .checked_shl(16)
            .ok_or(MajorPacketError::CounterOverflow(WorkCounter::WordsVisited))?;
        let word_bits = counter_usize(words, WorkCounter::WordsVisited)?;
        self.digest = mix(self.digest, side_bits | block_bits | start_bits | word_bits);
        Ok(())
    }

    fn finish(self, work: &mut WorkBank) -> Result<u64, MajorPacketError> {
        work.add(
            WorkCounter::SourceBlocksTouched,
            u64::from(self.source_blocks.count_ones()),
        )?;
        work.add(
            WorkCounter::DestinationBlocksTouched,
            u64::from(self.destination_blocks.count_ones()),
        )?;
        work.add(WorkCounter::BlockTransitions, self.transitions)?;
        work.add(WorkCounter::SequentialWordRuns, self.sequential_runs)?;
        Ok(self.digest)
    }
}

struct MemoryPointInput<'a> {
    process_live_words: usize,
    process_allocated_words: usize,
    process_dead_words: usize,
    process_duplicate_words: usize,
    process_retained_words: usize,
    root_capacity: usize,
    fragment: Option<&'a FragmentOwner>,
    side_metadata_bytes: u64,
    transient_payload_bytes: u64,
    transient_metadata_bytes: u64,
    process_blocks: usize,
}

fn memory_point(input: MemoryPointInput<'_>) -> Result<MemoryPoint, MajorPacketError> {
    let MemoryPointInput {
        process_live_words,
        process_allocated_words,
        process_dead_words,
        process_duplicate_words,
        process_retained_words,
        root_capacity,
        fragment,
        side_metadata_bytes,
        transient_payload_bytes,
        transient_metadata_bytes,
        process_blocks,
    } = input;
    let process_live_bytes = checked_mul(
        memory_usize(process_live_words, MemoryField::ProcessPayload)?,
        WORD_BYTES,
        MemoryField::ProcessPayload,
    )?;
    let process_allocated_bytes = checked_mul(
        memory_usize(process_allocated_words, MemoryField::ProcessPayload)?,
        WORD_BYTES,
        MemoryField::ProcessPayload,
    )?;
    let process_dead_bytes = checked_mul(
        memory_usize(process_dead_words, MemoryField::ProcessPayload)?,
        WORD_BYTES,
        MemoryField::ProcessPayload,
    )?;
    let process_duplicate_live_bytes = checked_mul(
        memory_usize(process_duplicate_words, MemoryField::ProcessPayload)?,
        WORD_BYTES,
        MemoryField::ProcessPayload,
    )?;
    let process_retained_bytes = checked_mul(
        memory_usize(process_retained_words, MemoryField::ProcessPayload)?,
        WORD_BYTES,
        MemoryField::ProcessPayload,
    )?;
    let process_reserved_bytes = process_retained_bytes
        .checked_sub(process_allocated_bytes)
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    let root_payload_bytes = checked_mul(
        memory_usize(root_capacity, MemoryField::RootPayload)?,
        memory_usize(size_of::<ExecutionWord>(), MemoryField::RootPayload)?,
        MemoryField::RootPayload,
    )?;
    let fragment_live_bytes = checked_mul(
        memory_usize(
            fragment.map_or(0, |owner| owner.live_words),
            MemoryField::FragmentPayload,
        )?,
        WORD_BYTES,
        MemoryField::FragmentPayload,
    )?;
    let fragment_retained_bytes = checked_mul(
        memory_usize(
            fragment.map_or(0, |owner| owner.words.len()),
            MemoryField::FragmentPayload,
        )?,
        WORD_BYTES,
        MemoryField::FragmentPayload,
    )?;
    let fragment_slack_bytes = fragment_retained_bytes
        .checked_sub(fragment_live_bytes)
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    let total_retained_bytes = [
        process_retained_bytes,
        root_payload_bytes,
        fragment_retained_bytes,
        side_metadata_bytes,
        transient_payload_bytes,
        transient_metadata_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, value| {
        checked_add(total, value, MemoryField::Total)
    })?;
    let classified_allocated = [
        process_live_bytes,
        process_dead_bytes,
        process_duplicate_live_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, value| {
        checked_add(total, value, MemoryField::ProcessPayload)
    })?;
    if classified_allocated != process_allocated_bytes {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    Ok(MemoryPoint {
        process_live_bytes,
        process_allocated_bytes,
        process_dead_bytes,
        process_duplicate_live_bytes,
        process_retained_bytes,
        process_reserved_bytes,
        root_payload_bytes,
        fragment_live_bytes,
        fragment_retained_bytes,
        fragment_slack_bytes,
        side_metadata_bytes,
        transient_payload_bytes,
        transient_metadata_bytes,
        process_blocks: memory_usize(process_blocks, MemoryField::ProcessPayload)?,
        total_retained_bytes,
    })
}

fn moving_stable_memory(
    heap: &MovingHeap,
    semantic: SemanticSnapshot,
) -> Result<MemoryPoint, MajorPacketError> {
    let allocated = heap.allocated_words()?;
    let live = usize::try_from(semantic.process_words)
        .map_err(|_| MajorPacketError::MemoryOverflow(MemoryField::ProcessPayload))?;
    let dead = allocated.checked_sub(live).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))?;
    memory_point(MemoryPointInput {
        process_live_words: live,
        process_allocated_words: allocated,
        process_dead_words: dead,
        process_duplicate_words: 0,
        process_retained_words: heap.retained_words()?,
        root_capacity: heap.roots.capacity(),
        fragment: heap.fragment.as_ref(),
        side_metadata_bytes: heap.side_metadata_bytes()?,
        transient_payload_bytes: 0,
        transient_metadata_bytes: 0,
        process_blocks: heap.pool.words.len(),
    })
}

fn moving_transient_memory(
    heap: &MovingHeap,
    semantic: SemanticSnapshot,
    destination: Option<&MovingBlockPool>,
    destination_root_capacity: Option<usize>,
    transient_payload_bytes: u64,
    transient_metadata_bytes: u64,
) -> Result<MemoryPoint, MajorPacketError> {
    if destination.is_some() != destination_root_capacity.is_some() {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    let source_allocated = heap.allocated_words()?;
    let live = usize::try_from(semantic.process_words)
        .map_err(|_| MajorPacketError::MemoryOverflow(MemoryField::ProcessPayload))?;
    let source_dead = source_allocated
        .checked_sub(live)
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    let destination_allocated = destination
        .map(MovingBlockPool::allocated_words)
        .transpose()?
        .unwrap_or(0);
    let destination_retained = destination
        .map(MovingBlockPool::retained_words)
        .transpose()?
        .unwrap_or(0);
    let destination_side = if let Some(destination) = destination {
        checked_add(
            checked_add(
                memory_usize(size_of::<MovingBlockPool>(), MemoryField::SideMetadata)?,
                destination.side_payload_bytes()?,
                MemoryField::SideMetadata,
            )?,
            memory_usize(size_of::<Vec<ExecutionWord>>(), MemoryField::SideMetadata)?,
            MemoryField::SideMetadata,
        )?
    } else {
        0
    };
    let side = checked_add(
        heap.side_metadata_bytes()?,
        destination_side,
        MemoryField::SideMetadata,
    )?;
    memory_point(MemoryPointInput {
        process_live_words: live,
        process_allocated_words: checked_usize_add(source_allocated, destination_allocated)?,
        process_dead_words: source_dead,
        process_duplicate_words: destination_allocated,
        process_retained_words: checked_usize_add(heap.retained_words()?, destination_retained)?,
        root_capacity: checked_usize_add(
            heap.roots.capacity(),
            destination_root_capacity.unwrap_or(0),
        )?,
        fragment: heap.fragment.as_ref(),
        side_metadata_bytes: side,
        transient_payload_bytes,
        transient_metadata_bytes,
        process_blocks: checked_usize_add(
            heap.pool.words.len(),
            destination.map_or(0, |pool| pool.words.len()),
        )?,
    })
}

fn nonmoving_stable_memory(
    heap: &NonmovingHeap,
    semantic: SemanticSnapshot,
    transient_metadata_bytes: u64,
) -> Result<MemoryPoint, MajorPacketError> {
    let allocated = heap.allocated_words()?;
    let live = usize::try_from(semantic.process_words)
        .map_err(|_| MajorPacketError::MemoryOverflow(MemoryField::ProcessPayload))?;
    let dead = allocated.checked_sub(live).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))?;
    memory_point(MemoryPointInput {
        process_live_words: live,
        process_allocated_words: allocated,
        process_dead_words: dead,
        process_duplicate_words: 0,
        process_retained_words: heap.retained_words()?,
        root_capacity: heap.roots.capacity(),
        fragment: heap.fragment.as_ref(),
        side_metadata_bytes: heap.side_metadata_bytes()?,
        transient_payload_bytes: 0,
        transient_metadata_bytes,
        process_blocks: heap.pool.words.len(),
    })
}

fn keep_larger_peak(current: &mut MemoryPoint, candidate: MemoryPoint) {
    if candidate.total_retained_bytes > current.total_retained_bytes {
        *current = candidate;
    }
}

fn collection_queue_metadata_bytes(capacity: usize) -> Result<u64, MajorPacketError> {
    checked_add(
        memory_usize(
            size_of::<VecDeque<ExecutionWord>>(),
            MemoryField::TransientMetadata,
        )?,
        checked_mul(
            memory_usize(capacity, MemoryField::TransientMetadata)?,
            memory_usize(size_of::<ExecutionWord>(), MemoryField::TransientMetadata)?,
            MemoryField::TransientMetadata,
        )?,
        MemoryField::TransientMetadata,
    )
}

fn empty_page_metadata_bytes(capacity: usize) -> Result<u64, MajorPacketError> {
    checked_add(
        memory_usize(size_of::<Vec<usize>>(), MemoryField::TransientMetadata)?,
        checked_mul(
            memory_usize(capacity, MemoryField::TransientMetadata)?,
            memory_usize(size_of::<usize>(), MemoryField::TransientMetadata)?,
            MemoryField::TransientMetadata,
        )?,
        MemoryField::TransientMetadata,
    )
}

fn pause_sample(work: WorkBank) -> Result<PauseWorkSample, MajorPacketError> {
    Ok(PauseWorkSample {
        roots_scanned: work.get(WorkCounter::RootsScanned),
        objects_visited: work.get(WorkCounter::ObjectsVisited),
        words_visited: work.get(WorkCounter::WordsVisited),
        words_copied: work.get(WorkCounter::WordsCopied),
        reference_rewrites: work
            .get(WorkCounter::InteriorReferencesRewritten)
            .checked_add(work.get(WorkCounter::RootsRewritten))
            .ok_or(MajorPacketError::CounterOverflow(
                WorkCounter::InteriorReferencesRewritten,
            ))?,
        owner_probes: work.get(WorkCounter::DirectOwnerProbes),
        blocks_touched: work
            .get(WorkCounter::SourceBlocksTouched)
            .checked_add(work.get(WorkCounter::DestinationBlocksTouched))
            .ok_or(MajorPacketError::CounterOverflow(
                WorkCounter::SourceBlocksTouched,
            ))?,
        block_transitions: work.get(WorkCounter::BlockTransitions),
        sequential_word_runs: work.get(WorkCounter::SequentialWordRuns),
    })
}

fn resolve_moving_source(
    pool: &MovingBlockPool,
    word: ExecutionWord,
    work: &mut WorkBank,
) -> Result<ResolvedObject, MajorPacketError> {
    let DecodedExecutionWord::Direct(reference) = word_proof().classify_raw(word.raw())? else {
        return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
    };
    for (block, words) in pool.words.iter().enumerate() {
        work.add(WorkCounter::DirectOwnerProbes, 1)?;
        let base = address_u64(words.as_ptr().addr())?;
        let end = base.checked_add(BLOCK_BYTES).ok_or(MajorPacketError::Work(
            WorkRejection::DirectAddressOutsideOwner(base),
        ))?;
        if (base..end).contains(&reference.address()) {
            let byte_offset =
                reference
                    .address()
                    .checked_sub(base)
                    .ok_or(MajorPacketError::Work(
                        WorkRejection::DirectAddressOutsideOwner(reference.address()),
                    ))?;
            if !byte_offset.is_multiple_of(WORD_BYTES) {
                return Err(MajorPacketError::Work(
                    WorkRejection::DirectAddressOutsideOwner(reference.address()),
                ));
            }
            return Ok(ResolvedObject {
                block,
                start: usize::try_from(byte_offset / WORD_BYTES).map_err(|_| {
                    MajorPacketError::Work(WorkRejection::DirectAddressOutsideOwner(
                        reference.address(),
                    ))
                })?,
                kind: reference.kind(),
            });
        }
    }
    Err(MajorPacketError::Work(
        WorkRejection::DirectAddressOutsideOwner(reference.address()),
    ))
}

fn destination_word(
    destination: &mut MovingBlockPool,
    global_offset: u64,
    kind: DirectKind,
) -> Result<ExecutionWord, MajorPacketError> {
    let offset = usize::try_from(global_offset).map_err(|_| {
        MajorPacketError::Work(WorkRejection::InvalidForwardingOffset(global_offset))
    })?;
    let block = offset / BLOCK_WORDS;
    let start = offset % BLOCK_WORDS;
    if block >= destination.words.len()
        || start >= usize::from(destination.metadata[block].used_words)
    {
        return Err(MajorPacketError::Work(
            WorkRejection::InvalidForwardingOffset(global_offset),
        ));
    }
    destination.pointer_word(block, start, kind)
}

struct MovingCollectionState<'a> {
    source: &'a mut MovingBlockPool,
    destination: MovingBlockPool,
    queue: VecDeque<ExecutionWord>,
    work: WorkBank,
    locality: LocalityTracker,
    live_old_words: usize,
    live_young_words: usize,
}

impl MovingCollectionState<'_> {
    fn evacuate(&mut self, word: ExecutionWord) -> Result<ExecutionWord, MajorPacketError> {
        match word_proof().classify_raw(word.raw())? {
            DecodedExecutionWord::Direct(reference) => {
                self.work.add(WorkCounter::ForwardingProbes, 1)?;
                let object = resolve_moving_source(self.source, word, &mut self.work)?;
                let first = self.source.words[object.block][object.start];
                if let Ok(ObjectStorageControl::Forwarding {
                    to_space_word_offset,
                }) = first.decode_control()
                {
                    self.work.add(WorkCounter::ForwardingHits, 1)?;
                    return destination_word(
                        &mut self.destination,
                        to_space_word_offset,
                        reference.kind(),
                    );
                }
                let (object_words, _) = object_extent(&self.source.words[object.block], object)?;
                self.locality.record(
                    LocalitySide::Source,
                    object.block,
                    object.start,
                    object_words,
                )?;
                self.work.add(WorkCounter::ObjectsVisited, 1)?;
                self.work.add(
                    WorkCounter::WordsVisited,
                    counter_usize(object_words, WorkCounter::WordsVisited)?,
                )?;
                self.work.add(WorkCounter::ForwardingInserts, 1)?;
                self.work.add(WorkCounter::ObjectsCopied, 1)?;
                self.work.add(
                    WorkCounter::WordsCopied,
                    counter_usize(object_words, WorkCounter::WordsCopied)?,
                )?;
                match self.source.metadata[object.block].generation {
                    Generation::Old => {
                        self.live_old_words = checked_usize_add(self.live_old_words, object_words)?;
                    }
                    Generation::Young => {
                        self.live_young_words =
                            checked_usize_add(self.live_young_words, object_words)?;
                    }
                }
                let (destination_block, destination_start) = self.destination.allocate(
                    Generation::Young,
                    object_words,
                    AllocationKind::Collector,
                    &mut self.work,
                )?;
                let source_end = checked_usize_add(object.start, object_words)?;
                let destination_end = checked_usize_add(destination_start, object_words)?;
                let source_range = object.start..source_end;
                let destination_range = destination_start..destination_end;
                self.destination.words[destination_block][destination_range]
                    .copy_from_slice(&self.source.words[object.block][source_range]);
                self.locality.record(
                    LocalitySide::Destination,
                    destination_block,
                    destination_start,
                    object_words,
                )?;
                let global_offset = destination_block
                    .checked_mul(BLOCK_WORDS)
                    .and_then(|offset| offset.checked_add(destination_start))
                    .ok_or(MajorPacketError::Work(
                        WorkRejection::InvalidForwardingOffset(u64::MAX),
                    ))?;
                self.source.words[object.block][object.start] = word_proof().forwarding(
                    counter_usize(global_offset, WorkCounter::ForwardingInserts)?,
                )?;
                let copied = self.destination.pointer_word(
                    destination_block,
                    destination_start,
                    object.kind,
                )?;
                self.queue.push_back(copied);
                Ok(copied)
            }
            DecodedExecutionWord::External(_) => {
                self.work.add(WorkCounter::ExternalReferencesPreserved, 1)?;
                Ok(word)
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil => Ok(word),
            DecodedExecutionWord::NonValue => {
                Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind))
            }
        }
    }

    fn scan_destination(&mut self) -> Result<(), MajorPacketError> {
        while let Some(word) = self.queue.pop_front() {
            let object = resolve_direct_in_blocks(&self.destination.words, word)?;
            let (object_words, field_start) =
                object_extent(&self.destination.words[object.block], object)?;
            let fields = match object.kind {
                DirectKind::Cons => object_words,
                DirectKind::Boxed => object_words
                    .checked_sub(1)
                    .ok_or(MajorPacketError::Work(WorkRejection::InvalidObjectKind))?,
            };
            self.work.add(
                WorkCounter::FieldsScanned,
                counter_usize(fields, WorkCounter::FieldsScanned)?,
            )?;
            for index in 0..fields {
                let slot = checked_usize_add(field_start, index)?;
                let value = self.destination.words[object.block][slot].decode_execution()?;
                match word_proof().classify_raw(value.raw())? {
                    DecodedExecutionWord::Direct(_) => {
                        self.work.add(WorkCounter::ReferenceFieldsScanned, 1)?;
                        let rewritten = self.evacuate(value)?;
                        self.destination.words[object.block][slot] =
                            word_proof().execution_storage(rewritten);
                        self.work.add(WorkCounter::InteriorReferencesRewritten, 1)?;
                    }
                    DecodedExecutionWord::External(_) => {
                        self.work.add(WorkCounter::ReferenceFieldsScanned, 1)?;
                        self.work.add(WorkCounter::ExternalReferencesPreserved, 1)?;
                    }
                    DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::Nil => {}
                    DecodedExecutionWord::NonValue => {
                        return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
                    }
                }
            }
        }
        Ok(())
    }
}

struct MovingCollectionResult {
    pool: MovingBlockPool,
    roots: Vec<ExecutionWord>,
    work: WorkBank,
    locality_digest: u64,
    queue_capacity: usize,
    live_old_words: usize,
    live_young_words: usize,
}

fn collect_moving_major(heap: &mut MovingHeap) -> Result<MovingCollectionResult, MajorPacketError> {
    let destination_capacity = heap.pool.limit;
    let source_allocated_old = heap
        .pool
        .metadata
        .iter()
        .filter(|meta| meta.generation == Generation::Old)
        .try_fold(0_usize, |total, meta| {
            checked_usize_add(total, usize::from(meta.used_words))
        })?;
    let source_allocated_young = heap
        .pool
        .metadata
        .iter()
        .filter(|meta| meta.generation == Generation::Young)
        .try_fold(0_usize, |total, meta| {
            checked_usize_add(total, usize::from(meta.used_words))
        })?;
    let source_allocated = checked_usize_add(source_allocated_old, source_allocated_young)?;
    let mut state = MovingCollectionState {
        source: &mut heap.pool,
        destination: MovingBlockPool::new(destination_capacity)?,
        queue: VecDeque::with_capacity(source_allocated),
        work: WorkBank::default(),
        locality: LocalityTracker::default(),
        live_old_words: 0,
        live_young_words: 0,
    };
    state.work.add(WorkCounter::FullCollections, 1)?;
    let mut roots = Vec::with_capacity(heap.roots.capacity());
    for root in heap.roots.iter().copied() {
        state.work.add(WorkCounter::RootsScanned, 1)?;
        let rewritten = state.evacuate(root)?;
        if rewritten.raw() == root.raw() {
            state.work.add(WorkCounter::RootsPreserved, 1)?;
        } else {
            state.work.add(WorkCounter::RootsRewritten, 1)?;
        }
        roots.push(rewritten);
    }
    state.scan_destination()?;
    let reclaimed_old = source_allocated_old
        .checked_sub(state.live_old_words)
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    let reclaimed_young = source_allocated_young
        .checked_sub(state.live_young_words)
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    state.work.add(
        WorkCounter::OldWordsReclaimed,
        counter_usize(reclaimed_old, WorkCounter::OldWordsReclaimed)?,
    )?;
    state.work.add(
        WorkCounter::YoungWordsReclaimed,
        counter_usize(reclaimed_young, WorkCounter::YoungWordsReclaimed)?,
    )?;
    state.work.add(
        WorkCounter::BlocksReleased,
        counter_usize(state.source.words.len(), WorkCounter::BlocksReleased)?,
    )?;
    let resolved_forwarding = state
        .work
        .get(WorkCounter::ForwardingInserts)
        .checked_add(state.work.get(WorkCounter::ForwardingHits))
        .ok_or(MajorPacketError::CounterOverflow(
            WorkCounter::ForwardingProbes,
        ))?;
    if state.work.get(WorkCounter::ForwardingProbes) != resolved_forwarding {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    let locality = core::mem::take(&mut state.locality);
    let locality_digest = locality.finish(&mut state.work)?;
    Ok(MovingCollectionResult {
        pool: state.destination,
        roots,
        work: state.work,
        locality_digest,
        queue_capacity: state.queue.capacity(),
        live_old_words: state.live_old_words,
        live_young_words: state.live_young_words,
    })
}

fn resolve_nonmoving_source(
    words: &[Box<[ObjectStorageWord; BLOCK_WORDS]>],
    word: ExecutionWord,
    work: &mut WorkBank,
) -> Result<ResolvedObject, MajorPacketError> {
    let DecodedExecutionWord::Direct(reference) = word_proof().classify_raw(word.raw())? else {
        return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
    };
    for (block, owner) in words.iter().enumerate() {
        work.add(WorkCounter::DirectOwnerProbes, 1)?;
        let base = address_u64(owner.as_ptr().addr())?;
        let end = base.checked_add(BLOCK_BYTES).ok_or(MajorPacketError::Work(
            WorkRejection::DirectAddressOutsideOwner(base),
        ))?;
        if (base..end).contains(&reference.address()) {
            let byte_offset =
                reference
                    .address()
                    .checked_sub(base)
                    .ok_or(MajorPacketError::Work(
                        WorkRejection::DirectAddressOutsideOwner(reference.address()),
                    ))?;
            if !byte_offset.is_multiple_of(WORD_BYTES) {
                return Err(MajorPacketError::Work(
                    WorkRejection::DirectAddressOutsideOwner(reference.address()),
                ));
            }
            return Ok(ResolvedObject {
                block,
                start: usize::try_from(byte_offset / WORD_BYTES).map_err(|_| {
                    MajorPacketError::Work(WorkRejection::DirectAddressOutsideOwner(
                        reference.address(),
                    ))
                })?,
                kind: reference.kind(),
            });
        }
    }
    Err(MajorPacketError::Work(
        WorkRejection::DirectAddressOutsideOwner(reference.address()),
    ))
}

fn object_at_start(
    words: &[ObjectStorageWord; BLOCK_WORDS],
    block: usize,
    start: usize,
) -> Result<ResolvedObject, MajorPacketError> {
    let kind = match words[start].decode_control() {
        Ok(ObjectStorageControl::Header(header)) if header.kind() == ObjectKind::Tuple => {
            DirectKind::Boxed
        }
        Ok(_) => return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind)),
        Err(ExecutionWordError::NotHeapControl) => DirectKind::Cons,
        Err(error) => return Err(MajorPacketError::Encoding(error)),
    };
    Ok(ResolvedObject { block, start, kind })
}

struct NonmovingCollectionResult {
    work: WorkBank,
    locality_digest: u64,
    queue_capacity: usize,
    empty_pages: Vec<usize>,
}

fn collect_nonmoving_major_parts(
    words: &[Box<[ObjectStorageWord; BLOCK_WORDS]>],
    metadata: &mut [NonmovingPageMeta],
    roots: &[ExecutionWord],
) -> Result<NonmovingCollectionResult, MajorPacketError> {
    let allocated_objects = metadata.iter().try_fold(0_usize, |total, page| {
        let objects = usize::try_from(page.object_starts.count_ones())
            .map_err(|_| MajorPacketError::CounterOverflow(WorkCounter::SweepObjectsVisited))?;
        checked_usize_add(total, objects)
    })?;
    let mut work = WorkBank::default();
    let mut locality = LocalityTracker::default();
    let mut queue = VecDeque::with_capacity(allocated_objects);
    work.add(WorkCounter::FullCollections, 1)?;
    for root in roots.iter().copied() {
        work.add(WorkCounter::RootsScanned, 1)?;
        work.add(WorkCounter::RootsPreserved, 1)?;
        queue.push_back(root);
    }
    while let Some(word) = queue.pop_front() {
        match word_proof().classify_raw(word.raw())? {
            DecodedExecutionWord::Direct(_) => {
                work.add(WorkCounter::MarkProbes, 1)?;
                let object = resolve_nonmoving_source(words, word, &mut work)?;
                let start_bit = word_mask(object.start, 1)?;
                if metadata[object.block].mark_starts & start_bit != 0 {
                    work.add(WorkCounter::MarkHits, 1)?;
                    continue;
                }
                if metadata[object.block].object_starts & start_bit == 0 {
                    return Err(MajorPacketError::Work(
                        WorkRejection::DirectAddressOutsideOwner(word.raw()),
                    ));
                }
                metadata[object.block].mark_starts |= start_bit;
                work.add(WorkCounter::MarkInserts, 1)?;
                let (object_words, field_start) = object_extent(&words[object.block], object)?;
                locality.record(
                    LocalitySide::Source,
                    object.block,
                    object.start,
                    object_words,
                )?;
                work.add(WorkCounter::ObjectsVisited, 1)?;
                work.add(
                    WorkCounter::WordsVisited,
                    counter_usize(object_words, WorkCounter::WordsVisited)?,
                )?;
                let fields = match object.kind {
                    DirectKind::Cons => object_words,
                    DirectKind::Boxed => object_words
                        .checked_sub(1)
                        .ok_or(MajorPacketError::Work(WorkRejection::InvalidObjectKind))?,
                };
                work.add(
                    WorkCounter::FieldsScanned,
                    counter_usize(fields, WorkCounter::FieldsScanned)?,
                )?;
                let field_end = checked_usize_add(field_start, fields)?;
                for field in &words[object.block][field_start..field_end] {
                    let value = field.decode_execution()?;
                    match word_proof().classify_raw(value.raw())? {
                        DecodedExecutionWord::Direct(_) => {
                            work.add(WorkCounter::ReferenceFieldsScanned, 1)?;
                            queue.push_back(value);
                        }
                        DecodedExecutionWord::External(_) => {
                            work.add(WorkCounter::ReferenceFieldsScanned, 1)?;
                            work.add(WorkCounter::ExternalReferencesPreserved, 1)?;
                        }
                        DecodedExecutionWord::Small(_)
                        | DecodedExecutionWord::Atom(_)
                        | DecodedExecutionWord::Nil => {}
                        DecodedExecutionWord::NonValue => {
                            return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
                        }
                    }
                }
            }
            DecodedExecutionWord::External(_) => {
                work.add(WorkCounter::ExternalReferencesPreserved, 1)?;
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil => {}
            DecodedExecutionWord::NonValue => {
                return Err(MajorPacketError::Work(WorkRejection::InvalidObjectKind));
            }
        }
    }

    for (page, page_metadata) in metadata.iter_mut().enumerate() {
        let mut starts = page_metadata.object_starts;
        while starts != 0 {
            let start = usize::try_from(starts.trailing_zeros())
                .map_err(|_| MajorPacketError::CounterOverflow(WorkCounter::SweepObjectsVisited))?;
            let start_bit = word_mask(start, 1)?;
            starts &= !start_bit;
            work.add(WorkCounter::SweepObjectsVisited, 1)?;
            if page_metadata.mark_starts & start_bit != 0 {
                continue;
            }
            let object = object_at_start(&words[page], page, start)?;
            let (object_words, _) = object_extent(&words[page], object)?;
            let mask = word_mask(start, object_words)?;
            page_metadata.allocated_words &= !mask;
            page_metadata.object_starts &= !start_bit;
            if page_metadata.old_starts & start_bit != 0 {
                work.add(
                    WorkCounter::OldWordsReclaimed,
                    counter_usize(object_words, WorkCounter::OldWordsReclaimed)?,
                )?;
            } else {
                work.add(
                    WorkCounter::YoungWordsReclaimed,
                    counter_usize(object_words, WorkCounter::YoungWordsReclaimed)?,
                )?;
            }
            page_metadata.old_starts &= !start_bit;
        }
        page_metadata.mark_starts = 0;
    }
    let empty_pages = metadata
        .iter()
        .enumerate()
        .filter_map(|(index, page)| (page.allocated_words == 0).then_some(index))
        .collect::<Vec<_>>();
    let resolved_marks = work
        .get(WorkCounter::MarkInserts)
        .checked_add(work.get(WorkCounter::MarkHits))
        .ok_or(MajorPacketError::CounterOverflow(WorkCounter::MarkProbes))?;
    if work.get(WorkCounter::MarkProbes) != resolved_marks {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    let locality_digest = locality.finish(&mut work)?;
    Ok(NonmovingCollectionResult {
        work,
        locality_digest,
        queue_capacity: queue.capacity(),
        empty_pages,
    })
}

fn release_nonmoving_empty_pages(
    heap: &mut NonmovingHeap,
    empty_pages: &[usize],
    work: &mut WorkBank,
) -> Result<(), MajorPacketError> {
    for page in empty_pages.iter().copied().rev() {
        if heap.pool.metadata[page].allocated_words != 0 {
            return Err(MajorPacketError::Work(
                WorkRejection::CollectionConservation,
            ));
        }
        heap.pool.words.remove(page);
        heap.pool.metadata.remove(page);
        work.add(WorkCounter::BlocksReleased, 1)?;
    }
    Ok(())
}

fn extent_digest(words: &[ObjectStorageWord]) -> u64 {
    words
        .iter()
        .fold(0x6578_7465_6e74_0001_u64, |digest, word| {
            mix(digest, word.raw())
        })
}

fn run_moving_scenario(
    scenario: MajorScenario,
    spec: &ScenarioSpec,
) -> Result<MajorScenarioPacket, MajorPacketError> {
    let mut total_work = WorkBank::default();
    let mut heap = MovingHeap::build(spec, &mut total_work)?;
    let initial_semantic = semantic_snapshot(&heap)?;
    let initial = moving_stable_memory(&heap, initial_semantic)?;
    let mut peak = initial;
    let mut last_before = initial_semantic;
    let mut last_after = initial_semantic;
    let mut cycle_work = Vec::with_capacity(FULL_CYCLES);
    let mut locality_trace_digest = 0x6d6f_7669_6e67_0001_u64;
    let mut call_overlap_cycles = 0_usize;

    for cycle in 0..FULL_CYCLES {
        if cycle > 0 {
            heap.promote_all_to_old();
            if matches!(
                scenario,
                MajorScenario::FragmentBearing | MajorScenario::TransientPeak
            ) {
                heap.install_cycle_link(cycle, &mut total_work)?;
            }
        }

        let borrowed_address = if scenario.has_heap_borrow() {
            let borrow_semantic = semantic_snapshot(&heap)?;
            let pre_integration_allocated = heap.allocated_words()?;
            let borrowed_word = heap.first_direct_root()?;
            let object = resolve_direct_in_blocks(&heap.pool.words, borrowed_word)?;
            let (object_words, _) = object_extent(&heap.pool.words[object.block], object)?;
            let address = address_u64(
                heap.pool.words[object.block][object.start..]
                    .as_ptr()
                    .addr(),
            )?;
            total_work.add(WorkCounter::StructuralBorrowsOpened, 1)?;
            total_work.add(WorkCounter::BorrowValidations, 1)?;
            total_work.add(WorkCounter::FreezeScopes, 1)?;
            total_work.add(WorkCounter::CollectionRequestsDeferred, 1)?;
            let call = {
                let object_end = checked_usize_add(object.start, object_words)?;
                let borrowed = &heap.pool.words[object.block][object.start..object_end];
                let token = MovingFreezeToken {
                    owner_generation: heap.generation,
                    borrowed_address: address,
                };
                let before_digest = extent_digest(borrowed);
                let call = CallFragmentOwner::new(cycle, &mut total_work)?;
                if extent_digest(borrowed) != before_digest
                    || address_u64(borrowed.as_ptr().addr())? != token.borrowed_address
                {
                    return Err(MajorPacketError::Work(WorkRejection::BorrowAddressChanged));
                }
                total_work.add(WorkCounter::BorrowValidations, 1)?;
                let transient_metadata = [
                    memory_usize(
                        size_of::<MovingFreezeToken>(),
                        MemoryField::TransientMetadata,
                    )?,
                    memory_usize(
                        size_of::<&[ObjectStorageWord]>(),
                        MemoryField::TransientMetadata,
                    )?,
                    memory_usize(
                        size_of::<CallFragmentOwner>(),
                        MemoryField::TransientMetadata,
                    )?,
                ]
                .into_iter()
                .try_fold(0_u64, |sum, value| {
                    checked_add(sum, value, MemoryField::TransientMetadata)
                })?;
                let call_peak = moving_transient_memory(
                    &heap,
                    borrow_semantic,
                    None,
                    None,
                    checked_mul(
                        memory_usize(call.words.len(), MemoryField::TransientPayload)?,
                        WORD_BYTES,
                        MemoryField::TransientPayload,
                    )?,
                    transient_metadata,
                )?;
                keep_larger_peak(&mut peak, call_peak);
                call
            };
            total_work.add(WorkCounter::ThawEvents, 1)?;
            let call_payload_bytes = checked_mul(
                memory_usize(call.words.len(), MemoryField::TransientPayload)?,
                WORD_BYTES,
                MemoryField::TransientPayload,
            )?;
            heap.install_call_result(&call, &mut total_work)?;
            if heap.allocated_words()?
                != checked_usize_add(pre_integration_allocated, call.words.len())?
            {
                return Err(MajorPacketError::Work(
                    WorkRejection::CollectionConservation,
                ));
            }
            total_work.add(WorkCounter::CallResultsIntegrated, 1)?;
            let integration_semantic = semantic_snapshot(&heap)?;
            let integration_peak = moving_transient_memory(
                &heap,
                integration_semantic,
                None,
                None,
                call_payload_bytes,
                memory_usize(
                    size_of::<CallFragmentOwner>(),
                    MemoryField::TransientMetadata,
                )?,
            )?;
            if !integration_peak.conserves()
                || integration_peak.transient_payload_bytes != call_payload_bytes
                || integration_peak.process_duplicate_live_bytes != 0
            {
                return Err(MajorPacketError::Work(
                    WorkRejection::CollectionConservation,
                ));
            }
            call_overlap_cycles = checked_usize_add(call_overlap_cycles, 1)?;
            keep_larger_peak(&mut peak, integration_peak);
            Some(address)
        } else {
            None
        };

        let before = semantic_snapshot(&heap)?;
        let source_root_capacity = heap.roots.capacity();
        let source_root_pointer = heap.roots.as_ptr();
        let result = collect_moving_major(&mut heap)?;
        if source_root_capacity != 0 && source_root_pointer == result.roots.as_ptr() {
            return Err(MajorPacketError::Work(
                WorkRejection::CollectionConservation,
            ));
        }
        let queue_metadata = collection_queue_metadata_bytes(result.queue_capacity)?;
        let collection_peak = moving_transient_memory(
            &heap,
            before,
            Some(&result.pool),
            Some(result.roots.capacity()),
            0,
            queue_metadata,
        )?;
        let expected_root_bytes = checked_mul(
            memory_usize(
                checked_usize_add(source_root_capacity, result.roots.capacity())?,
                MemoryField::RootPayload,
            )?,
            memory_usize(size_of::<ExecutionWord>(), MemoryField::RootPayload)?,
            MemoryField::RootPayload,
        )?;
        if !collection_peak.conserves() || collection_peak.root_payload_bytes != expected_root_bytes
        {
            return Err(MajorPacketError::Work(
                WorkRejection::CollectionConservation,
            ));
        }
        keep_larger_peak(&mut peak, collection_peak);
        let sample = pause_sample(result.work)?;
        total_work.merge(result.work)?;
        locality_trace_digest = mix(locality_trace_digest, result.locality_digest);
        heap.pool = result.pool;
        heap.roots = result.roots;
        heap.generation = heap
            .generation
            .checked_add(1)
            .ok_or(MajorPacketError::Work(
                WorkRejection::CollectionConservation,
            ))?;
        if let Some(old_address) = borrowed_address {
            let new_root = heap.first_direct_root()?;
            let DecodedExecutionWord::Direct(new_reference) =
                word_proof().classify_raw(new_root.raw())?
            else {
                return Err(MajorPacketError::Work(WorkRejection::BorrowSourceMissing));
            };
            if new_reference.address() == old_address {
                return Err(MajorPacketError::Work(WorkRejection::BorrowAddressChanged));
            }
            total_work.add(WorkCounter::BorrowValidations, 1)?;
        }
        let after = semantic_snapshot(&heap)?;
        if before.digest != after.digest
            || before.process_objects != after.process_objects
            || before.process_words != after.process_words
        {
            return Err(MajorPacketError::Work(WorkRejection::GraphChanged));
        }
        if before.alias_edges != after.alias_edges {
            return Err(MajorPacketError::Work(WorkRejection::SharingChanged));
        }
        let live_words = checked_usize_add(result.live_old_words, result.live_young_words)?;
        let semantic_words = usize::try_from(before.process_words)
            .map_err(|_| MajorPacketError::CounterOverflow(WorkCounter::WordsVisited))?;
        if live_words != semantic_words {
            return Err(MajorPacketError::Work(
                WorkRejection::CollectionConservation,
            ));
        }
        let post_cycle = moving_stable_memory(&heap, after)?;
        keep_larger_peak(&mut peak, post_cycle);
        last_before = before;
        last_after = after;
        cycle_work.push(sample);
    }

    let expected_call_overlap_cycles = if scenario.has_heap_borrow() {
        FULL_CYCLES
    } else {
        0
    };
    if call_overlap_cycles != expected_call_overlap_cycles {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }

    heap.pool.shrink_side_metadata();
    let post_shrink = moving_stable_memory(&heap, last_after)?;
    let packet = MajorScenarioPacket {
        candidate: MajorCandidate::MovingHybridFreeze,
        scenario,
        cycles: FULL_CYCLES_U64,
        work: total_work.into(),
        memory: MajorMemory {
            execution_word_bytes: WORD_BYTES,
            block_words: BLOCK_WORDS_U64,
            block_bytes: BLOCK_BYTES,
            initial,
            simultaneous_peak: peak,
            post_shrink,
            allocator_header_bytes_available: false,
            rss_available: false,
            cache_or_tlb_cost_available: false,
        },
        semantic_before: last_before,
        semantic_after: last_after,
        cycle_work,
        locality_trace_digest,
    };
    if !packet.conserves() {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    Ok(packet)
}

fn run_nonmoving_scenario(
    scenario: MajorScenario,
    spec: &ScenarioSpec,
) -> Result<MajorScenarioPacket, MajorPacketError> {
    let mut total_work = WorkBank::default();
    let mut heap = NonmovingHeap::build(spec, &mut total_work)?;
    let initial_semantic = semantic_snapshot(&heap)?;
    let initial = nonmoving_stable_memory(&heap, initial_semantic, 0)?;
    let mut peak = initial;
    let mut last_before = initial_semantic;
    let mut last_after = initial_semantic;
    let mut cycle_work = Vec::with_capacity(FULL_CYCLES);
    let mut locality_trace_digest = 0x6e6f_6e6d_6f76_0001_u64;

    for cycle in 0..FULL_CYCLES {
        if cycle > 0 {
            heap.promote_all_to_old();
            if matches!(
                scenario,
                MajorScenario::FragmentBearing | MajorScenario::TransientPeak
            ) {
                heap.install_cycle_link(cycle, &mut total_work)?;
            }
        }

        if scenario.has_heap_borrow() {
            heap.reserve_and_install_call_result(cycle, &mut total_work)?;
        }
        let before = semantic_snapshot(&heap)?;
        let (mut result, borrow_metadata) = if scenario.has_heap_borrow() {
            let borrowed_word = heap.first_direct_root()?;
            let object = resolve_direct_in_blocks(&heap.pool.words, borrowed_word)?;
            let (object_words, _) = object_extent(&heap.pool.words[object.block], object)?;
            let address = address_u64(
                heap.pool.words[object.block][object.start..]
                    .as_ptr()
                    .addr(),
            )?;
            total_work.add(WorkCounter::StructuralBorrowsOpened, 1)?;
            total_work.add(WorkCounter::BorrowValidations, 1)?;
            total_work.add(WorkCounter::AddressStabilityChecks, 1)?;
            let object_end = checked_usize_add(object.start, object_words)?;
            let borrowed = &heap.pool.words[object.block][object.start..object_end];
            let token = StableBorrowToken {
                owner_generation: heap.generation,
                borrowed_address: address,
            };
            let before_digest = extent_digest(borrowed);
            let result = collect_nonmoving_major_parts(
                &heap.pool.words,
                &mut heap.pool.metadata,
                &heap.roots,
            )?;
            if address_u64(borrowed.as_ptr().addr())? != token.borrowed_address
                || extent_digest(borrowed) != before_digest
            {
                total_work.add(WorkCounter::AddressStabilityFailures, 1)?;
                return Err(MajorPacketError::Work(WorkRejection::BorrowAddressChanged));
            }
            total_work.add(WorkCounter::BorrowValidations, 1)?;
            total_work.add(WorkCounter::StableBorrowsSurvived, 1)?;
            let borrow_metadata = [
                memory_usize(
                    size_of::<StableBorrowToken>(),
                    MemoryField::TransientMetadata,
                )?,
                memory_usize(
                    size_of::<&[ObjectStorageWord]>(),
                    MemoryField::TransientMetadata,
                )?,
            ]
            .into_iter()
            .try_fold(0_u64, |sum, value| {
                checked_add(sum, value, MemoryField::TransientMetadata)
            })?;
            (result, borrow_metadata)
        } else {
            (
                collect_nonmoving_major_parts(
                    &heap.pool.words,
                    &mut heap.pool.metadata,
                    &heap.roots,
                )?,
                0,
            )
        };
        let collection_metadata = [
            borrow_metadata,
            collection_queue_metadata_bytes(result.queue_capacity)?,
            empty_page_metadata_bytes(result.empty_pages.capacity())?,
        ]
        .into_iter()
        .try_fold(0_u64, |sum, value| {
            checked_add(sum, value, MemoryField::TransientMetadata)
        })?;
        let collection_peak = nonmoving_stable_memory(&heap, before, collection_metadata)?;
        keep_larger_peak(&mut peak, collection_peak);
        release_nonmoving_empty_pages(&mut heap, &result.empty_pages, &mut result.work)?;
        let sample = pause_sample(result.work)?;
        total_work.merge(result.work)?;
        locality_trace_digest = mix(locality_trace_digest, result.locality_digest);
        heap.generation = heap
            .generation
            .checked_add(1)
            .ok_or(MajorPacketError::Work(
                WorkRejection::CollectionConservation,
            ))?;
        let after = semantic_snapshot(&heap)?;
        if before.digest != after.digest
            || before.process_objects != after.process_objects
            || before.process_words != after.process_words
        {
            return Err(MajorPacketError::Work(WorkRejection::GraphChanged));
        }
        if before.alias_edges != after.alias_edges {
            return Err(MajorPacketError::Work(WorkRejection::SharingChanged));
        }
        let post_cycle = nonmoving_stable_memory(&heap, after, 0)?;
        keep_larger_peak(&mut peak, post_cycle);
        last_before = before;
        last_after = after;
        cycle_work.push(sample);
    }

    heap.pool.shrink_side_metadata();
    let post_shrink = nonmoving_stable_memory(&heap, last_after, 0)?;
    let packet = MajorScenarioPacket {
        candidate: MajorCandidate::NonmovingHybridBorrow,
        scenario,
        cycles: FULL_CYCLES_U64,
        work: total_work.into(),
        memory: MajorMemory {
            execution_word_bytes: WORD_BYTES,
            block_words: BLOCK_WORDS_U64,
            block_bytes: BLOCK_BYTES,
            initial,
            simultaneous_peak: peak,
            post_shrink,
            allocator_header_bytes_available: false,
            rss_available: false,
            cache_or_tlb_cost_available: false,
        },
        semantic_before: last_before,
        semantic_after: last_after,
        cycle_work,
        locality_trace_digest,
    };
    if !packet.conserves() {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    Ok(packet)
}

fn quantile_value(
    samples: &[PauseWorkSample],
    percentile: usize,
    field: fn(PauseWorkSample) -> u64,
) -> Result<u64, MajorPacketError> {
    if samples.is_empty() || percentile == 0 || percentile > 100 {
        return Err(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ));
    }
    let mut values = samples.iter().copied().map(field).collect::<Vec<_>>();
    values.sort_unstable();
    let scaled = values
        .len()
        .checked_mul(percentile)
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    let rank = scaled.checked_add(99).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))? / 100;
    let index = rank.checked_sub(1).ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))?;
    values.get(index).copied().ok_or(MajorPacketError::Work(
        WorkRejection::CollectionConservation,
    ))
}

fn quantile_sample(
    samples: &[PauseWorkSample],
    percentile: usize,
) -> Result<PauseWorkSample, MajorPacketError> {
    Ok(PauseWorkSample {
        roots_scanned: quantile_value(samples, percentile, |sample| sample.roots_scanned)?,
        objects_visited: quantile_value(samples, percentile, |sample| sample.objects_visited)?,
        words_visited: quantile_value(samples, percentile, |sample| sample.words_visited)?,
        words_copied: quantile_value(samples, percentile, |sample| sample.words_copied)?,
        reference_rewrites: quantile_value(samples, percentile, |sample| {
            sample.reference_rewrites
        })?,
        owner_probes: quantile_value(samples, percentile, |sample| sample.owner_probes)?,
        blocks_touched: quantile_value(samples, percentile, |sample| sample.blocks_touched)?,
        block_transitions: quantile_value(samples, percentile, |sample| sample.block_transitions)?,
        sequential_word_runs: quantile_value(samples, percentile, |sample| {
            sample.sequential_word_runs
        })?,
    })
}

fn pause_envelope(samples: &[PauseWorkSample]) -> Result<PauseWorkEnvelope, MajorPacketError> {
    Ok(PauseWorkEnvelope {
        samples: u64::try_from(samples.len())
            .map_err(|_| MajorPacketError::CounterOverflow(WorkCounter::FullCollections))?,
        p50: quantile_sample(samples, 50)?,
        p95: quantile_sample(samples, 95)?,
        p99: quantile_sample(samples, 99)?,
        max: quantile_sample(samples, 100)?,
    })
}

fn density_row(
    row: &MajorScenarioPacket,
    population: u64,
) -> Result<DensityEnvelopeRow, MajorPacketError> {
    Ok(DensityEnvelopeRow {
        candidate: row.candidate,
        scenario: row.scenario,
        population,
        derivation: "checked_concrete_storage_envelope",
        initial_bytes: checked_mul(
            row.memory.initial.total_retained_bytes,
            population,
            MemoryField::DensityInitial,
        )?,
        simultaneous_peak_bytes: checked_mul(
            row.memory.simultaneous_peak.total_retained_bytes,
            population,
            MemoryField::DensityPeak,
        )?,
        post_shrink_bytes: checked_mul(
            row.memory.post_shrink.total_retained_bytes,
            population,
            MemoryField::DensityPostShrink,
        )?,
        allocator_header_bytes_available: false,
        measured_rss: false,
    })
}

/// Build the deterministic major/full-collection and checked density packet.
///
/// # Errors
///
/// Returns a typed encoding, counter, memory, or work rejection. No partial
/// packet is returned after an overflow or conservation failure.
pub fn major_density_packet() -> Result<MajorDensityPacket, MajorPacketError> {
    let row_capacity = MajorCandidate::ALL
        .len()
        .checked_mul(MajorScenario::ALL.len())
        .ok_or(MajorPacketError::Work(
            WorkRejection::CollectionConservation,
        ))?;
    let mut rows = Vec::with_capacity(row_capacity);
    for scenario in MajorScenario::ALL {
        let spec = scenario_spec(scenario)?;
        let moving = run_moving_scenario(scenario, &spec)?;
        let nonmoving = run_nonmoving_scenario(scenario, &spec)?;
        if moving.work.application_objects_allocated != nonmoving.work.application_objects_allocated
            || moving.work.application_words_allocated != nonmoving.work.application_words_allocated
        {
            return Err(MajorPacketError::Work(
                WorkRejection::AllocationDemandChanged,
            ));
        }
        if moving.semantic_after != nonmoving.semantic_after {
            return Err(MajorPacketError::Work(WorkRejection::GraphChanged));
        }
        rows.push(moving);
        rows.push(nonmoving);
    }

    let density_capacity =
        rows.len()
            .checked_mul(DENSITY_POPULATIONS.len())
            .ok_or(MajorPacketError::Work(
                WorkRejection::DensityEnvelopeMismatch,
            ))?;
    let mut density = Vec::with_capacity(density_capacity);
    for row in &rows {
        for population in DENSITY_POPULATIONS {
            density.push(density_row(row, population)?);
        }
    }
    let moving_samples = rows
        .iter()
        .filter(|row| row.candidate == MajorCandidate::MovingHybridFreeze)
        .flat_map(|row| row.cycle_work.iter().copied())
        .collect::<Vec<_>>();
    let nonmoving_samples = rows
        .iter()
        .filter(|row| row.candidate == MajorCandidate::NonmovingHybridBorrow)
        .flat_map(|row| row.cycle_work.iter().copied())
        .collect::<Vec<_>>();
    let packet = MajorDensityPacket {
        schema: SCHEMA,
        rows,
        density,
        moving_pause_work: pause_envelope(&moving_samples)?,
        nonmoving_pause_work: pause_envelope(&nonmoving_samples)?,
        actual_allocator_and_rss_follow_on: true,
        timed_pause_tail_follow_on: true,
    };
    if !packet.conserves() {
        return Err(MajorPacketError::Work(
            WorkRejection::DensityEnvelopeMismatch,
        ));
    }
    Ok(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn major_density_packet_is_exact_and_conserved() {
        let packet = major_density_packet().expect("major density packet");
        assert!(packet.conserves());
        assert_eq!(packet.rows.len(), 12);
        assert_eq!(packet.density.len(), 24);
        assert_eq!(packet.moving_pause_work.samples, 18);
        assert_eq!(packet.nonmoving_pause_work.samples, 18);
    }

    #[test]
    fn stress_rows_cover_major_selection_dependencies() {
        let packet = major_density_packet().expect("major density packet");
        for candidate in MajorCandidate::ALL {
            let row = packet
                .rows
                .iter()
                .find(|row| {
                    row.candidate == candidate && row.scenario == MajorScenario::TransientPeak
                })
                .expect("transient peak row");
            assert!(row.work.old_words_reclaimed > 0);
            assert!(row.work.young_words_reclaimed > 0);
            assert!(row.semantic_after.alias_edges > 0);
            assert!(row.semantic_after.fragment_edges > 0);
            assert!(
                row.memory.simultaneous_peak.total_retained_bytes
                    > row.memory.post_shrink.total_retained_bytes
            );
        }
        let moving = packet
            .rows
            .iter()
            .find(|row| {
                row.candidate == MajorCandidate::MovingHybridFreeze
                    && row.scenario == MajorScenario::TransientPeak
            })
            .unwrap();
        assert!(moving.work.roots_rewritten > 0);
        assert!(moving.work.interior_references_rewritten > 0);
        assert_eq!(moving.work.freeze_scopes, FULL_CYCLES_U64);
        assert_eq!(moving.work.collection_requests_deferred, FULL_CYCLES_U64);
        assert_eq!(moving.memory.simultaneous_peak.root_payload_bytes, 64);
        assert_eq!(moving.memory.simultaneous_peak.side_metadata_bytes, 320);
        assert_eq!(
            moving.memory.simultaneous_peak.transient_metadata_bytes,
            536
        );
        assert_eq!(moving.memory.simultaneous_peak.total_retained_bytes, 2_968);
        let nonmoving = packet
            .rows
            .iter()
            .find(|row| {
                row.candidate == MajorCandidate::NonmovingHybridBorrow
                    && row.scenario == MajorScenario::TransientPeak
            })
            .unwrap();
        assert_eq!(nonmoving.work.roots_rewritten, 0);
        assert_eq!(nonmoving.work.stable_borrows_survived, FULL_CYCLES_U64);
        assert_eq!(nonmoving.work.address_stability_failures, 0);
        assert_eq!(nonmoving.memory.simultaneous_peak.root_payload_bytes, 32);
        assert_eq!(
            nonmoving.memory.simultaneous_peak.total_retained_bytes,
            1_672
        );
        let moving_density = packet
            .density
            .iter()
            .find(|row| {
                row.candidate == MajorCandidate::MovingHybridFreeze
                    && row.scenario == MajorScenario::TransientPeak
                    && row.population == 100_000
            })
            .unwrap();
        assert_eq!(moving_density.simultaneous_peak_bytes, 296_800_000);
        let nonmoving_density = packet
            .density
            .iter()
            .find(|row| {
                row.candidate == MajorCandidate::NonmovingHybridBorrow
                    && row.scenario == MajorScenario::TransientPeak
                    && row.population == 100_000
            })
            .unwrap();
        assert_eq!(nonmoving_density.simultaneous_peak_bytes, 167_200_000);
    }

    #[test]
    fn counter_and_density_overflow_are_typed() {
        let mut work = WorkBank::default();
        work.0[WorkCounter::WordsCopied.index()] = u64::MAX;
        assert_eq!(
            work.add(WorkCounter::WordsCopied, 1),
            Err(MajorPacketError::CounterOverflow(WorkCounter::WordsCopied))
        );
        let row = MajorScenarioPacket {
            candidate: MajorCandidate::MovingHybridFreeze,
            scenario: MajorScenario::Empty,
            cycles: FULL_CYCLES_U64,
            work: MajorWork::default(),
            memory: MajorMemory {
                initial: MemoryPoint {
                    total_retained_bytes: u64::MAX,
                    ..MemoryPoint::default()
                },
                ..MajorMemory::default()
            },
            semantic_before: SemanticSnapshot::default(),
            semantic_after: SemanticSnapshot::default(),
            cycle_work: Vec::new(),
            locality_trace_digest: 0,
        };
        assert_eq!(
            density_row(&row, 2),
            Err(MajorPacketError::MemoryOverflow(
                MemoryField::DensityInitial
            ))
        );
    }
}
