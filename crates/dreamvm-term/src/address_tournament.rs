//! Shadow-only execution-word address tournament.
//!
//! This module deliberately does not reuse or alter [`crate::Term`]. It builds
//! one immutable logical graph in three flat storage sets and compares only
//! the address encoding used to reach those words. The graph contains a
//! process tuple and list, one literal tuple, and one attached fragment tuple
//! and list. Its directed edges follow the runtime-authority protocol.

#![allow(missing_docs)]

use core::marker::PhantomData;
use core::mem::size_of;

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
            && self.relative_resolutions == self.relative_space_resolutions.iter().sum()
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
            && self.pointer_reference_words == self.pointer_space_references.iter().sum()
            && self.relative_reference_words == self.relative_space_references.iter().sum()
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

fn pointer_reference(storage: &Storage, space: Space, index: usize, tag: u64) -> u64 {
    assert!(matches!(tag, TAG_BOXED | TAG_CONS));
    let words = storage.space(space);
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

struct PointerResolver<'a>(PhantomData<&'a Storage>);

struct PointerObject<'a> {
    pointer: *const u64,
    owner: PhantomData<&'a Storage>,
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
        // SAFETY: every pointer word is created from one live `Storage` box by
        // `pointer_reference`. The graph never exposes mutation, each object
        // extent is fixed by the private builder, and the graph borrow remains
        // live for the complete fold. Moving `Graph` does not move Box payloads.
        unsafe { self.pointer.add(index).read() }
    }
}

struct OffsetResolver<'a> {
    spaces: [&'a [u64]; 3],
}

impl<'a> OffsetResolver<'a> {
    fn new(storage: &'a Storage) -> Self {
        Self {
            spaces: [
                storage.space(Space::Process),
                storage.space(Space::Literal),
                storage.space(Space::Fragment),
            ],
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
        Self {
            literal: storage.space(Space::Literal),
            fragment: storage.space(Space::Fragment),
        }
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
}
