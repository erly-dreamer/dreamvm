//! Shadow-only execution-word address tournament.
//!
//! This module deliberately does not reuse or alter [`crate::Term`]. It builds
//! one immutable logical graph in three flat storage sets and compares only
//! the address encoding used to reach those words. A second packet relocates
//! process storage, retires one exact literal generation, and detaches then
//! reattaches the fragment through private generation-bound authority. The
//! graph's directed edges follow the runtime-authority protocol.

#![allow(missing_docs)]

use core::marker::PhantomData;
use core::mem::{size_of, size_of_val};

const TAG_MASK: u64 = 0b111;
const TAG_BOXED: u64 = 0b000;
const TAG_CONS: u64 = 0b001;
const TAG_SMALL: u64 = 0b010;
const NIL_WORD: u64 = 0b110;

const OFFSET_FLAG: u64 = 1 << 63;
const SPACE_SHIFT: u32 = 61;
const SPACE_MASK: u64 = 0b11 << SPACE_SHIFT;
const OFFSET_INDEX_MASK: u64 = ((1_u64 << SPACE_SHIFT) - 1) & !TAG_MASK;
const MAX_OFFSET_WORDS: u64 = 1 << (SPACE_SHIFT - 3);

const TUPLE_HEADER_TAG: u64 = 0x2f;
const TUPLE_HEADER_MASK: u64 = 0xff;
const TUPLE_ARITY_SHIFT: u32 = 8;

const PROCESS_LIST_LEN: usize = 256;
const LITERAL_TUPLE_ARITY: usize = 8;
const FRAGMENT_LIST_LEN: usize = 64;
const PROCESS_ROOT_ARITY: usize = 3;
const FRAGMENT_ROOT_ARITY: usize = 2;

const PROCESS_ROOT_WORDS: usize = 1 + PROCESS_ROOT_ARITY;
const LITERAL_WORDS: usize = 1 + LITERAL_TUPLE_ARITY;
const FRAGMENT_ROOT_WORDS: usize = 1 + FRAGMENT_ROOT_ARITY;
const PROCESS_WORDS: usize = PROCESS_ROOT_WORDS + PROCESS_LIST_LEN * 2;
const FRAGMENT_WORDS: usize = FRAGMENT_ROOT_WORDS + FRAGMENT_LIST_LEN * 2;
const TOTAL_STORAGE_WORDS: usize = PROCESS_WORDS + LITERAL_WORDS + FRAGMENT_WORDS;

// The lifecycle packet reserves exactly enough process storage to evacuate its
// one literal before retiring that generation. This is experiment accounting,
// not a proposed production process-heap reserve.
const LIFECYCLE_PROCESS_WORDS: usize = PROCESS_WORDS + LITERAL_WORDS;
const PROCESS_LOCAL_REFERENCE_WORDS: u64 = PROCESS_LIST_LEN as u64;
const PROCESS_EXTERNAL_REFERENCE_WORDS: u64 = 2;
const PROCESS_REFERENCE_WORDS: u64 =
    PROCESS_LOCAL_REFERENCE_WORDS + PROCESS_EXTERNAL_REFERENCE_WORDS;

const PROCESS_OBJECTS: u64 = 1 + PROCESS_LIST_LEN as u64;
const LITERAL_OBJECTS: u64 = 1;
const FRAGMENT_OBJECTS: u64 = 1 + FRAGMENT_LIST_LEN as u64;
const TOTAL_OBJECTS: u64 = PROCESS_OBJECTS + LITERAL_OBJECTS + FRAGMENT_OBJECTS;
#[cfg(test)]
const TOTAL_CONS: u64 = (PROCESS_LIST_LEN + FRAGMENT_LIST_LEN) as u64;
const TOTAL_TUPLES: u64 = 3;
const TOTAL_SMALLS: u64 = (PROCESS_LIST_LEN + LITERAL_TUPLE_ARITY + FRAGMENT_LIST_LEN + 1) as u64;
#[cfg(test)]
const TOTAL_CLASSIFICATIONS: u64 = TOTAL_OBJECTS + TOTAL_SMALLS + 2;

const PROCESS_VALUE_BASE: i64 = 0;
const LITERAL_VALUE_BASE: i64 = 1_000;
const FRAGMENT_VALUE_BASE: i64 = 2_000;
const FRAGMENT_SCALAR: i64 = 3_000;

const fn arithmetic_sum(base: i64, len: usize) -> i64 {
    let last = base + len as i64 - 1;
    (base + last) * len as i64 / 2
}

const EXPECTED_CHECKSUM: i64 = arithmetic_sum(PROCESS_VALUE_BASE, PROCESS_LIST_LEN)
    + arithmetic_sum(LITERAL_VALUE_BASE, LITERAL_TUPLE_ARITY)
    + arithmetic_sum(FRAGMENT_VALUE_BASE, FRAGMENT_LIST_LEN)
    + FRAGMENT_SCALAR;
const EXPECTED_FRAGMENT_CHECKSUM: i64 =
    arithmetic_sum(FRAGMENT_VALUE_BASE, FRAGMENT_LIST_LEN) + FRAGMENT_SCALAR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressCandidate {
    TaggedPointer,
    RelativeOffset,
    Hybrid,
}

impl AddressCandidate {
    pub const ALL: [Self; 3] = [Self::TaggedPointer, Self::RelativeOffset, Self::Hybrid];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TaggedPointer => "tagged_pointer",
            Self::RelativeOffset => "relative_offset",
            Self::Hybrid => "hybrid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Space {
    Process = 0,
    Literal = 1,
    Fragment = 2,
}

impl Space {
    #[cfg(test)]
    const ALL: [Self; 3] = [Self::Process, Self::Literal, Self::Fragment];

    const fn index(self) -> usize {
        self as usize
    }

    fn from_bits(bits: u64) -> Self {
        match bits {
            0 => Self::Process,
            1 => Self::Literal,
            2 => Self::Fragment,
            _ => panic!("relative execution word names an unknown storage space"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalWork {
    pub process_cons_cells: u64,
    pub literal_tuple_slots: u64,
    pub fragment_cons_cells: u64,
    pub tuple_objects: u64,
    pub small_values: u64,
}

impl LogicalWork {
    const COMMON: Self = Self {
        process_cons_cells: PROCESS_LIST_LEN as u64,
        literal_tuple_slots: LITERAL_TUPLE_ARITY as u64,
        fragment_cons_cells: FRAGMENT_LIST_LEN as u64,
        tuple_objects: TOTAL_TUPLES,
        small_values: TOTAL_SMALLS,
    };
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AddressWork {
    pub term_classifications: u64,
    pub object_resolutions: u64,
    pub pointer_resolutions: u64,
    pub relative_resolutions: u64,
    pub pointer_unclassified_resolutions: u64,
    pub pointer_space_resolutions: [u64; 3],
    pub relative_space_resolutions: [u64; 3],
    pub base_selections: u64,
    pub bounds_validations: u64,
    pub word_loads: u64,
    pub pointer_word_loads: u64,
    pub relative_word_loads: u64,
    pub cons_projections: u64,
    pub tuple_projections: u64,
    pub small_decodes: u64,
}

impl AddressWork {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.object_resolutions == self.pointer_resolutions + self.relative_resolutions
            && self.pointer_resolutions
                == self.pointer_unclassified_resolutions
                    + self.pointer_space_resolutions.iter().sum::<u64>()
            && self.relative_resolutions == self.relative_space_resolutions.iter().sum::<u64>()
            && self.relative_resolutions == self.base_selections
            && self.word_loads == self.pointer_word_loads + self.relative_word_loads
            && self.bounds_validations == self.relative_resolutions + self.relative_word_loads
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressBuildWork {
    pub storage_payload_words: u64,
    pub heap_reference_words: u64,
    pub pointer_reference_words: u64,
    pub relative_reference_words: u64,
    pub pointer_space_references: [u64; 3],
    pub relative_space_references: [u64; 3],
}

impl AddressBuildWork {
    fn for_candidate(candidate: AddressCandidate) -> Self {
        let objects = [PROCESS_OBJECTS, LITERAL_OBJECTS, FRAGMENT_OBJECTS];
        let (pointer_space_references, relative_space_references) = match candidate {
            AddressCandidate::TaggedPointer => (objects, [0; 3]),
            AddressCandidate::RelativeOffset => ([0; 3], objects),
            AddressCandidate::Hybrid => (
                [PROCESS_OBJECTS, 0, 0],
                [0, LITERAL_OBJECTS, FRAGMENT_OBJECTS],
            ),
        };
        let pointer_reference_words = pointer_space_references.iter().sum();
        let relative_reference_words = relative_space_references.iter().sum();
        Self {
            storage_payload_words: TOTAL_STORAGE_WORDS as u64,
            heap_reference_words: TOTAL_OBJECTS,
            pointer_reference_words,
            relative_reference_words,
            pointer_space_references,
            relative_space_references,
        }
    }

    #[must_use]
    pub fn conserves(&self) -> bool {
        self.heap_reference_words == self.pointer_reference_words + self.relative_reference_words
            && self.pointer_reference_words == self.pointer_space_references.iter().sum::<u64>()
            && self.relative_reference_words == self.relative_space_references.iter().sum::<u64>()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldResult {
    pub checksum: i64,
    pub ordered_digest: u64,
    pub small_values: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateFootprint {
    pub execution_word_bytes: usize,
    pub graph_owner_inline_bytes: usize,
    pub active_context_bytes: usize,
    pub process_storage_bytes: usize,
    pub literal_storage_bytes: usize,
    pub fragment_storage_bytes: usize,
    pub storage_payload_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentRepresentationFootprint {
    pub execution_word_bytes: usize,
    pub cons_payload_bytes: usize,
    pub boxed_payload_bytes: usize,
    pub tuple_element_store_bytes: usize,
    pub tuple_inline_slots: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressPacket {
    pub candidate: AddressCandidate,
    pub logical_work: LogicalWork,
    pub build_work: AddressBuildWork,
    pub access_work: AddressWork,
    pub result: FoldResult,
    pub footprint: CandidateFootprint,
}

impl AddressPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.build_work.conserves()
            && self.access_work.conserves()
            && self.result.checksum == EXPECTED_CHECKSUM
            && self.result.small_values == self.logical_work.small_values
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LifecycleWork {
    pub full_graph_folds: u64,
    pub detached_fragment_folds: u64,
    pub process_relocations: u64,
    pub process_live_words_copied: u64,
    pub process_words_scanned: u64,
    pub relocation_references_scanned: u64,
    pub relocation_references_rewritten: u64,
    pub relocation_references_preserved: u64,
    pub relocation_pointer_range_checks: u64,
    pub root_slots_scanned: u64,
    pub root_slots_rewritten: u64,
    pub root_slots_preserved: u64,
    pub root_pointer_range_checks: u64,
    pub literal_generation_retirements: u64,
    pub literal_words_scanned: u64,
    pub literal_words_evacuated: u64,
    pub literal_reference_slots_rewritten: u64,
    pub literal_pointer_range_checks: u64,
    pub literal_relative_decodes: u64,
    pub fragment_detaches: u64,
    pub fragment_reattaches: u64,
    pub fragment_words_copied: u64,
    pub process_generation_validations: u64,
    pub literal_generation_validations: u64,
    pub fragment_state_validations: u64,
    pub fragment_attachment_validations: u64,
    pub stale_owner_checks: u64,
    pub stale_owner_rejections: u64,
    pub stale_process_generation_rejections: u64,
    pub stale_literal_generation_rejections: u64,
    pub detached_fragment_rejections: u64,
    pub stale_fragment_attachment_rejections: u64,
}

impl LifecycleWork {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.relocation_references_scanned
            == self.relocation_references_rewritten + self.relocation_references_preserved
            && self.root_slots_scanned == self.root_slots_rewritten + self.root_slots_preserved
            && self.literal_words_scanned == self.literal_words_evacuated
            && self.stale_owner_checks == self.stale_owner_rejections
            && self.stale_owner_rejections
                == self.stale_process_generation_rejections
                    + self.stale_literal_generation_rejections
                    + self.detached_fragment_rejections
                    + self.stale_fragment_attachment_rejections
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleMemory {
    pub execution_word_bytes: usize,
    pub access_ticket_bytes: usize,
    pub detached_owner_inline_bytes: usize,
    pub initial_live_payload_bytes: usize,
    pub initial_retained_storage_bytes: usize,
    pub initial_process_reserve_bytes: usize,
    pub process_relocation_retired_peak_bytes: usize,
    pub literal_retirement_retired_peak_bytes: usize,
    pub detached_fragment_peak_bytes: usize,
    pub peak_retained_storage_bytes: usize,
    pub final_live_payload_bytes: usize,
    pub final_retained_storage_bytes: usize,
    pub final_process_reserve_bytes: usize,
    pub final_retired_storage_bytes: usize,
    pub final_detached_storage_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleValues {
    pub initial: FoldResult,
    pub after_process_relocation: FoldResult,
    pub after_literal_retirement: FoldResult,
    pub detached_fragment: FoldResult,
    pub after_fragment_reattach: FoldResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleOwnerRejection {
    ProcessGeneration,
    LiteralGeneration,
    FragmentDetached,
    FragmentAttachment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecyclePacket {
    pub candidate: AddressCandidate,
    pub work: LifecycleWork,
    pub memory: LifecycleMemory,
    pub values: LifecycleValues,
    pub stale_rejections: [StaleOwnerRejection; 4],
}

impl LifecyclePacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        let expected_reference_work = match self.candidate {
            AddressCandidate::TaggedPointer => (
                PROCESS_LOCAL_REFERENCE_WORDS,
                PROCESS_EXTERNAL_REFERENCE_WORDS,
                PROCESS_REFERENCE_WORDS,
                1,
                0,
            ),
            AddressCandidate::RelativeOffset => (0, PROCESS_REFERENCE_WORDS, 0, 0, 1),
            AddressCandidate::Hybrid => (
                PROCESS_LOCAL_REFERENCE_WORDS,
                PROCESS_EXTERNAL_REFERENCE_WORDS,
                PROCESS_LOCAL_REFERENCE_WORDS,
                0,
                1,
            ),
        };
        let expected_root_work = match self.candidate {
            AddressCandidate::TaggedPointer | AddressCandidate::Hybrid => (1, 0, 1),
            AddressCandidate::RelativeOffset => (0, 1, 0),
        };
        let expected_stale = [
            StaleOwnerRejection::ProcessGeneration,
            StaleOwnerRejection::LiteralGeneration,
            StaleOwnerRejection::FragmentDetached,
            StaleOwnerRejection::FragmentAttachment,
        ];
        self.work.conserves()
            && self.work.full_graph_folds == 4
            && self.work.detached_fragment_folds == 1
            && self.work.process_relocations == 1
            && self.work.process_live_words_copied == PROCESS_WORDS as u64
            && self.work.process_words_scanned == PROCESS_WORDS as u64
            && self.work.relocation_references_scanned == PROCESS_REFERENCE_WORDS
            && (
                self.work.relocation_references_rewritten,
                self.work.relocation_references_preserved,
                self.work.relocation_pointer_range_checks,
                self.work.literal_pointer_range_checks,
                self.work.literal_relative_decodes,
            ) == expected_reference_work
            && self.work.root_slots_scanned == 1
            && (
                self.work.root_slots_rewritten,
                self.work.root_slots_preserved,
                self.work.root_pointer_range_checks,
            ) == expected_root_work
            && self.work.literal_generation_retirements == 1
            && self.work.literal_words_scanned == LITERAL_WORDS as u64
            && self.work.literal_reference_slots_rewritten == 1
            && self.work.fragment_detaches == 1
            && self.work.fragment_reattaches == 1
            && self.work.fragment_words_copied == 0
            && self.work.process_generation_validations == 8
            && self.work.literal_generation_validations == 7
            && self.work.fragment_state_validations == 6
            && self.work.fragment_attachment_validations == 5
            && self.stale_rejections == expected_stale
            && self.values.initial == self.values.after_process_relocation
            && self.values.initial == self.values.after_literal_retirement
            && self.values.initial == self.values.after_fragment_reattach
            && self.values.initial.checksum == EXPECTED_CHECKSUM
            && self.values.initial.small_values == TOTAL_SMALLS
            && self.values.detached_fragment.checksum == EXPECTED_FRAGMENT_CHECKSUM
            && self.values.detached_fragment.small_values == FRAGMENT_LIST_LEN as u64 + 1
            && self.memory.execution_word_bytes == size_of::<u64>()
            && self.memory.access_ticket_bytes == size_of::<LifecycleAccess>()
            && self.memory.initial_live_payload_bytes == TOTAL_STORAGE_WORDS * size_of::<u64>()
            && self.memory.initial_retained_storage_bytes
                == (LIFECYCLE_PROCESS_WORDS + LITERAL_WORDS + FRAGMENT_WORDS) * size_of::<u64>()
            && self.memory.initial_process_reserve_bytes == LITERAL_WORDS * size_of::<u64>()
            && self.memory.process_relocation_retired_peak_bytes
                == LIFECYCLE_PROCESS_WORDS * size_of::<u64>()
            && self.memory.literal_retirement_retired_peak_bytes == LITERAL_WORDS * size_of::<u64>()
            && self.memory.detached_fragment_peak_bytes == FRAGMENT_WORDS * size_of::<u64>()
            && self.memory.peak_retained_storage_bytes
                == (2 * LIFECYCLE_PROCESS_WORDS + LITERAL_WORDS + FRAGMENT_WORDS) * size_of::<u64>()
            && self.memory.final_live_payload_bytes == TOTAL_STORAGE_WORDS * size_of::<u64>()
            && self.memory.final_retained_storage_bytes == TOTAL_STORAGE_WORDS * size_of::<u64>()
            && self.memory.final_retired_storage_bytes == 0
            && self.memory.final_detached_storage_bytes == 0
            && self.memory.final_process_reserve_bytes == 0
    }
}

#[must_use]
pub fn current_representation_footprint() -> CurrentRepresentationFootprint {
    CurrentRepresentationFootprint {
        execution_word_bytes: size_of::<crate::Term>(),
        cons_payload_bytes: size_of::<crate::tagged::ConsCell>(),
        boxed_payload_bytes: size_of::<crate::tagged::Boxed>(),
        tuple_element_store_bytes: size_of::<crate::tagged::TupleElems>(),
        tuple_inline_slots: 4,
    }
}

pub struct AddressTournament {
    pointer: Graph<PointerEncoding>,
    offset: Graph<OffsetEncoding>,
    hybrid: Graph<HybridEncoding>,
}

impl Default for AddressTournament {
    fn default() -> Self {
        Self::common_graph()
    }
}

impl AddressTournament {
    #[must_use]
    pub fn common_graph() -> Self {
        let tournament = Self {
            pointer: Graph::build(),
            offset: Graph::build(),
            hybrid: Graph::build(),
        };
        let pointer = tournament.tagged_pointer_fold();
        let offset = tournament.relative_offset_fold();
        let hybrid = tournament.hybrid_fold();
        assert_eq!(pointer, offset, "address candidates changed logical value");
        assert_eq!(pointer, hybrid, "address candidates changed logical value");
        assert_eq!(pointer.checksum, EXPECTED_CHECKSUM);
        assert_eq!(pointer.small_values, TOTAL_SMALLS);
        tournament
    }

    #[must_use]
    #[inline]
    pub fn tagged_pointer_fold(&self) -> FoldResult {
        let resolver = PointerResolver(PhantomData);
        fold_common_graph::<_, false>(&resolver, self.pointer.root, &mut AddressWork::default())
    }

    #[must_use]
    #[inline]
    pub fn relative_offset_fold(&self) -> FoldResult {
        let resolver = OffsetResolver::new(&self.offset.storage);
        fold_common_graph::<_, false>(&resolver, self.offset.root, &mut AddressWork::default())
    }

    #[must_use]
    #[inline]
    pub fn hybrid_fold(&self) -> FoldResult {
        let resolver = HybridResolver::new(&self.hybrid.storage);
        fold_common_graph::<_, false>(&resolver, self.hybrid.root, &mut AddressWork::default())
    }

    #[must_use]
    pub fn packet(&self, candidate: AddressCandidate) -> AddressPacket {
        let mut access_work = AddressWork::default();
        let result = match candidate {
            AddressCandidate::TaggedPointer => {
                let resolver = PointerResolver(PhantomData);
                fold_common_graph::<_, true>(&resolver, self.pointer.root, &mut access_work)
            }
            AddressCandidate::RelativeOffset => {
                let resolver = OffsetResolver::new(&self.offset.storage);
                fold_common_graph::<_, true>(&resolver, self.offset.root, &mut access_work)
            }
            AddressCandidate::Hybrid => {
                let resolver = HybridResolver::new(&self.hybrid.storage);
                fold_common_graph::<_, true>(&resolver, self.hybrid.root, &mut access_work)
            }
        };
        AddressPacket {
            candidate,
            logical_work: LogicalWork::COMMON,
            build_work: AddressBuildWork::for_candidate(candidate),
            access_work,
            result,
            footprint: self.footprint(candidate),
        }
    }

    #[must_use]
    pub fn footprint(&self, candidate: AddressCandidate) -> CandidateFootprint {
        let (graph_owner_inline_bytes, active_context_bytes) = match candidate {
            AddressCandidate::TaggedPointer => (
                size_of::<Graph<PointerEncoding>>(),
                size_of::<PointerResolver<'static>>(),
            ),
            AddressCandidate::RelativeOffset => (
                size_of::<Graph<OffsetEncoding>>(),
                size_of::<OffsetResolver<'static>>(),
            ),
            AddressCandidate::Hybrid => (
                size_of::<Graph<HybridEncoding>>(),
                size_of::<HybridResolver<'static>>(),
            ),
        };
        CandidateFootprint {
            execution_word_bytes: size_of::<u64>(),
            graph_owner_inline_bytes,
            active_context_bytes,
            process_storage_bytes: self.pointer.storage.process.len() * size_of::<u64>(),
            literal_storage_bytes: self.pointer.storage.literal.len() * size_of::<u64>(),
            fragment_storage_bytes: self.pointer.storage.fragment.len() * size_of::<u64>(),
            storage_payload_bytes: TOTAL_STORAGE_WORDS * size_of::<u64>(),
        }
    }
}

struct PointerEncoding;
struct OffsetEncoding;
struct HybridEncoding;

trait Encoding {
    fn reference(storage: &Storage, space: Space, index: usize, tag: u64) -> u64;
}

impl Encoding for PointerEncoding {
    fn reference(storage: &Storage, space: Space, index: usize, tag: u64) -> u64 {
        pointer_reference(storage, space, index, tag)
    }
}

impl Encoding for OffsetEncoding {
    fn reference(_storage: &Storage, space: Space, index: usize, tag: u64) -> u64 {
        relative_reference(space, index, tag)
    }
}

impl Encoding for HybridEncoding {
    fn reference(storage: &Storage, space: Space, index: usize, tag: u64) -> u64 {
        match space {
            Space::Process => pointer_reference(storage, space, index, tag),
            Space::Literal | Space::Fragment => relative_reference(space, index, tag),
        }
    }
}

struct Graph<E> {
    storage: Storage,
    root: u64,
    marker: PhantomData<E>,
}

impl<E: Encoding> Graph<E> {
    fn build() -> Self {
        let mut graph = Self {
            storage: Storage::zeroed(),
            root: 0,
            marker: PhantomData,
        };

        let process_list =
            E::reference(&graph.storage, Space::Process, PROCESS_ROOT_WORDS, TAG_CONS);
        let literal_tuple = E::reference(&graph.storage, Space::Literal, 0, TAG_BOXED);
        let fragment_tuple = E::reference(&graph.storage, Space::Fragment, 0, TAG_BOXED);
        graph.storage.process[0] = tuple_header(PROCESS_ROOT_ARITY);
        graph.storage.process[1] = process_list;
        graph.storage.process[2] = literal_tuple;
        graph.storage.process[3] = fragment_tuple;

        for index in 0..PROCESS_LIST_LEN {
            let cell = PROCESS_ROOT_WORDS + index * 2;
            graph.storage.process[cell] = small_word(PROCESS_VALUE_BASE + index as i64);
            graph.storage.process[cell + 1] = if index + 1 == PROCESS_LIST_LEN {
                NIL_WORD
            } else {
                E::reference(&graph.storage, Space::Process, cell + 2, TAG_CONS)
            };
        }

        graph.storage.literal[0] = tuple_header(LITERAL_TUPLE_ARITY);
        for index in 0..LITERAL_TUPLE_ARITY {
            graph.storage.literal[index + 1] = small_word(LITERAL_VALUE_BASE + index as i64);
        }

        let fragment_list = E::reference(
            &graph.storage,
            Space::Fragment,
            FRAGMENT_ROOT_WORDS,
            TAG_CONS,
        );
        graph.storage.fragment[0] = tuple_header(FRAGMENT_ROOT_ARITY);
        graph.storage.fragment[1] = fragment_list;
        graph.storage.fragment[2] = small_word(FRAGMENT_SCALAR);
        for index in 0..FRAGMENT_LIST_LEN {
            let cell = FRAGMENT_ROOT_WORDS + index * 2;
            graph.storage.fragment[cell] = small_word(FRAGMENT_VALUE_BASE + index as i64);
            graph.storage.fragment[cell + 1] = if index + 1 == FRAGMENT_LIST_LEN {
                NIL_WORD
            } else {
                E::reference(&graph.storage, Space::Fragment, cell + 2, TAG_CONS)
            };
        }

        graph.root = E::reference(&graph.storage, Space::Process, 0, TAG_BOXED);
        graph
    }
}

struct Storage {
    process: Box<[u64]>,
    literal: Box<[u64]>,
    fragment: Box<[u64]>,
}

impl Storage {
    fn zeroed() -> Self {
        Self {
            process: vec![0; PROCESS_WORDS].into_boxed_slice(),
            literal: vec![0; LITERAL_WORDS].into_boxed_slice(),
            fragment: vec![0; FRAGMENT_WORDS].into_boxed_slice(),
        }
    }

    fn space(&self, space: Space) -> &[u64] {
        match space {
            Space::Process => &self.process,
            Space::Literal => &self.literal,
            Space::Fragment => &self.fragment,
        }
    }
}

trait LifecycleEncoding: Encoding {
    const CANDIDATE: AddressCandidate;

    fn lifecycle_reference(storage: &LifecycleStorage, space: Space, index: usize, tag: u64)
    -> u64;
}

impl LifecycleEncoding for PointerEncoding {
    const CANDIDATE: AddressCandidate = AddressCandidate::TaggedPointer;

    fn lifecycle_reference(
        storage: &LifecycleStorage,
        space: Space,
        index: usize,
        tag: u64,
    ) -> u64 {
        pointer_reference_in(storage.required_space(space), index, tag)
    }
}

impl LifecycleEncoding for OffsetEncoding {
    const CANDIDATE: AddressCandidate = AddressCandidate::RelativeOffset;

    fn lifecycle_reference(
        _storage: &LifecycleStorage,
        space: Space,
        index: usize,
        tag: u64,
    ) -> u64 {
        relative_reference(space, index, tag)
    }
}

impl LifecycleEncoding for HybridEncoding {
    const CANDIDATE: AddressCandidate = AddressCandidate::Hybrid;

    fn lifecycle_reference(
        storage: &LifecycleStorage,
        space: Space,
        index: usize,
        tag: u64,
    ) -> u64 {
        match space {
            Space::Process => pointer_reference_in(storage.required_space(space), index, tag),
            Space::Literal | Space::Fragment => relative_reference(space, index, tag),
        }
    }
}

struct LifecycleStorage {
    process: Box<[u64]>,
    literal: Option<Box<[u64]>>,
    fragment: Option<Box<[u64]>>,
}

impl LifecycleStorage {
    fn zeroed() -> Self {
        Self {
            process: vec![0; LIFECYCLE_PROCESS_WORDS].into_boxed_slice(),
            literal: Some(vec![0; LITERAL_WORDS].into_boxed_slice()),
            fragment: Some(vec![0; FRAGMENT_WORDS].into_boxed_slice()),
        }
    }

    fn space(&self, space: Space) -> Option<&[u64]> {
        match space {
            Space::Process => Some(&self.process),
            Space::Literal => self.literal.as_deref(),
            Space::Fragment => self.fragment.as_deref(),
        }
    }

    fn required_space(&self, space: Space) -> &[u64] {
        self.space(space)
            .expect("lifecycle address names a retired or detached owner")
    }
}

#[derive(Clone, Copy)]
struct LifecycleAccess {
    root: u64,
    process_generation: u64,
    literal_generation: u64,
    fragment_attachment: u64,
}

struct LifecycleGraph<E> {
    storage: LifecycleStorage,
    root: u64,
    process_generation: u64,
    literal_generation: u64,
    fragment_attachment: u64,
    process_live_words: usize,
    retired_process: Option<Box<[u64]>>,
    retired_literal: Option<Box<[u64]>>,
    marker: PhantomData<E>,
}

impl<E: LifecycleEncoding> LifecycleGraph<E> {
    fn build() -> Self {
        let mut graph = Self {
            storage: LifecycleStorage::zeroed(),
            root: 0,
            process_generation: 1,
            literal_generation: 1,
            fragment_attachment: 1,
            process_live_words: PROCESS_WORDS,
            retired_process: None,
            retired_literal: None,
            marker: PhantomData,
        };

        let process_list =
            E::lifecycle_reference(&graph.storage, Space::Process, PROCESS_ROOT_WORDS, TAG_CONS);
        let literal_tuple = E::lifecycle_reference(&graph.storage, Space::Literal, 0, TAG_BOXED);
        let fragment_tuple = E::lifecycle_reference(&graph.storage, Space::Fragment, 0, TAG_BOXED);
        graph.storage.process[0] = tuple_header(PROCESS_ROOT_ARITY);
        graph.storage.process[1] = process_list;
        graph.storage.process[2] = literal_tuple;
        graph.storage.process[3] = fragment_tuple;

        for index in 0..PROCESS_LIST_LEN {
            let cell = PROCESS_ROOT_WORDS + index * 2;
            graph.storage.process[cell] = small_word(PROCESS_VALUE_BASE + index as i64);
            graph.storage.process[cell + 1] = if index + 1 == PROCESS_LIST_LEN {
                NIL_WORD
            } else {
                E::lifecycle_reference(&graph.storage, Space::Process, cell + 2, TAG_CONS)
            };
        }

        let literal = graph
            .storage
            .literal
            .as_deref_mut()
            .expect("new lifecycle graph has a literal owner");
        literal[0] = tuple_header(LITERAL_TUPLE_ARITY);
        for index in 0..LITERAL_TUPLE_ARITY {
            literal[index + 1] = small_word(LITERAL_VALUE_BASE + index as i64);
        }

        let fragment_list = E::lifecycle_reference(
            &graph.storage,
            Space::Fragment,
            FRAGMENT_ROOT_WORDS,
            TAG_CONS,
        );
        {
            let fragment = graph
                .storage
                .fragment
                .as_deref_mut()
                .expect("new lifecycle graph has a fragment owner");
            fragment[0] = tuple_header(FRAGMENT_ROOT_ARITY);
            fragment[1] = fragment_list;
            fragment[2] = small_word(FRAGMENT_SCALAR);
        }
        for index in 0..FRAGMENT_LIST_LEN {
            let cell = FRAGMENT_ROOT_WORDS + index * 2;
            let tail = if index + 1 == FRAGMENT_LIST_LEN {
                NIL_WORD
            } else {
                E::lifecycle_reference(&graph.storage, Space::Fragment, cell + 2, TAG_CONS)
            };
            let fragment = graph
                .storage
                .fragment
                .as_deref_mut()
                .expect("new lifecycle graph has a fragment owner");
            fragment[cell] = small_word(FRAGMENT_VALUE_BASE + index as i64);
            fragment[cell + 1] = tail;
        }

        graph.root = E::lifecycle_reference(&graph.storage, Space::Process, 0, TAG_BOXED);
        graph
    }

    fn access(&self) -> LifecycleAccess {
        assert!(
            self.storage.fragment.is_some(),
            "a process access cannot be issued while its fragment is detached"
        );
        LifecycleAccess {
            root: self.root,
            process_generation: self.process_generation,
            literal_generation: self.literal_generation,
            fragment_attachment: self.fragment_attachment,
        }
    }

    fn validate_access(
        &self,
        access: LifecycleAccess,
        work: &mut LifecycleWork,
    ) -> Result<&[u64], StaleOwnerRejection> {
        work.process_generation_validations += 1;
        if access.process_generation != self.process_generation {
            return Err(StaleOwnerRejection::ProcessGeneration);
        }
        work.literal_generation_validations += 1;
        if access.literal_generation != self.literal_generation {
            return Err(StaleOwnerRejection::LiteralGeneration);
        }
        work.fragment_state_validations += 1;
        let fragment = self
            .storage
            .fragment
            .as_deref()
            .ok_or(StaleOwnerRejection::FragmentDetached)?;
        work.fragment_attachment_validations += 1;
        if access.fragment_attachment != self.fragment_attachment {
            return Err(StaleOwnerRejection::FragmentAttachment);
        }
        Ok(fragment)
    }

    fn fold(
        &self,
        access: LifecycleAccess,
        work: &mut LifecycleWork,
    ) -> Result<FoldResult, StaleOwnerRejection> {
        let fragment = self.validate_access(access, work)?;
        let literal = self.storage.literal.as_deref().unwrap_or(&[]);
        let result = match E::CANDIDATE {
            AddressCandidate::TaggedPointer => {
                let resolver = PointerResolver(PhantomData);
                fold_common_graph::<_, false>(&resolver, access.root, &mut AddressWork::default())
            }
            AddressCandidate::RelativeOffset => {
                let resolver =
                    OffsetResolver::from_spaces(&self.storage.process, literal, fragment);
                fold_common_graph::<_, false>(&resolver, access.root, &mut AddressWork::default())
            }
            AddressCandidate::Hybrid => {
                let resolver = HybridResolver::from_spaces(literal, fragment);
                fold_common_graph::<_, false>(&resolver, access.root, &mut AddressWork::default())
            }
        };
        Ok(result)
    }

    fn relocate_process(&mut self, work: &mut LifecycleWork) {
        assert!(self.retired_process.is_none());
        let old = &self.storage.process;
        let mut relocated = vec![0; old.len()].into_boxed_slice();
        relocated[..self.process_live_words].copy_from_slice(&old[..self.process_live_words]);
        work.process_relocations += 1;
        work.process_live_words_copied += self.process_live_words as u64;
        work.process_words_scanned += self.process_live_words as u64;

        for index in 0..self.process_live_words {
            let word = relocated[index];
            if !is_heap_reference(word) {
                continue;
            }
            work.relocation_references_scanned += 1;
            let rewritten = match E::CANDIDATE {
                AddressCandidate::TaggedPointer => {
                    work.relocation_pointer_range_checks += 1;
                    rebase_pointer_reference(word, old, &relocated)
                }
                AddressCandidate::RelativeOffset => None,
                AddressCandidate::Hybrid => {
                    if word & OFFSET_FLAG == 0 {
                        work.relocation_pointer_range_checks += 1;
                        Some(
                            rebase_pointer_reference(word, old, &relocated)
                                .expect("hybrid process pointer escaped its owner"),
                        )
                    } else {
                        None
                    }
                }
            };
            if let Some(rewritten) = rewritten {
                relocated[index] = rewritten;
                work.relocation_references_rewritten += 1;
            } else {
                work.relocation_references_preserved += 1;
            }
        }

        work.root_slots_scanned += 1;
        match E::CANDIDATE {
            AddressCandidate::TaggedPointer | AddressCandidate::Hybrid => {
                work.root_pointer_range_checks += 1;
                self.root = rebase_pointer_reference(self.root, old, &relocated)
                    .expect("process root escaped its owner");
                work.root_slots_rewritten += 1;
            }
            AddressCandidate::RelativeOffset => work.root_slots_preserved += 1,
        }

        let retired = core::mem::replace(&mut self.storage.process, relocated);
        self.retired_process = Some(retired);
        self.process_generation += 1;
    }

    fn release_relocated_process(&mut self) {
        drop(
            self.retired_process
                .take()
                .expect("relocation must retain exactly one previous process owner"),
        );
    }

    fn retire_literal_generation(&mut self, work: &mut LifecycleWork) {
        assert!(self.retired_literal.is_none());
        assert_eq!(self.process_live_words, PROCESS_WORDS);
        let literal = self
            .storage
            .literal
            .take()
            .expect("literal generation already retired");
        let old_reference = self.storage.process[2];

        match E::CANDIDATE {
            AddressCandidate::TaggedPointer => {
                work.literal_pointer_range_checks += 1;
                assert!(
                    pointer_targets(old_reference, &literal),
                    "pointer literal edge escaped its generation"
                );
            }
            AddressCandidate::RelativeOffset | AddressCandidate::Hybrid => {
                work.literal_relative_decodes += 1;
                assert_eq!(decode_relative(old_reference), (Space::Literal, 0));
            }
        }

        work.literal_generation_retirements += 1;
        work.literal_words_scanned += literal.len() as u64;
        work.literal_words_evacuated += literal.len() as u64;
        self.storage.process[PROCESS_WORDS..LIFECYCLE_PROCESS_WORDS].copy_from_slice(&literal);
        self.process_live_words = LIFECYCLE_PROCESS_WORDS;
        self.storage.process[2] =
            E::lifecycle_reference(&self.storage, Space::Process, PROCESS_WORDS, TAG_BOXED);
        work.literal_reference_slots_rewritten += 1;

        self.retired_literal = Some(literal);
        self.literal_generation += 1;
    }

    fn release_retired_literal(&mut self) {
        drop(
            self.retired_literal
                .take()
                .expect("literal retirement must retain its previous generation"),
        );
    }

    fn detach_fragment(&mut self, work: &mut LifecycleWork) -> DetachedFragment<E> {
        let storage = self
            .storage
            .fragment
            .take()
            .expect("fragment is already detached");
        self.fragment_attachment += 1;
        work.fragment_detaches += 1;
        DetachedFragment {
            storage,
            root: self.storage.process[3],
            marker: PhantomData,
        }
    }

    fn reattach_fragment(&mut self, detached: DetachedFragment<E>, work: &mut LifecycleWork) {
        assert!(self.storage.fragment.is_none());
        assert_eq!(
            self.storage.process[3], detached.root,
            "detached root no longer matches the process edge"
        );
        self.storage.fragment = Some(detached.storage);
        self.fragment_attachment += 1;
        work.fragment_reattaches += 1;
    }
}

struct DetachedFragment<E> {
    storage: Box<[u64]>,
    root: u64,
    marker: PhantomData<E>,
}

impl<E: LifecycleEncoding> DetachedFragment<E> {
    fn fold(&self) -> FoldResult {
        match E::CANDIDATE {
            AddressCandidate::TaggedPointer => {
                let resolver = PointerResolver(PhantomData);
                fold_fragment_graph::<_, false>(&resolver, self.root, &mut AddressWork::default())
            }
            AddressCandidate::RelativeOffset => {
                let resolver = OffsetResolver::from_spaces(&[], &[], &self.storage);
                fold_fragment_graph::<_, false>(&resolver, self.root, &mut AddressWork::default())
            }
            AddressCandidate::Hybrid => {
                let resolver = HybridResolver::from_spaces(&[], &self.storage);
                fold_fragment_graph::<_, false>(&resolver, self.root, &mut AddressWork::default())
            }
        }
    }

    fn retained_bytes(&self) -> usize {
        self.storage.len() * size_of::<u64>()
    }
}

#[derive(Default)]
struct LifecycleMemoryTracker {
    initial_live_payload_bytes: usize,
    initial_retained_storage_bytes: usize,
    initial_process_reserve_bytes: usize,
    process_relocation_retired_peak_bytes: usize,
    literal_retirement_retired_peak_bytes: usize,
    detached_fragment_peak_bytes: usize,
    peak_retained_storage_bytes: usize,
}

impl LifecycleMemoryTracker {
    fn new<E>(graph: &LifecycleGraph<E>) -> Self {
        let mut tracker = Self::default();
        let snapshot = lifecycle_memory_snapshot(graph, 0);
        tracker.initial_live_payload_bytes = snapshot.live_payload_bytes;
        tracker.initial_retained_storage_bytes = snapshot.retained_storage_bytes;
        tracker.initial_process_reserve_bytes = snapshot.process_reserve_bytes;
        tracker.observe(graph, 0);
        tracker
    }

    fn observe<E>(&mut self, graph: &LifecycleGraph<E>, detached_bytes: usize) {
        let snapshot = lifecycle_memory_snapshot(graph, detached_bytes);
        self.process_relocation_retired_peak_bytes = self
            .process_relocation_retired_peak_bytes
            .max(snapshot.retired_process_bytes);
        self.literal_retirement_retired_peak_bytes = self
            .literal_retirement_retired_peak_bytes
            .max(snapshot.retired_literal_bytes);
        self.detached_fragment_peak_bytes = self.detached_fragment_peak_bytes.max(detached_bytes);
        self.peak_retained_storage_bytes = self
            .peak_retained_storage_bytes
            .max(snapshot.retained_storage_bytes);
    }

    fn finish<E>(self, graph: &LifecycleGraph<E>) -> LifecycleMemory {
        let final_snapshot = lifecycle_memory_snapshot(graph, 0);
        LifecycleMemory {
            execution_word_bytes: size_of::<u64>(),
            access_ticket_bytes: size_of::<LifecycleAccess>(),
            detached_owner_inline_bytes: size_of::<DetachedFragment<E>>(),
            initial_live_payload_bytes: self.initial_live_payload_bytes,
            initial_retained_storage_bytes: self.initial_retained_storage_bytes,
            initial_process_reserve_bytes: self.initial_process_reserve_bytes,
            process_relocation_retired_peak_bytes: self.process_relocation_retired_peak_bytes,
            literal_retirement_retired_peak_bytes: self.literal_retirement_retired_peak_bytes,
            detached_fragment_peak_bytes: self.detached_fragment_peak_bytes,
            peak_retained_storage_bytes: self.peak_retained_storage_bytes,
            final_live_payload_bytes: final_snapshot.live_payload_bytes,
            final_retained_storage_bytes: final_snapshot.retained_storage_bytes,
            final_process_reserve_bytes: final_snapshot.process_reserve_bytes,
            final_retired_storage_bytes: final_snapshot.retired_process_bytes
                + final_snapshot.retired_literal_bytes,
            final_detached_storage_bytes: 0,
        }
    }
}

struct LifecycleMemorySnapshot {
    live_payload_bytes: usize,
    retained_storage_bytes: usize,
    process_reserve_bytes: usize,
    retired_process_bytes: usize,
    retired_literal_bytes: usize,
}

fn lifecycle_memory_snapshot<E>(
    graph: &LifecycleGraph<E>,
    detached_bytes: usize,
) -> LifecycleMemorySnapshot {
    let word_bytes = size_of::<u64>();
    let process_retained = graph.storage.process.len() * word_bytes;
    let process_live = graph.process_live_words * word_bytes;
    let literal_live = graph
        .storage
        .literal
        .as_ref()
        .map_or(0, |words| words.len() * word_bytes);
    let fragment_live = graph
        .storage
        .fragment
        .as_ref()
        .map_or(0, |words| words.len() * word_bytes)
        + detached_bytes;
    let retired_process_bytes = graph
        .retired_process
        .as_ref()
        .map_or(0, |words| words.len() * word_bytes);
    let retired_literal_bytes = graph
        .retired_literal
        .as_ref()
        .map_or(0, |words| words.len() * word_bytes);
    LifecycleMemorySnapshot {
        live_payload_bytes: process_live + literal_live + fragment_live,
        retained_storage_bytes: process_retained
            + literal_live
            + fragment_live
            + retired_process_bytes
            + retired_literal_bytes,
        process_reserve_bytes: process_retained - process_live,
        retired_process_bytes,
        retired_literal_bytes,
    }
}

#[must_use]
pub fn lifecycle_packet(candidate: AddressCandidate) -> LifecyclePacket {
    let packet = match candidate {
        AddressCandidate::TaggedPointer => run_lifecycle_packet::<PointerEncoding>(),
        AddressCandidate::RelativeOffset => run_lifecycle_packet::<OffsetEncoding>(),
        AddressCandidate::Hybrid => run_lifecycle_packet::<HybridEncoding>(),
    };
    assert!(
        packet.conserves(),
        "lifecycle packet does not conserve work"
    );
    packet
}

fn run_lifecycle_packet<E: LifecycleEncoding>() -> LifecyclePacket {
    let mut graph = LifecycleGraph::<E>::build();
    let mut work = LifecycleWork::default();
    let mut memory = LifecycleMemoryTracker::new(&graph);

    let before_relocation = graph.access();
    let initial = graph
        .fold(before_relocation, &mut work)
        .expect("fresh lifecycle access must be valid");
    work.full_graph_folds += 1;

    graph.relocate_process(&mut work);
    memory.observe(&graph, 0);
    let stale_process = reject_stale_access(
        &graph,
        before_relocation,
        StaleOwnerRejection::ProcessGeneration,
        &mut work,
    );
    graph.release_relocated_process();
    memory.observe(&graph, 0);
    let after_process_relocation = graph
        .fold(graph.access(), &mut work)
        .expect("rewritten process root must remain valid");
    work.full_graph_folds += 1;

    let before_literal_retirement = graph.access();
    graph.retire_literal_generation(&mut work);
    memory.observe(&graph, 0);
    let stale_literal = reject_stale_access(
        &graph,
        before_literal_retirement,
        StaleOwnerRejection::LiteralGeneration,
        &mut work,
    );
    graph.release_retired_literal();
    memory.observe(&graph, 0);
    let after_literal_retirement = graph
        .fold(graph.access(), &mut work)
        .expect("evacuated literal must remain valid");
    work.full_graph_folds += 1;

    let before_fragment_detach = graph.access();
    let detached = graph.detach_fragment(&mut work);
    memory.observe(&graph, detached.retained_bytes());
    let fragment_detached = reject_stale_access(
        &graph,
        before_fragment_detach,
        StaleOwnerRejection::FragmentDetached,
        &mut work,
    );
    let detached_fragment = detached.fold();
    work.detached_fragment_folds += 1;

    graph.reattach_fragment(detached, &mut work);
    memory.observe(&graph, 0);
    let stale_attachment = reject_stale_access(
        &graph,
        before_fragment_detach,
        StaleOwnerRejection::FragmentAttachment,
        &mut work,
    );
    let after_fragment_reattach = graph
        .fold(graph.access(), &mut work)
        .expect("reattached fragment must remain valid");
    work.full_graph_folds += 1;

    LifecyclePacket {
        candidate: E::CANDIDATE,
        work,
        memory: memory.finish(&graph),
        values: LifecycleValues {
            initial,
            after_process_relocation,
            after_literal_retirement,
            detached_fragment,
            after_fragment_reattach,
        },
        stale_rejections: [
            stale_process,
            stale_literal,
            fragment_detached,
            stale_attachment,
        ],
    }
}

fn reject_stale_access<E: LifecycleEncoding>(
    graph: &LifecycleGraph<E>,
    access: LifecycleAccess,
    expected: StaleOwnerRejection,
    work: &mut LifecycleWork,
) -> StaleOwnerRejection {
    work.stale_owner_checks += 1;
    let rejection = graph
        .fold(access, work)
        .expect_err("stale lifecycle access unexpectedly remained valid");
    assert_eq!(rejection, expected);
    work.stale_owner_rejections += 1;
    match rejection {
        StaleOwnerRejection::ProcessGeneration => {
            work.stale_process_generation_rejections += 1;
        }
        StaleOwnerRejection::LiteralGeneration => {
            work.stale_literal_generation_rejections += 1;
        }
        StaleOwnerRejection::FragmentDetached => work.detached_fragment_rejections += 1,
        StaleOwnerRejection::FragmentAttachment => {
            work.stale_fragment_attachment_rejections += 1;
        }
    }
    rejection
}

fn is_heap_reference(word: u64) -> bool {
    matches!(word & TAG_MASK, TAG_BOXED | TAG_CONS)
}

fn pointer_targets(word: u64, owner: &[u64]) -> bool {
    let address = (word & !TAG_MASK) as usize;
    let start = owner.as_ptr().expose_provenance();
    let end = start + size_of_val(owner);
    address >= start && address < end && (address - start).is_multiple_of(size_of::<u64>())
}

fn rebase_pointer_reference(word: u64, old: &[u64], new: &[u64]) -> Option<u64> {
    if !pointer_targets(word, old) {
        return None;
    }
    let tag = word & TAG_MASK;
    let old_start = old.as_ptr().expose_provenance();
    let index = ((word & !TAG_MASK) as usize - old_start) / size_of::<u64>();
    Some(pointer_reference_in(new, index, tag))
}

fn pointer_reference(storage: &Storage, space: Space, index: usize, tag: u64) -> u64 {
    pointer_reference_in(storage.space(space), index, tag)
}

fn pointer_reference_in(words: &[u64], index: usize, tag: u64) -> u64 {
    assert!(matches!(tag, TAG_BOXED | TAG_CONS));
    assert!(index < words.len());
    let pointer = words.as_ptr().wrapping_add(index);
    let address = pointer.expose_provenance() as u64;
    assert_eq!(address & TAG_MASK, 0, "shadow storage must be word-aligned");
    assert_eq!(
        address & OFFSET_FLAG,
        0,
        "tagged pointer collides with relative marker"
    );
    address | tag
}

fn relative_reference(space: Space, index: usize, tag: u64) -> u64 {
    assert!(matches!(tag, TAG_BOXED | TAG_CONS));
    assert!((index as u64) < MAX_OFFSET_WORDS);
    OFFSET_FLAG | ((space as u64) << SPACE_SHIFT) | ((index as u64) << 3) | tag
}

fn decode_relative(word: u64) -> (Space, usize) {
    assert_ne!(word & OFFSET_FLAG, 0, "word is not a relative reference");
    let space = Space::from_bits((word & SPACE_MASK) >> SPACE_SHIFT);
    let index = ((word & OFFSET_INDEX_MASK) >> 3) as usize;
    (space, index)
}

const fn small_word(value: i64) -> u64 {
    ((value as u64) << 3) | TAG_SMALL
}

const fn tuple_header(arity: usize) -> u64 {
    ((arity as u64) << TUPLE_ARITY_SHIFT) | TUPLE_HEADER_TAG
}

fn tuple_arity(header: u64) -> usize {
    assert_eq!(
        header & TUPLE_HEADER_MASK,
        TUPLE_HEADER_TAG,
        "boxed shadow object is not a tuple"
    );
    (header >> TUPLE_ARITY_SHIFT) as usize
}

trait ObjectAccess {
    fn load<const OBSERVE: bool>(&self, index: usize, work: &mut AddressWork) -> u64;
}

trait Resolver {
    type Object<'a>: ObjectAccess
    where
        Self: 'a;

    fn resolve<'a, const OBSERVE: bool>(
        &'a self,
        word: u64,
        work: &mut AddressWork,
    ) -> Self::Object<'a>;
}

struct PointerResolver<'a>(PhantomData<&'a [u64]>);

struct PointerObject<'a> {
    pointer: *const u64,
    owner: PhantomData<&'a [u64]>,
}

impl Resolver for PointerResolver<'_> {
    type Object<'a>
        = PointerObject<'a>
    where
        Self: 'a;

    #[inline]
    fn resolve<'a, const OBSERVE: bool>(
        &'a self,
        word: u64,
        work: &mut AddressWork,
    ) -> Self::Object<'a> {
        assert_eq!(
            word & OFFSET_FLAG,
            0,
            "pointer candidate received an offset"
        );
        record_object_resolution::<OBSERVE>(work, AddressMode::Pointer, None);
        let address = (word & !TAG_MASK) as usize;
        PointerObject {
            pointer: core::ptr::with_exposed_provenance(address),
            owner: PhantomData,
        }
    }
}

impl ObjectAccess for PointerObject<'_> {
    #[inline]
    fn load<const OBSERVE: bool>(&self, index: usize, work: &mut AddressWork) -> u64 {
        record_word_load::<OBSERVE>(work, AddressMode::Pointer);
        // SAFETY: every pointer word is created from one live shadow storage
        // box. The graph never exposes mutation during a fold, each object
        // extent is fixed by the private builder, and validated access keeps
        // the owner live for the complete fold. Moving a box owner does not
        // move its payload.
        unsafe { self.pointer.add(index).read() }
    }
}

struct OffsetResolver<'a> {
    spaces: [&'a [u64]; 3],
}

impl<'a> OffsetResolver<'a> {
    fn new(storage: &'a Storage) -> Self {
        Self::from_spaces(
            storage.space(Space::Process),
            storage.space(Space::Literal),
            storage.space(Space::Fragment),
        )
    }

    fn from_spaces(process: &'a [u64], literal: &'a [u64], fragment: &'a [u64]) -> Self {
        Self {
            spaces: [process, literal, fragment],
        }
    }
}

struct SliceObject<'a>(&'a [u64]);

impl Resolver for OffsetResolver<'_> {
    type Object<'a>
        = SliceObject<'a>
    where
        Self: 'a;

    #[inline]
    fn resolve<'a, const OBSERVE: bool>(
        &'a self,
        word: u64,
        work: &mut AddressWork,
    ) -> Self::Object<'a> {
        let (space, index) = decode_relative(word);
        record_object_resolution::<OBSERVE>(work, AddressMode::Relative, Some(space));
        record_bounds_validation::<OBSERVE>(work);
        SliceObject(
            self.spaces[space.index()]
                .get(index..)
                .expect("relative object starts outside its storage owner"),
        )
    }
}

impl ObjectAccess for SliceObject<'_> {
    #[inline]
    fn load<const OBSERVE: bool>(&self, index: usize, work: &mut AddressWork) -> u64 {
        record_word_load::<OBSERVE>(work, AddressMode::Relative);
        record_bounds_validation::<OBSERVE>(work);
        *self
            .0
            .get(index)
            .expect("relative object projection exceeds its storage owner")
    }
}

struct HybridResolver<'a> {
    literal: &'a [u64],
    fragment: &'a [u64],
}

impl<'a> HybridResolver<'a> {
    fn new(storage: &'a Storage) -> Self {
        Self::from_spaces(
            storage.space(Space::Literal),
            storage.space(Space::Fragment),
        )
    }

    fn from_spaces(literal: &'a [u64], fragment: &'a [u64]) -> Self {
        Self { literal, fragment }
    }
}

enum HybridObject<'a> {
    Pointer(PointerObject<'a>),
    Relative(SliceObject<'a>),
}

impl Resolver for HybridResolver<'_> {
    type Object<'a>
        = HybridObject<'a>
    where
        Self: 'a;

    #[inline]
    fn resolve<'a, const OBSERVE: bool>(
        &'a self,
        word: u64,
        work: &mut AddressWork,
    ) -> Self::Object<'a> {
        if word & OFFSET_FLAG == 0 {
            record_object_resolution::<OBSERVE>(work, AddressMode::Pointer, Some(Space::Process));
            let address = (word & !TAG_MASK) as usize;
            return HybridObject::Pointer(PointerObject {
                pointer: core::ptr::with_exposed_provenance(address),
                owner: PhantomData,
            });
        }
        let (space, index) = decode_relative(word);
        let owner = match space {
            Space::Literal => self.literal,
            Space::Fragment => self.fragment,
            Space::Process => panic!("hybrid process object must use a tagged pointer"),
        };
        record_object_resolution::<OBSERVE>(work, AddressMode::Relative, Some(space));
        record_bounds_validation::<OBSERVE>(work);
        HybridObject::Relative(SliceObject(
            owner
                .get(index..)
                .expect("hybrid object starts outside its storage owner"),
        ))
    }
}

impl ObjectAccess for HybridObject<'_> {
    #[inline]
    fn load<const OBSERVE: bool>(&self, index: usize, work: &mut AddressWork) -> u64 {
        match self {
            Self::Pointer(object) => object.load::<OBSERVE>(index, work),
            Self::Relative(object) => object.load::<OBSERVE>(index, work),
        }
    }
}

#[derive(Clone, Copy)]
enum AddressMode {
    Pointer,
    Relative,
}

#[inline]
fn record_object_resolution<const OBSERVE: bool>(
    work: &mut AddressWork,
    mode: AddressMode,
    space: Option<Space>,
) {
    if OBSERVE {
        work.object_resolutions += 1;
        match mode {
            AddressMode::Pointer => {
                work.pointer_resolutions += 1;
                if let Some(space) = space {
                    work.pointer_space_resolutions[space.index()] += 1;
                } else {
                    work.pointer_unclassified_resolutions += 1;
                }
            }
            AddressMode::Relative => {
                work.relative_resolutions += 1;
                work.base_selections += 1;
                let space = space.expect("relative resolution must name a storage owner");
                work.relative_space_resolutions[space.index()] += 1;
            }
        }
    }
}

#[inline]
fn record_bounds_validation<const OBSERVE: bool>(work: &mut AddressWork) {
    if OBSERVE {
        work.bounds_validations += 1;
    }
}

#[inline]
fn record_word_load<const OBSERVE: bool>(work: &mut AddressWork, mode: AddressMode) {
    if OBSERVE {
        work.word_loads += 1;
        match mode {
            AddressMode::Pointer => work.pointer_word_loads += 1,
            AddressMode::Relative => work.relative_word_loads += 1,
        }
    }
}

#[inline]
fn classify<const OBSERVE: bool>(word: u64, work: &mut AddressWork) -> u64 {
    if OBSERVE {
        work.term_classifications += 1;
    }
    word & TAG_MASK
}

fn tuple_object<'a, R: Resolver, const OBSERVE: bool>(
    resolver: &'a R,
    word: u64,
    work: &mut AddressWork,
) -> (R::Object<'a>, usize) {
    assert_eq!(
        classify::<OBSERVE>(word, work),
        TAG_BOXED,
        "expected tuple reference"
    );
    if OBSERVE {
        work.tuple_projections += 1;
    }
    let object = resolver.resolve::<OBSERVE>(word, work);
    let arity = tuple_arity(object.load::<OBSERVE>(0, work));
    (object, arity)
}

fn absorb_small<const OBSERVE: bool>(state: &mut FoldState, word: u64, work: &mut AddressWork) {
    assert_eq!(
        classify::<OBSERVE>(word, work),
        TAG_SMALL,
        "expected small integer"
    );
    if OBSERVE {
        work.small_decodes += 1;
    }
    let value = (word as i64) >> 3;
    state.checksum += value;
    state.ordered_digest = state
        .ordered_digest
        .rotate_left(9)
        .wrapping_mul(0x9e37_79b1_85eb_ca87)
        ^ value as u64;
    state.small_values += 1;
}

fn fold_list<R: Resolver, const OBSERVE: bool>(
    resolver: &R,
    mut word: u64,
    state: &mut FoldState,
    work: &mut AddressWork,
) {
    loop {
        let tag = classify::<OBSERVE>(word, work);
        if tag == (NIL_WORD & TAG_MASK) {
            assert_eq!(word, NIL_WORD, "list ended in an unknown special value");
            return;
        }
        assert_eq!(tag, TAG_CONS, "expected a proper list");
        if OBSERVE {
            work.cons_projections += 1;
        }
        let object = resolver.resolve::<OBSERVE>(word, work);
        let head = object.load::<OBSERVE>(0, work);
        word = object.load::<OBSERVE>(1, work);
        absorb_small::<OBSERVE>(state, head, work);
    }
}

fn fold_common_graph<R: Resolver, const OBSERVE: bool>(
    resolver: &R,
    root: u64,
    work: &mut AddressWork,
) -> FoldResult {
    let mut state = FoldState::default();
    let (process, process_arity) = tuple_object::<R, OBSERVE>(resolver, root, work);
    assert_eq!(process_arity, PROCESS_ROOT_ARITY);
    fold_list::<R, OBSERVE>(resolver, process.load::<OBSERVE>(1, work), &mut state, work);

    let literal_word = process.load::<OBSERVE>(2, work);
    let (literal, literal_arity) = tuple_object::<R, OBSERVE>(resolver, literal_word, work);
    assert_eq!(literal_arity, LITERAL_TUPLE_ARITY);
    for index in 0..literal_arity {
        absorb_small::<OBSERVE>(&mut state, literal.load::<OBSERVE>(index + 1, work), work);
    }

    let fragment_word = process.load::<OBSERVE>(3, work);
    let (fragment, fragment_arity) = tuple_object::<R, OBSERVE>(resolver, fragment_word, work);
    assert_eq!(fragment_arity, FRAGMENT_ROOT_ARITY);
    fold_list::<R, OBSERVE>(
        resolver,
        fragment.load::<OBSERVE>(1, work),
        &mut state,
        work,
    );
    absorb_small::<OBSERVE>(&mut state, fragment.load::<OBSERVE>(2, work), work);

    FoldResult {
        checksum: state.checksum,
        ordered_digest: state.ordered_digest,
        small_values: state.small_values,
    }
}

fn fold_fragment_graph<R: Resolver, const OBSERVE: bool>(
    resolver: &R,
    root: u64,
    work: &mut AddressWork,
) -> FoldResult {
    let mut state = FoldState::default();
    let (fragment, fragment_arity) = tuple_object::<R, OBSERVE>(resolver, root, work);
    assert_eq!(fragment_arity, FRAGMENT_ROOT_ARITY);
    fold_list::<R, OBSERVE>(
        resolver,
        fragment.load::<OBSERVE>(1, work),
        &mut state,
        work,
    );
    absorb_small::<OBSERVE>(&mut state, fragment.load::<OBSERVE>(2, work), work);
    FoldResult {
        checksum: state.checksum,
        ordered_digest: state.ordered_digest,
        small_values: state.small_values,
    }
}

#[derive(Default)]
struct FoldState {
    checksum: i64,
    ordered_digest: u64,
    small_values: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_preserve_one_exact_logical_graph() {
        let tournament = AddressTournament::common_graph();
        let pointer = tournament.tagged_pointer_fold();
        assert_eq!(pointer, tournament.relative_offset_fold());
        assert_eq!(pointer, tournament.hybrid_fold());
        assert_eq!(pointer.checksum, 173_684);
        assert_eq!(pointer.small_values, 329);
    }

    #[test]
    fn counter_packets_conserve_fixed_work() {
        let tournament = AddressTournament::common_graph();
        for candidate in AddressCandidate::ALL {
            let packet = tournament.packet(candidate);
            assert!(packet.conserves(), "{} packet", candidate.name());
            assert_eq!(
                packet.access_work.term_classifications,
                TOTAL_CLASSIFICATIONS
            );
            assert_eq!(packet.access_work.object_resolutions, TOTAL_OBJECTS);
            assert_eq!(packet.access_work.word_loads, TOTAL_STORAGE_WORDS as u64);
            assert_eq!(packet.access_work.cons_projections, TOTAL_CONS);
            assert_eq!(packet.access_work.tuple_projections, TOTAL_TUPLES);
            assert_eq!(packet.access_work.small_decodes, TOTAL_SMALLS);
        }
    }

    #[test]
    fn address_modes_name_the_expected_storage_work() {
        let tournament = AddressTournament::common_graph();
        let pointer = tournament.packet(AddressCandidate::TaggedPointer);
        assert_eq!(pointer.access_work.pointer_resolutions, TOTAL_OBJECTS);
        assert_eq!(
            pointer.access_work.pointer_unclassified_resolutions,
            TOTAL_OBJECTS
        );
        assert_eq!(pointer.access_work.relative_resolutions, 0);
        assert_eq!(pointer.access_work.bounds_validations, 0);

        let offset = tournament.packet(AddressCandidate::RelativeOffset);
        assert_eq!(offset.access_work.pointer_resolutions, 0);
        assert_eq!(offset.access_work.relative_resolutions, TOTAL_OBJECTS);
        assert_eq!(
            offset.access_work.relative_space_resolutions,
            [PROCESS_OBJECTS, LITERAL_OBJECTS, FRAGMENT_OBJECTS]
        );

        let hybrid = tournament.packet(AddressCandidate::Hybrid);
        assert_eq!(hybrid.access_work.pointer_resolutions, PROCESS_OBJECTS);
        assert_eq!(
            hybrid.access_work.relative_space_resolutions,
            [0, LITERAL_OBJECTS, FRAGMENT_OBJECTS]
        );
    }

    #[test]
    fn representation_packet_uses_exact_rust_layouts() {
        let current = current_representation_footprint();
        assert_eq!(current.execution_word_bytes, 8);
        assert_eq!(current.cons_payload_bytes, 16);
        assert_eq!(current.boxed_payload_bytes, 48);
        assert_eq!(current.tuple_element_store_bytes, 40);
        assert_eq!(current.tuple_inline_slots, 4);

        let tournament = AddressTournament::common_graph();
        for candidate in AddressCandidate::ALL {
            let footprint = tournament.footprint(candidate);
            assert_eq!(footprint.execution_word_bytes, 8);
            assert_eq!(footprint.storage_payload_bytes, 5_248);
            assert_eq!(footprint.graph_owner_inline_bytes, 56);
        }
        assert_eq!(
            tournament
                .footprint(AddressCandidate::TaggedPointer)
                .active_context_bytes,
            0
        );
        assert_eq!(
            tournament
                .footprint(AddressCandidate::RelativeOffset)
                .active_context_bytes,
            48
        );
        assert_eq!(
            tournament
                .footprint(AddressCandidate::Hybrid)
                .active_context_bytes,
            32
        );
    }

    #[test]
    fn every_space_code_is_constructed() {
        assert_eq!(Space::ALL.len(), 3);
        for space in Space::ALL {
            let word = relative_reference(space, 7, TAG_CONS);
            assert_eq!(decode_relative(word), (space, 7));
        }
    }

    #[test]
    fn lifecycle_candidates_preserve_values_and_reject_stale_owners() {
        let mut common_values = None;
        for candidate in AddressCandidate::ALL {
            let packet = lifecycle_packet(candidate);
            assert!(packet.conserves(), "{} lifecycle packet", candidate.name());
            assert_eq!(packet.values.initial.checksum, 173_684);
            assert_eq!(packet.values.initial.small_values, 329);
            assert_eq!(packet.values.detached_fragment.checksum, 133_016);
            assert_eq!(packet.values.detached_fragment.small_values, 65);
            assert_eq!(
                packet.stale_rejections,
                [
                    StaleOwnerRejection::ProcessGeneration,
                    StaleOwnerRejection::LiteralGeneration,
                    StaleOwnerRejection::FragmentDetached,
                    StaleOwnerRejection::FragmentAttachment,
                ]
            );
            if let Some(values) = common_values {
                assert_eq!(packet.values, values);
            } else {
                common_values = Some(packet.values);
            }
        }
    }

    #[test]
    fn lifecycle_memory_accounts_live_reserve_retired_and_detached_bytes() {
        for candidate in AddressCandidate::ALL {
            let memory = lifecycle_packet(candidate).memory;
            assert_eq!(memory.execution_word_bytes, 8);
            assert_eq!(memory.access_ticket_bytes, 32);
            assert_eq!(memory.detached_owner_inline_bytes, 24);
            assert_eq!(memory.initial_live_payload_bytes, 5_248);
            assert_eq!(memory.initial_retained_storage_bytes, 5_320);
            assert_eq!(memory.initial_process_reserve_bytes, 72);
            assert_eq!(memory.process_relocation_retired_peak_bytes, 4_200);
            assert_eq!(memory.literal_retirement_retired_peak_bytes, 72);
            assert_eq!(memory.detached_fragment_peak_bytes, 1_048);
            assert_eq!(memory.peak_retained_storage_bytes, 9_520);
            assert_eq!(memory.final_live_payload_bytes, 5_248);
            assert_eq!(memory.final_retained_storage_bytes, 5_248);
            assert_eq!(memory.final_process_reserve_bytes, 0);
            assert_eq!(memory.final_retired_storage_bytes, 0);
            assert_eq!(memory.final_detached_storage_bytes, 0);
        }
    }

    #[test]
    fn lifecycle_work_names_candidate_specific_rewrites() {
        let pointer = lifecycle_packet(AddressCandidate::TaggedPointer).work;
        assert_eq!(pointer.relocation_references_rewritten, 256);
        assert_eq!(pointer.relocation_references_preserved, 2);
        assert_eq!(pointer.relocation_pointer_range_checks, 258);
        assert_eq!(pointer.root_slots_rewritten, 1);
        assert_eq!(pointer.literal_pointer_range_checks, 1);
        assert_eq!(pointer.literal_relative_decodes, 0);

        let offset = lifecycle_packet(AddressCandidate::RelativeOffset).work;
        assert_eq!(offset.relocation_references_rewritten, 0);
        assert_eq!(offset.relocation_references_preserved, 258);
        assert_eq!(offset.relocation_pointer_range_checks, 0);
        assert_eq!(offset.root_slots_preserved, 1);
        assert_eq!(offset.literal_pointer_range_checks, 0);
        assert_eq!(offset.literal_relative_decodes, 1);

        let hybrid = lifecycle_packet(AddressCandidate::Hybrid).work;
        assert_eq!(hybrid.relocation_references_rewritten, 256);
        assert_eq!(hybrid.relocation_references_preserved, 2);
        assert_eq!(hybrid.relocation_pointer_range_checks, 256);
        assert_eq!(hybrid.root_slots_rewritten, 1);
        assert_eq!(hybrid.literal_pointer_range_checks, 0);
        assert_eq!(hybrid.literal_relative_decodes, 1);

        for work in [pointer, offset, hybrid] {
            assert_eq!(work.process_generation_validations, 8);
            assert_eq!(work.literal_generation_validations, 7);
            assert_eq!(work.fragment_state_validations, 6);
            assert_eq!(work.fragment_attachment_validations, 5);
        }
    }
}
