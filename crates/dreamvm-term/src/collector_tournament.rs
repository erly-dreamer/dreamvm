//! Shadow-only integrated collector and public-root tournament.
//!
//! The packet in this module deliberately does not reuse or alter
//! [`crate::Term`] or the production collector. It gives four collector and
//! root-authority combinations the same flat logical graph, then forces one
//! collection while recording deterministic work and storage counters.

#![allow(missing_docs)]

use core::mem::size_of;
use std::collections::VecDeque;

mod followon;

pub use followon::{
    CallFragmentFollowonPacket, CollectorFollowonPacket, CollectorWorkload, FreezeScope,
    MovingFollowonPacket, NonmovingFollowonPacket, ProcessOne, ProcessTwo, ReentryCapability,
    RootScope, ShadowRootOwner, StructuralRootBorrow, collector_followon_packet, suspend_owned,
};

const TAG_MASK: u64 = 0b111;
const TAG_BOXED: u64 = 0b000;
const TAG_CONS: u64 = 0b001;
const TAG_SMALL: u64 = 0b010;
const NIL_WORD: u64 = 0b110;

const OFFSET_FLAG: u64 = 1 << 63;
const SPACE_SHIFT: u32 = 60;
const SPACE_MASK: u64 = 0b111 << SPACE_SHIFT;
const OFFSET_INDEX_MASK: u64 = ((1_u64 << SPACE_SHIFT) - 1) & !TAG_MASK;

const TUPLE_HEADER_TAG: u64 = 0x2f;
const TUPLE_HEADER_MASK: u64 = 0xff;
const TUPLE_ARITY_SHIFT: u32 = 8;

const ROOT_SLOTS: usize = 9;
const LIVE_LIST_LEN: usize = 32;
const DEAD_LIST_LEN: usize = 16;
const FRAGMENT_RETAINED_WORDS: usize = 512;

const OLD_P1_START: usize = 0;
const OLD_WORDS: usize = 3;

const YOUNG_P0_START: usize = 0;
const YOUNG_P2_START: usize = 6;
const YOUNG_LIST_START: usize = 9;
const YOUNG_DEAD_LIST_START: usize = YOUNG_LIST_START + LIVE_LIST_LEN * 2;
const YOUNG_CALL_START: usize = YOUNG_DEAD_LIST_START + DEAD_LIST_LEN * 2;
const YOUNG_RETAINED_WORDS: usize = YOUNG_CALL_START + 3;
const YOUNG_LIVE_WORDS: usize = 76;
const YOUNG_LIVE_OBJECTS: usize = 35;
const YOUNG_TOTAL_OBJECTS: usize = YOUNG_LIVE_OBJECTS + DEAD_LIST_LEN;

const LITERAL_ONE_WORDS: usize = 5;
const LITERAL_TWO_WORDS: usize = 4;
const LITERAL_WORDS: usize = LITERAL_ONE_WORDS + LITERAL_TWO_WORDS;

const FRAGMENT_ROOT_START: usize = 0;
const FRAGMENT_LIST_START: usize = 3;
const FRAGMENT_LIVE_WORDS: usize = FRAGMENT_LIST_START + LIVE_LIST_LEN * 2;
const FRAGMENT_LIVE_OBJECTS: usize = 1 + LIVE_LIST_LEN;
const FRAGMENT_SLACK_WORDS: usize = FRAGMENT_RETAINED_WORDS - FRAGMENT_LIVE_WORDS;

const PROCESS_LIVE_WORDS: usize = OLD_WORDS + YOUNG_LIVE_WORDS;
const PROCESS_RETAINED_WORDS: usize = OLD_WORDS + YOUNG_RETAINED_WORDS;
const PROCESS_FREE_WORDS: usize = PROCESS_RETAINED_WORDS - PROCESS_LIVE_WORDS;
const TOTAL_LIVE_WORDS: usize = PROCESS_LIVE_WORDS + LITERAL_WORDS + FRAGMENT_LIVE_WORDS;
const INITIAL_RETAINED_WORDS: usize =
    PROCESS_RETAINED_WORDS + LITERAL_WORDS + FRAGMENT_RETAINED_WORDS;
const MOVING_FINAL_RETAINED_WORDS: usize =
    PROCESS_LIVE_WORDS + LITERAL_WORDS + FRAGMENT_RETAINED_WORDS;
const MOVING_PEAK_RETAINED_WORDS: usize =
    OLD_WORDS + YOUNG_RETAINED_WORDS + YOUNG_LIVE_WORDS + LITERAL_WORDS + FRAGMENT_RETAINED_WORDS;

const PROCESS_OBJECT_CAPACITY: usize = 1 + YOUNG_TOTAL_OBJECTS;
const EXTERNAL_OBJECT_CAPACITY: usize = 2 + FRAGMENT_LIVE_OBJECTS;
const MARK_BITMAP_BITS: usize = PROCESS_OBJECT_CAPACITY + EXTERNAL_OBJECT_CAPACITY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectorRootCandidate {
    MovingRewritableSlots,
    MovingFreezeCallFragment,
    NonmovingHybridBorrow,
    NonmovingSafeBorrow,
}

impl CollectorRootCandidate {
    pub const ALL: [Self; 4] = [
        Self::MovingRewritableSlots,
        Self::MovingFreezeCallFragment,
        Self::NonmovingHybridBorrow,
        Self::NonmovingSafeBorrow,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::MovingRewritableSlots => "moving_rewritable_slots",
            Self::MovingFreezeCallFragment => "moving_freeze_call_fragment",
            Self::NonmovingHybridBorrow => "nonmoving_hybrid_borrow",
            Self::NonmovingSafeBorrow => "nonmoving_safe_borrow",
        }
    }

    const fn is_moving(self) -> bool {
        matches!(
            self,
            Self::MovingRewritableSlots | Self::MovingFreezeCallFragment
        )
    }

    const fn address_mode(self) -> AddressMode {
        match self {
            Self::NonmovingSafeBorrow => AddressMode::Relative,
            Self::MovingRewritableSlots
            | Self::MovingFreezeCallFragment
            | Self::NonmovingHybridBorrow => AddressMode::Hybrid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalShape {
    pub root_slots: u64,
    pub live_process_objects: u64,
    pub live_process_words: u64,
    pub dead_process_objects: u64,
    pub dead_process_words: u64,
    pub literal_generations: u64,
    pub literal_words: u64,
    pub fragment_live_objects: u64,
    pub fragment_live_words: u64,
    pub fragment_retained_words: u64,
    pub alias_invariants: u64,
}

impl LogicalShape {
    const COMMON: Self = Self {
        root_slots: ROOT_SLOTS as u64,
        live_process_objects: (1 + YOUNG_LIVE_OBJECTS) as u64,
        live_process_words: PROCESS_LIVE_WORDS as u64,
        dead_process_objects: DEAD_LIST_LEN as u64,
        dead_process_words: PROCESS_FREE_WORDS as u64,
        literal_generations: 2,
        literal_words: LITERAL_WORDS as u64,
        fragment_live_objects: FRAGMENT_LIVE_OBJECTS as u64,
        fragment_live_words: FRAGMENT_LIVE_WORDS as u64,
        fragment_retained_words: FRAGMENT_RETAINED_WORDS as u64,
        alias_invariants: 7,
    };
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GraphWork {
    pub process_objects_traced: u64,
    pub process_words_live: u64,
    pub process_fields_scanned: u64,
    pub process_reference_fields_scanned: u64,
    pub external_objects_traced: u64,
    pub external_words_traced: u64,
    pub external_fields_scanned: u64,
    pub external_reference_fields_scanned: u64,
    pub literal_generations_traced: u64,
    pub literal_words_traced: u64,
    pub fragment_words_traced: u64,
    pub external_mark_probes: u64,
    pub external_mark_hits: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RootWork {
    pub slots_scanned: u64,
    pub slots_rewritten: u64,
    pub slots_preserved: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GenerationalWork {
    pub minor_collections: u64,
    pub old_to_young_barrier_writes: u64,
    pub remembered_entries_scanned: u64,
    pub remembered_edges_rewritten: u64,
    pub forwarding_probes: u64,
    pub forwarding_inserts: u64,
    pub forwarding_hits: u64,
    pub young_objects_copied: u64,
    pub young_words_copied: u64,
    pub young_words_promoted: u64,
    pub survivor_words: u64,
    pub old_objects_preserved: u64,
    pub old_words_preserved: u64,
    pub graph_reference_slots_rewritten: u64,
    pub graph_reference_slots_preserved: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkSweepWork {
    pub collections: u64,
    pub pages_scanned: u64,
    pub mark_probes: u64,
    pub mark_inserts: u64,
    pub mark_hits: u64,
    pub mark_bitmap_bits: u64,
    pub mark_bitmap_bytes: u64,
    pub objects_swept: u64,
    pub words_reclaimed: u64,
    pub coalesced_holes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BorrowWork {
    pub extent_validations: u64,
    pub words_validated: u64,
    pub released_before_collection: u64,
    pub survived_collection: u64,
    pub address_stability_checks: u64,
    pub address_stability_failures: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FreezeFragmentWork {
    pub freeze_scopes: u64,
    pub thaw_events: u64,
    pub collection_requests_deferred: u64,
    pub call_fragments_allocated: u64,
    pub call_fragment_words_allocated: u64,
    pub call_fragment_words_integrated: u64,
    pub call_fragment_roots_installed: u64,
    pub call_fragments_retired: u64,
    pub direct_process_words_allocated: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StaleRootWork {
    pub checks: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub generation_rejections: u64,
    pub swept_object_rejections: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectorMemory {
    pub execution_word_bytes: u64,
    pub root_slot_bytes: u64,
    pub borrowed_extent_bytes: u64,
    pub root_ticket_inline_bytes: u64,
    pub structural_borrow_inline_bytes: u64,
    pub freeze_token_inline_bytes: u64,
    pub call_fragment_owner_inline_bytes: u64,
    pub initial_live_payload_bytes: u64,
    pub initial_retained_storage_bytes: u64,
    pub initial_process_live_bytes: u64,
    pub initial_process_retained_bytes: u64,
    pub initial_process_free_bytes: u64,
    pub old_page_live_bytes: u64,
    pub old_page_retained_bytes: u64,
    pub young_page_live_bytes: u64,
    pub initial_young_page_retained_bytes: u64,
    pub initial_young_page_free_bytes: u64,
    pub final_young_page_retained_bytes: u64,
    pub final_young_page_free_bytes: u64,
    pub literal_retained_bytes: u64,
    pub fragment_live_bytes: u64,
    pub fragment_retained_bytes: u64,
    pub fragment_slack_bytes: u64,
    pub peak_retained_storage_bytes: u64,
    pub final_retained_storage_bytes: u64,
    pub final_process_retained_bytes: u64,
    pub final_process_free_bytes: u64,
    pub final_process_holes: u64,
    pub mark_metadata_bytes: u64,
    pub forwarding_metadata_bytes: u64,
    pub transient_call_fragment_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValueFold {
    pub checksum: i64,
    pub ordered_digest: u64,
    pub small_values: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootValues {
    pub roots: [ValueFold; ROOT_SLOTS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharingConservation {
    pub alias_pairs: u64,
    pub distinct_literal_generations: bool,
    pub fragment_interior_alias: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectorPacket {
    pub candidate: CollectorRootCandidate,
    pub logical_shape: LogicalShape,
    pub graph_work: GraphWork,
    pub root_work: RootWork,
    pub generational_work: GenerationalWork,
    pub mark_sweep_work: MarkSweepWork,
    pub borrow_work: BorrowWork,
    pub freeze_fragment_work: FreezeFragmentWork,
    pub stale_root_work: StaleRootWork,
    pub memory: CollectorMemory,
    pub values_before: RootValues,
    pub values_after: RootValues,
    pub sharing_before: SharingConservation,
    pub sharing_after: SharingConservation,
}

impl CollectorPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        let graph = self.graph_work;
        let roots = self.root_work;
        let memory = self.memory;
        let stale = self.stale_root_work;
        let common = self.values_before == self.values_after
            && self.sharing_before == self.sharing_after
            && self.sharing_after.alias_pairs == self.logical_shape.alias_invariants
            && self.sharing_after.distinct_literal_generations
            && self.sharing_after.fragment_interior_alias
            && roots.slots_scanned == self.logical_shape.root_slots
            && roots.slots_scanned == roots.slots_rewritten + roots.slots_preserved
            && graph.process_objects_traced == self.logical_shape.live_process_objects
            && graph.process_words_live == self.logical_shape.live_process_words
            && graph.external_objects_traced
                == self.logical_shape.fragment_live_objects
                    + self.logical_shape.literal_generations
            && graph.external_words_traced
                == self.logical_shape.fragment_live_words + self.logical_shape.literal_words
            && graph.literal_generations_traced == self.logical_shape.literal_generations
            && memory.fragment_retained_bytes
                == memory.fragment_live_bytes + memory.fragment_slack_bytes
            && stale.checks == stale.accepted + stale.rejected
            && stale.rejected > 0;

        if self.candidate.is_moving() {
            let moving = self.generational_work;
            common
                && roots.slots_rewritten == 4
                && moving.minor_collections == 1
                && moving.old_to_young_barrier_writes == 1
                && moving.remembered_entries_scanned == 1
                && moving.remembered_edges_rewritten == 1
                && moving.forwarding_probes == moving.forwarding_inserts + moving.forwarding_hits
                && moving.young_words_copied == YOUNG_LIVE_WORDS as u64
                && moving.young_words_promoted == 0
                && self.mark_sweep_work.collections == 0
                && memory.final_process_free_bytes == 0
                && stale.rejected == 2
                && stale.generation_rejections == 2
        } else {
            let mark = self.mark_sweep_work;
            common
                && roots.slots_rewritten == 0
                && self.generational_work.minor_collections == 0
                && mark.collections == 1
                && mark.mark_probes == mark.mark_inserts + mark.mark_hits
                && mark.words_reclaimed == self.logical_shape.dead_process_words
                && memory.final_process_free_bytes == memory.initial_process_free_bytes
                && self.borrow_work.survived_collection == 1
                && stale.accepted == 1
                && stale.swept_object_rejections == 1
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddressMode {
    Hybrid,
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Space {
    Old = 0,
    Young = 1,
    LiteralOne = 2,
    LiteralTwo = 3,
    Fragment = 4,
}

impl Space {
    fn from_bits(bits: u64) -> Self {
        match bits {
            0 => Self::Old,
            1 => Self::Young,
            2 => Self::LiteralOne,
            3 => Self::LiteralTwo,
            4 => Self::Fragment,
            _ => panic!("collector tournament word names an unknown space"),
        }
    }

    const fn is_process(self) -> bool {
        matches!(self, Self::Old | Self::Young)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectKind {
    Tuple(usize),
    Cons,
}

impl ObjectKind {
    const fn words(self) -> usize {
        match self {
            Self::Tuple(arity) => 1 + arity,
            Self::Cons => 2,
        }
    }

    const fn tag(self) -> u64 {
        match self {
            Self::Tuple(_) => TAG_BOXED,
            Self::Cons => TAG_CONS,
        }
    }

    const fn field_start(self, start: usize) -> usize {
        match self {
            Self::Tuple(_) => start + 1,
            Self::Cons => start,
        }
    }

    const fn fields(self) -> usize {
        match self {
            Self::Tuple(arity) => arity,
            Self::Cons => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ObjectMeta {
    start: usize,
    kind: ObjectKind,
}

#[derive(Debug)]
struct Storage {
    words: Box<[u64]>,
    objects: Vec<ObjectMeta>,
    object_at: Vec<Option<usize>>,
    allocated: Vec<bool>,
    allocation_generation: Vec<u64>,
}

impl Storage {
    fn with_capacity(words: usize) -> Self {
        Self {
            words: vec![0; words].into_boxed_slice(),
            objects: Vec::new(),
            object_at: vec![None; words],
            allocated: Vec::new(),
            allocation_generation: Vec::new(),
        }
    }

    fn add_object(&mut self, start: usize, kind: ObjectKind) -> usize {
        assert!(start + kind.words() <= self.words.len());
        assert!(self.object_at[start].is_none());
        let id = self.objects.len();
        self.objects.push(ObjectMeta { start, kind });
        self.object_at[start] = Some(id);
        self.allocated.push(true);
        self.allocation_generation.push(1);
        if let ObjectKind::Tuple(arity) = kind {
            self.words[start] = tuple_header(arity);
        }
        id
    }

    fn push_copy(&mut self, kind: ObjectKind, source: &[u64]) -> (usize, usize) {
        let start = self
            .objects
            .last()
            .map_or(0, |meta| meta.start + meta.kind.words());
        assert_eq!(source.len(), kind.words());
        let id = self.add_object(start, kind);
        self.words[start..start + source.len()].copy_from_slice(source);
        (start, id)
    }

    fn object_id(&self, start: usize) -> usize {
        self.object_at
            .get(start)
            .and_then(|entry| *entry)
            .expect("execution word must point to an object start")
    }

    fn contains_pointer(&self, address: usize) -> bool {
        let start = self.words.as_ptr() as usize;
        let end = start + self.words.len() * size_of::<u64>();
        (start..end).contains(&address)
    }

    fn pointer_index(&self, address: usize) -> usize {
        assert!(self.contains_pointer(address));
        (address - self.words.as_ptr() as usize) / size_of::<u64>()
    }
}

#[derive(Debug)]
struct ShadowGraph {
    mode: AddressMode,
    old: Storage,
    young: Storage,
    literal_one: Storage,
    literal_two: Storage,
    fragment: Storage,
    roots: [u64; ROOT_SLOTS],
    young_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DecodedRef {
    space: Space,
    start: usize,
    tag: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RootTicket {
    space: Space,
    start: usize,
    words: usize,
    storage_generation: u64,
    allocation_generation: u64,
}

#[derive(Debug)]
struct StructuralBorrow<'a> {
    words: &'a [u64],
    ticket: RootTicket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreezeToken {
    young_generation: u64,
    scope_epoch: u64,
}

#[derive(Debug)]
struct CallFragmentOwner {
    words: Box<[u64]>,
}

#[derive(Debug)]
struct Marks {
    old: Vec<bool>,
    young: Vec<bool>,
    literal_one: Vec<bool>,
    literal_two: Vec<bool>,
    fragment: Vec<bool>,
}

impl Marks {
    fn new(graph: &ShadowGraph) -> Self {
        Self {
            old: vec![false; graph.old.objects.len()],
            young: vec![false; graph.young.objects.len()],
            literal_one: vec![false; graph.literal_one.objects.len()],
            literal_two: vec![false; graph.literal_two.objects.len()],
            fragment: vec![false; graph.fragment.objects.len()],
        }
    }

    fn get_mut(&mut self, space: Space, id: usize) -> &mut bool {
        match space {
            Space::Old => &mut self.old[id],
            Space::Young => &mut self.young[id],
            Space::LiteralOne => &mut self.literal_one[id],
            Space::LiteralTwo => &mut self.literal_two[id],
            Space::Fragment => &mut self.fragment[id],
        }
    }
}

fn tuple_header(arity: usize) -> u64 {
    (arity as u64) << TUPLE_ARITY_SHIFT | TUPLE_HEADER_TAG
}

fn tuple_arity(header: u64) -> usize {
    assert_eq!(header & TUPLE_HEADER_MASK, TUPLE_HEADER_TAG);
    (header >> TUPLE_ARITY_SHIFT) as usize
}

fn small(value: i64) -> u64 {
    ((value as u64) << 3) | TAG_SMALL
}

fn small_value(word: u64) -> i64 {
    (word as i64) >> 3
}

fn is_reference(word: u64) -> bool {
    let tag = word & TAG_MASK;
    (tag == TAG_BOXED || tag == TAG_CONS) && (word & !TAG_MASK) != 0
}

fn relative_ref(space: Space, start: usize, tag: u64) -> u64 {
    OFFSET_FLAG | ((space as u64) << SPACE_SHIFT) | ((start as u64) << 3) | tag
}

fn pointer_ref(storage: &Storage, start: usize, tag: u64) -> u64 {
    let address = storage.words[start..].as_ptr() as u64;
    debug_assert_eq!(address & TAG_MASK, 0);
    address | tag
}

impl ShadowGraph {
    fn storage(&self, space: Space) -> &Storage {
        match space {
            Space::Old => &self.old,
            Space::Young => &self.young,
            Space::LiteralOne => &self.literal_one,
            Space::LiteralTwo => &self.literal_two,
            Space::Fragment => &self.fragment,
        }
    }

    fn encode_ref(&self, space: Space, start: usize, tag: u64) -> u64 {
        if self.mode == AddressMode::Hybrid && space.is_process() {
            pointer_ref(self.storage(space), start, tag)
        } else {
            relative_ref(space, start, tag)
        }
    }

    fn decode_ref(&self, word: u64) -> DecodedRef {
        decode_ref_parts(word, self.mode, &self.old, &self.young)
    }

    fn object(&self, decoded: DecodedRef) -> (&Storage, usize, ObjectMeta) {
        let storage = self.storage(decoded.space);
        let id = storage.object_id(decoded.start);
        assert!(storage.allocated[id], "reference reached a swept object");
        let meta = storage.objects[id];
        assert_eq!(meta.kind.tag(), decoded.tag);
        (storage, id, meta)
    }
}

fn decode_ref_parts(word: u64, mode: AddressMode, old: &Storage, young: &Storage) -> DecodedRef {
    assert!(is_reference(word));
    let tag = word & TAG_MASK;
    if word & OFFSET_FLAG != 0 {
        let space = Space::from_bits((word & SPACE_MASK) >> SPACE_SHIFT);
        let start = ((word & OFFSET_INDEX_MASK) >> 3) as usize;
        return DecodedRef { space, start, tag };
    }
    assert_eq!(mode, AddressMode::Hybrid);
    let address = (word & !TAG_MASK) as usize;
    if old.contains_pointer(address) {
        DecodedRef {
            space: Space::Old,
            start: old.pointer_index(address),
            tag,
        }
    } else if young.contains_pointer(address) {
        DecodedRef {
            space: Space::Young,
            start: young.pointer_index(address),
            tag,
        }
    } else {
        panic!("hybrid process pointer is outside both process generations");
    }
}

fn build_graph(
    candidate: CollectorRootCandidate,
    fragment_work: &mut FreezeFragmentWork,
    borrow_work: &mut BorrowWork,
) -> ShadowGraph {
    let mut old = Storage::with_capacity(OLD_WORDS);
    old.add_object(OLD_P1_START, ObjectKind::Tuple(2));

    let mut young = Storage::with_capacity(YOUNG_RETAINED_WORDS);
    young.add_object(YOUNG_P0_START, ObjectKind::Tuple(5));
    young.add_object(YOUNG_P2_START, ObjectKind::Tuple(2));
    for index in 0..LIVE_LIST_LEN {
        young.add_object(YOUNG_LIST_START + index * 2, ObjectKind::Cons);
    }
    for index in 0..DEAD_LIST_LEN {
        young.add_object(YOUNG_DEAD_LIST_START + index * 2, ObjectKind::Cons);
    }
    let call_id = young.add_object(YOUNG_CALL_START, ObjectKind::Tuple(2));

    let mut literal_one = Storage::with_capacity(LITERAL_ONE_WORDS);
    literal_one.add_object(0, ObjectKind::Tuple(4));
    let mut literal_two = Storage::with_capacity(LITERAL_TWO_WORDS);
    literal_two.add_object(0, ObjectKind::Tuple(3));

    let mut fragment = Storage::with_capacity(FRAGMENT_RETAINED_WORDS);
    fragment.add_object(FRAGMENT_ROOT_START, ObjectKind::Tuple(2));
    for index in 0..LIVE_LIST_LEN {
        fragment.add_object(FRAGMENT_LIST_START + index * 2, ObjectKind::Cons);
    }

    let mut graph = ShadowGraph {
        mode: candidate.address_mode(),
        old,
        young,
        literal_one,
        literal_two,
        fragment,
        roots: [NIL_WORD; ROOT_SLOTS],
        young_generation: 1,
    };

    graph.young.words[YOUNG_P0_START + 1] = graph.encode_ref(Space::Old, OLD_P1_START, TAG_BOXED);
    graph.young.words[YOUNG_P0_START + 2] =
        graph.encode_ref(Space::Young, YOUNG_P2_START, TAG_BOXED);
    graph.young.words[YOUNG_P0_START + 3] = graph.encode_ref(Space::LiteralOne, 0, TAG_BOXED);
    graph.young.words[YOUNG_P0_START + 4] = graph.encode_ref(Space::LiteralTwo, 0, TAG_BOXED);
    graph.young.words[YOUNG_P0_START + 5] =
        graph.encode_ref(Space::Fragment, FRAGMENT_ROOT_START, TAG_BOXED);

    graph.old.words[OLD_P1_START + 1] = graph.encode_ref(Space::Young, YOUNG_LIST_START, TAG_CONS);
    graph.old.words[OLD_P1_START + 2] = small(11);
    graph.young.words[YOUNG_P2_START + 1] =
        graph.encode_ref(Space::Young, YOUNG_LIST_START + 8 * 2, TAG_CONS);
    graph.young.words[YOUNG_P2_START + 2] = small(22);

    for index in 0..LIVE_LIST_LEN {
        let start = YOUNG_LIST_START + index * 2;
        graph.young.words[start] = small(100 + index as i64);
        graph.young.words[start + 1] = if index + 1 == LIVE_LIST_LEN {
            NIL_WORD
        } else {
            graph.encode_ref(Space::Young, start + 2, TAG_CONS)
        };
    }
    for index in 0..DEAD_LIST_LEN {
        let start = YOUNG_DEAD_LIST_START + index * 2;
        graph.young.words[start] = small(900 + index as i64);
        graph.young.words[start + 1] = if index + 1 == DEAD_LIST_LEN {
            NIL_WORD
        } else {
            graph.encode_ref(Space::Young, start + 2, TAG_CONS)
        };
    }

    for index in 0..4 {
        graph.literal_one.words[1 + index] = small(1_000 + index as i64);
    }
    for index in 0..3 {
        graph.literal_two.words[1 + index] = small(2_000 + index as i64);
    }

    graph.fragment.words[FRAGMENT_ROOT_START + 1] =
        graph.encode_ref(Space::Fragment, FRAGMENT_LIST_START, TAG_CONS);
    graph.fragment.words[FRAGMENT_ROOT_START + 2] = small(3_000);
    for index in 0..LIVE_LIST_LEN {
        let start = FRAGMENT_LIST_START + index * 2;
        graph.fragment.words[start] = small(4_000 + index as i64);
        graph.fragment.words[start + 1] = if index + 1 == LIVE_LIST_LEN {
            NIL_WORD
        } else {
            graph.encode_ref(Space::Fragment, start + 2, TAG_CONS)
        };
    }

    graph.roots[0] = graph.encode_ref(Space::Young, YOUNG_P0_START, TAG_BOXED);
    graph.roots[1] = graph.encode_ref(Space::Old, OLD_P1_START, TAG_BOXED);
    graph.roots[2] = graph.encode_ref(Space::Young, YOUNG_P2_START, TAG_BOXED);
    graph.roots[3] = graph.encode_ref(Space::Young, YOUNG_LIST_START + 8 * 2, TAG_CONS);
    graph.roots[4] = graph.encode_ref(Space::LiteralOne, 0, TAG_BOXED);
    graph.roots[5] = graph.encode_ref(Space::LiteralTwo, 0, TAG_BOXED);
    graph.roots[6] = graph.encode_ref(Space::Fragment, FRAGMENT_ROOT_START, TAG_BOXED);
    graph.roots[7] = graph.encode_ref(Space::Fragment, FRAGMENT_LIST_START + 8 * 2, TAG_CONS);

    if candidate == CollectorRootCandidate::MovingFreezeCallFragment {
        graph.young.allocated[call_id] = false;
        prepare_call_fragment(&mut graph, fragment_work, borrow_work);
    } else {
        graph.young.words[YOUNG_CALL_START] = tuple_header(2);
        graph.young.words[YOUNG_CALL_START + 1] = small(7_001);
        graph.young.words[YOUNG_CALL_START + 2] = small(7_002);
        graph.roots[8] = graph.encode_ref(Space::Young, YOUNG_CALL_START, TAG_BOXED);
        fragment_work.direct_process_words_allocated = 3;
    }

    graph
}

fn prepare_call_fragment(
    graph: &mut ShadowGraph,
    work: &mut FreezeFragmentWork,
    borrow_work: &mut BorrowWork,
) {
    let ticket = ticket_for_decoded(
        graph,
        DecodedRef {
            space: Space::Young,
            start: YOUNG_P2_START,
            tag: TAG_BOXED,
        },
    );
    let range = YOUNG_P2_START..YOUNG_P2_START + 3;
    let borrowed = StructuralBorrow {
        words: &graph.young.words[range.clone()],
        ticket,
    };
    let before = [borrowed.words[0], borrowed.words[1], borrowed.words[2]];
    let freeze = FreezeToken {
        young_generation: graph.young_generation,
        scope_epoch: 1,
    };

    work.freeze_scopes = 1;
    assert!(validate_ticket(graph, borrowed.ticket).is_ok());
    record_borrow_validation(borrow_work, borrowed.words.len());
    work.collection_requests_deferred = 1;
    work.call_fragments_allocated = 1;
    work.call_fragment_words_allocated = 3;
    let call_fragment = CallFragmentOwner {
        words: vec![tuple_header(2), small(7_001), small(7_002)].into_boxed_slice(),
    };
    assert_eq!(freeze.young_generation, graph.young_generation);
    assert_eq!(freeze.scope_epoch, 1);
    assert!(validate_ticket(graph, borrowed.ticket).is_ok());
    assert_eq!(borrowed.words, before.as_slice());
    record_borrow_validation(borrow_work, borrowed.words.len());

    work.thaw_events = 1;
    work.call_fragment_words_integrated = 3;
    graph.young.words[YOUNG_CALL_START..YOUNG_CALL_START + 3].copy_from_slice(&call_fragment.words);
    let call_id = graph.young.object_id(YOUNG_CALL_START);
    graph.young.allocated[call_id] = true;
    graph.roots[8] = graph.encode_ref(Space::Young, YOUNG_CALL_START, TAG_BOXED);
    work.call_fragment_roots_installed = 1;
    work.call_fragments_retired = 1;
}

fn storage_generation(graph: &ShadowGraph, space: Space) -> u64 {
    match space {
        Space::Young => graph.young_generation,
        Space::Old | Space::LiteralOne | Space::LiteralTwo | Space::Fragment => 1,
    }
}

fn ticket_for_decoded(graph: &ShadowGraph, decoded: DecodedRef) -> RootTicket {
    let storage = graph.storage(decoded.space);
    let id = storage.object_id(decoded.start);
    let meta = storage.objects[id];
    RootTicket {
        space: decoded.space,
        start: decoded.start,
        words: meta.kind.words(),
        storage_generation: storage_generation(graph, decoded.space),
        allocation_generation: storage.allocation_generation[id],
    }
}

fn validate_ticket(graph: &ShadowGraph, ticket: RootTicket) -> Result<(), TicketError> {
    if storage_generation(graph, ticket.space) != ticket.storage_generation {
        return Err(TicketError::Generation);
    }
    let storage = graph.storage(ticket.space);
    let Some(id) = storage.object_at.get(ticket.start).and_then(|entry| *entry) else {
        return Err(TicketError::SweptObject);
    };
    if !storage.allocated[id]
        || storage.allocation_generation[id] != ticket.allocation_generation
        || storage.objects[id].kind.words() != ticket.words
    {
        return Err(TicketError::SweptObject);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketError {
    Generation,
    SweptObject,
}

fn tuple_field(graph: &ShadowGraph, tuple: u64, field: usize) -> u64 {
    let decoded = graph.decode_ref(tuple);
    assert_eq!(decoded.tag, TAG_BOXED);
    let (storage, _, meta) = graph.object(decoded);
    let ObjectKind::Tuple(arity) = meta.kind else {
        panic!("boxed tournament word must name a tuple");
    };
    assert!(field < arity);
    assert_eq!(tuple_arity(storage.words[meta.start]), arity);
    storage.words[meta.start + 1 + field]
}

fn list_tail(graph: &ShadowGraph, mut list: u64, count: usize) -> u64 {
    for _ in 0..count {
        let decoded = graph.decode_ref(list);
        assert_eq!(decoded.tag, TAG_CONS);
        let (storage, _, meta) = graph.object(decoded);
        list = storage.words[meta.start + 1];
    }
    list
}

fn sharing(graph: &ShadowGraph) -> SharingConservation {
    let root = graph.roots[0];
    let p1 = tuple_field(graph, root, 0);
    let p2 = tuple_field(graph, root, 1);
    let literal_one = tuple_field(graph, root, 2);
    let literal_two = tuple_field(graph, root, 3);
    let fragment = tuple_field(graph, root, 4);
    let fragment_list = tuple_field(graph, fragment, 0);
    let aliases = [
        p1 == graph.roots[1],
        p2 == graph.roots[2],
        tuple_field(graph, p2, 0) == graph.roots[3],
        literal_one == graph.roots[4],
        literal_two == graph.roots[5],
        fragment == graph.roots[6],
        list_tail(graph, fragment_list, 8) == graph.roots[7],
    ];
    let literal_one_space = graph.decode_ref(literal_one).space;
    let literal_two_space = graph.decode_ref(literal_two).space;
    SharingConservation {
        alias_pairs: aliases.into_iter().filter(|value| *value).count() as u64,
        distinct_literal_generations: literal_one_space == Space::LiteralOne
            && literal_two_space == Space::LiteralTwo,
        fragment_interior_alias: aliases[6],
    }
}

fn fold_value(graph: &ShadowGraph, word: u64) -> ValueFold {
    match word & TAG_MASK {
        TAG_SMALL => {
            let value = small_value(word);
            ValueFold {
                checksum: value,
                ordered_digest: mix(0x91e1_0da5_c79e_7b1d, value as u64),
                small_values: 1,
            }
        }
        TAG_BOXED | TAG_CONS if is_reference(word) => {
            let decoded = graph.decode_ref(word);
            let (storage, _, meta) = graph.object(decoded);
            let mut result = ValueFold {
                checksum: 0,
                ordered_digest: match meta.kind {
                    ObjectKind::Tuple(arity) => mix(0x7475_706c_6500_0000, arity as u64),
                    ObjectKind::Cons => 0x636f_6e73_0000_0002,
                },
                small_values: 0,
            };
            let first = meta.kind.field_start(meta.start);
            for index in 0..meta.kind.fields() {
                let child = fold_value(graph, storage.words[first + index]);
                result.checksum += child.checksum;
                result.small_values += child.small_values;
                result.ordered_digest =
                    mix(result.ordered_digest, child.ordered_digest ^ index as u64);
            }
            result
        }
        _ if word == NIL_WORD => ValueFold {
            checksum: 0,
            ordered_digest: 0x6e69_6c00_0000_0000,
            small_values: 0,
        },
        _ => panic!("collector tournament encountered an invalid execution word"),
    }
}

fn mix(seed: u64, value: u64) -> u64 {
    seed.rotate_left(11)
        .wrapping_mul(0x9e37_79b1_85eb_ca87)
        .wrapping_add(value ^ 0xa076_1d64_78bd_642f)
}

fn root_values(graph: &ShadowGraph) -> RootValues {
    RootValues {
        roots: core::array::from_fn(|index| fold_value(graph, graph.roots[index])),
    }
}

fn record_borrow_validation(work: &mut BorrowWork, words: usize) {
    work.extent_validations += 1;
    work.words_validated += words as u64;
}

fn validate_structural_borrow(graph: &ShadowGraph, ticket: RootTicket, work: &mut BorrowWork) {
    let storage = graph.storage(ticket.space);
    let borrowed = StructuralBorrow {
        words: &storage.words[ticket.start..ticket.start + ticket.words],
        ticket,
    };
    assert!(validate_ticket(graph, borrowed.ticket).is_ok());
    record_borrow_validation(work, borrowed.words.len());
}

fn forward_young(
    word: u64,
    old_young: &Storage,
    new_young: &mut Storage,
    forwarding: &mut [usize],
    queue: &mut VecDeque<usize>,
    work: &mut GenerationalWork,
) -> u64 {
    let address = (word & !TAG_MASK) as usize;
    let start = old_young.pointer_index(address);
    let old_id = old_young.object_id(start);
    work.forwarding_probes += 1;
    let new_start = if forwarding[old_id] != usize::MAX {
        work.forwarding_hits += 1;
        forwarding[old_id]
    } else {
        let meta = old_young.objects[old_id];
        assert!(old_young.allocated[old_id]);
        let source = &old_young.words[meta.start..meta.start + meta.kind.words()];
        let (new_start, new_id) = new_young.push_copy(meta.kind, source);
        forwarding[old_id] = new_start;
        queue.push_back(new_id);
        work.forwarding_inserts += 1;
        work.young_objects_copied += 1;
        work.young_words_copied += meta.kind.words() as u64;
        new_start
    };
    pointer_ref(new_young, new_start, word & TAG_MASK)
}

fn trace_external(graph: &ShadowGraph, seeds: Vec<u64>, graph_work: &mut GraphWork) {
    let mut marks = Marks::new(graph);
    let mut queue: VecDeque<u64> = seeds.into();
    while let Some(word) = queue.pop_front() {
        let decoded = graph.decode_ref(word);
        assert!(!decoded.space.is_process());
        let storage = graph.storage(decoded.space);
        let id = storage.object_id(decoded.start);
        graph_work.external_mark_probes += 1;
        if *marks.get_mut(decoded.space, id) {
            graph_work.external_mark_hits += 1;
            continue;
        }
        *marks.get_mut(decoded.space, id) = true;
        let meta = storage.objects[id];
        graph_work.external_objects_traced += 1;
        graph_work.external_words_traced += meta.kind.words() as u64;
        graph_work.external_fields_scanned += meta.kind.fields() as u64;
        match decoded.space {
            Space::LiteralOne | Space::LiteralTwo => {
                graph_work.literal_generations_traced += 1;
                graph_work.literal_words_traced += meta.kind.words() as u64;
            }
            Space::Fragment => {
                graph_work.fragment_words_traced += meta.kind.words() as u64;
            }
            Space::Old | Space::Young => unreachable!(),
        }
        let first = meta.kind.field_start(meta.start);
        for index in 0..meta.kind.fields() {
            let field = storage.words[first + index];
            if is_reference(field) {
                graph_work.external_reference_fields_scanned += 1;
                queue.push_back(field);
            }
        }
    }
}

fn collect_moving(
    graph: &mut ShadowGraph,
    graph_work: &mut GraphWork,
    root_work: &mut RootWork,
    work: &mut GenerationalWork,
) {
    work.minor_collections = 1;
    work.old_to_young_barrier_writes = 1;
    work.old_objects_preserved = 1;
    work.old_words_preserved = OLD_WORDS as u64;
    graph_work.process_objects_traced = 1;
    graph_work.process_words_live = OLD_WORDS as u64;

    let old_young = core::mem::replace(&mut graph.young, Storage::with_capacity(YOUNG_LIVE_WORDS));
    let mut new_young = Storage::with_capacity(YOUNG_LIVE_WORDS);
    let mut forwarding = vec![usize::MAX; old_young.objects.len()];
    let mut queue = VecDeque::new();
    let mut external_seeds = Vec::new();

    for root in &mut graph.roots {
        root_work.slots_scanned += 1;
        let decoded = decode_ref_parts(*root, graph.mode, &graph.old, &old_young);
        match decoded.space {
            Space::Young => {
                *root = forward_young(
                    *root,
                    &old_young,
                    &mut new_young,
                    &mut forwarding,
                    &mut queue,
                    work,
                );
                root_work.slots_rewritten += 1;
            }
            Space::LiteralOne | Space::LiteralTwo | Space::Fragment => {
                external_seeds.push(*root);
                root_work.slots_preserved += 1;
            }
            Space::Old => root_work.slots_preserved += 1,
        }
    }

    // The remembered edge is the only route to the first eight list cells.
    // Root slot 3 keeps the shared interior tail live, but cannot recover the
    // prefix. Omitting this scan therefore breaks the root-value conservation
    // check rather than merely changing a work counter.
    work.remembered_entries_scanned = 1;
    graph_work.process_fields_scanned += 1;
    graph_work.process_reference_fields_scanned += 1;
    let remembered = graph.old.words[OLD_P1_START + 1];
    graph.old.words[OLD_P1_START + 1] = forward_young(
        remembered,
        &old_young,
        &mut new_young,
        &mut forwarding,
        &mut queue,
        work,
    );
    work.remembered_edges_rewritten = 1;
    work.graph_reference_slots_rewritten += 1;

    while let Some(id) = queue.pop_front() {
        let meta = new_young.objects[id];
        graph_work.process_objects_traced += 1;
        graph_work.process_words_live += meta.kind.words() as u64;
        graph_work.process_fields_scanned += meta.kind.fields() as u64;
        let first = meta.kind.field_start(meta.start);
        for index in 0..meta.kind.fields() {
            let slot = first + index;
            let field = new_young.words[slot];
            if !is_reference(field) {
                continue;
            }
            graph_work.process_reference_fields_scanned += 1;
            let decoded = decode_ref_parts(field, graph.mode, &graph.old, &old_young);
            match decoded.space {
                Space::Young => {
                    new_young.words[slot] = forward_young(
                        field,
                        &old_young,
                        &mut new_young,
                        &mut forwarding,
                        &mut queue,
                        work,
                    );
                    work.graph_reference_slots_rewritten += 1;
                }
                Space::Old => work.graph_reference_slots_preserved += 1,
                Space::LiteralOne | Space::LiteralTwo | Space::Fragment => {
                    external_seeds.push(field);
                    work.graph_reference_slots_preserved += 1;
                }
            }
        }
    }

    assert!(queue.is_empty());
    assert_eq!(work.young_objects_copied, YOUNG_LIVE_OBJECTS as u64);
    assert_eq!(work.young_words_copied, YOUNG_LIVE_WORDS as u64);
    work.survivor_words = work.young_words_copied;
    work.young_words_promoted = 0;
    graph.young = new_young;
    graph.young_generation += 1;

    trace_external(graph, external_seeds, graph_work);
}

fn trace_mark_graph(
    graph: &ShadowGraph,
    graph_work: &mut GraphWork,
    mark_work: &mut MarkSweepWork,
) -> Marks {
    let mut marks = Marks::new(graph);
    let mut queue: VecDeque<u64> = graph.roots.into();
    while let Some(word) = queue.pop_front() {
        let decoded = graph.decode_ref(word);
        let storage = graph.storage(decoded.space);
        let id = storage.object_id(decoded.start);
        assert!(storage.allocated[id]);
        mark_work.mark_probes += 1;
        if *marks.get_mut(decoded.space, id) {
            mark_work.mark_hits += 1;
            continue;
        }
        *marks.get_mut(decoded.space, id) = true;
        mark_work.mark_inserts += 1;
        let meta = storage.objects[id];
        let fields = meta.kind.fields();
        let first = meta.kind.field_start(meta.start);
        if decoded.space.is_process() {
            graph_work.process_objects_traced += 1;
            graph_work.process_words_live += meta.kind.words() as u64;
            graph_work.process_fields_scanned += fields as u64;
        } else {
            graph_work.external_objects_traced += 1;
            graph_work.external_words_traced += meta.kind.words() as u64;
            graph_work.external_fields_scanned += fields as u64;
            match decoded.space {
                Space::LiteralOne | Space::LiteralTwo => {
                    graph_work.literal_generations_traced += 1;
                    graph_work.literal_words_traced += meta.kind.words() as u64;
                }
                Space::Fragment => {
                    graph_work.fragment_words_traced += meta.kind.words() as u64;
                }
                Space::Old | Space::Young => unreachable!(),
            }
        }
        for index in 0..fields {
            let field = storage.words[first + index];
            if is_reference(field) {
                if decoded.space.is_process() {
                    graph_work.process_reference_fields_scanned += 1;
                } else {
                    graph_work.external_reference_fields_scanned += 1;
                }
                queue.push_back(field);
            }
        }
    }
    marks
}

fn collect_nonmoving_with_borrow(
    graph: &mut ShadowGraph,
    graph_work: &mut GraphWork,
    root_work: &mut RootWork,
    mark_work: &mut MarkSweepWork,
    borrow_work: &mut BorrowWork,
    ticket: RootTicket,
) {
    let range = YOUNG_P2_START..YOUNG_P2_START + 3;
    let borrowed = StructuralBorrow {
        words: &graph.young.words[range.clone()],
        ticket,
    };
    let address = borrowed.words.as_ptr();
    let before = [borrowed.words[0], borrowed.words[1], borrowed.words[2]];
    assert!(validate_ticket(graph, borrowed.ticket).is_ok());
    record_borrow_validation(borrow_work, borrowed.words.len());

    mark_work.collections = 1;
    mark_work.pages_scanned = 2;
    mark_work.mark_bitmap_bits = MARK_BITMAP_BITS as u64;
    mark_work.mark_bitmap_bytes = mark_bitmap_bytes(graph) as u64;
    root_work.slots_scanned = ROOT_SLOTS as u64;
    root_work.slots_preserved = ROOT_SLOTS as u64;
    let marks = trace_mark_graph(graph, graph_work, mark_work);

    let mut previous_end = None;
    for (id, meta) in graph.young.objects.iter().copied().enumerate() {
        if graph.young.allocated[id] && !marks.young[id] {
            graph.young.allocated[id] = false;
            mark_work.objects_swept += 1;
            mark_work.words_reclaimed += meta.kind.words() as u64;
            if previous_end != Some(meta.start) {
                mark_work.coalesced_holes += 1;
            }
            previous_end = Some(meta.start + meta.kind.words());
        }
    }

    assert_eq!(borrowed.words.as_ptr(), address);
    assert_eq!(borrowed.words, before.as_slice());
    assert!(validate_ticket(graph, borrowed.ticket).is_ok());
    record_borrow_validation(borrow_work, borrowed.words.len());
    borrow_work.survived_collection = 1;
    borrow_work.address_stability_checks = 1;
}

fn mark_bitmap_bytes(graph: &ShadowGraph) -> usize {
    [
        graph.old.objects.len(),
        graph.young.objects.len(),
        graph.literal_one.objects.len(),
        graph.literal_two.objects.len(),
        graph.fragment.objects.len(),
    ]
    .into_iter()
    .map(|bits| bits.div_ceil(8))
    .sum()
}

fn record_stale_check(graph: &ShadowGraph, ticket: RootTicket, work: &mut StaleRootWork) {
    work.checks += 1;
    match validate_ticket(graph, ticket) {
        Ok(()) => work.accepted += 1,
        Err(TicketError::Generation) => {
            work.rejected += 1;
            work.generation_rejections += 1;
        }
        Err(TicketError::SweptObject) => {
            work.rejected += 1;
            work.swept_object_rejections += 1;
        }
    }
}

fn collector_memory(candidate: CollectorRootCandidate) -> CollectorMemory {
    let moving = candidate.is_moving();
    let mark_bytes = if moving { 0 } else { 15 };
    CollectorMemory {
        execution_word_bytes: size_of::<u64>() as u64,
        root_slot_bytes: (ROOT_SLOTS * size_of::<u64>()) as u64,
        borrowed_extent_bytes: (3 * size_of::<u64>()) as u64,
        root_ticket_inline_bytes: size_of::<RootTicket>() as u64,
        structural_borrow_inline_bytes: size_of::<StructuralBorrow<'static>>() as u64,
        freeze_token_inline_bytes: if candidate == CollectorRootCandidate::MovingFreezeCallFragment
        {
            size_of::<FreezeToken>() as u64
        } else {
            0
        },
        call_fragment_owner_inline_bytes: if candidate
            == CollectorRootCandidate::MovingFreezeCallFragment
        {
            size_of::<CallFragmentOwner>() as u64
        } else {
            0
        },
        initial_live_payload_bytes: (TOTAL_LIVE_WORDS * size_of::<u64>()) as u64,
        initial_retained_storage_bytes: (INITIAL_RETAINED_WORDS * size_of::<u64>()) as u64,
        initial_process_live_bytes: (PROCESS_LIVE_WORDS * size_of::<u64>()) as u64,
        initial_process_retained_bytes: (PROCESS_RETAINED_WORDS * size_of::<u64>()) as u64,
        initial_process_free_bytes: (PROCESS_FREE_WORDS * size_of::<u64>()) as u64,
        old_page_live_bytes: (OLD_WORDS * size_of::<u64>()) as u64,
        old_page_retained_bytes: (OLD_WORDS * size_of::<u64>()) as u64,
        young_page_live_bytes: (YOUNG_LIVE_WORDS * size_of::<u64>()) as u64,
        initial_young_page_retained_bytes: (YOUNG_RETAINED_WORDS * size_of::<u64>()) as u64,
        initial_young_page_free_bytes: (PROCESS_FREE_WORDS * size_of::<u64>()) as u64,
        final_young_page_retained_bytes: if moving {
            (YOUNG_LIVE_WORDS * size_of::<u64>()) as u64
        } else {
            (YOUNG_RETAINED_WORDS * size_of::<u64>()) as u64
        },
        final_young_page_free_bytes: if moving {
            0
        } else {
            (PROCESS_FREE_WORDS * size_of::<u64>()) as u64
        },
        literal_retained_bytes: (LITERAL_WORDS * size_of::<u64>()) as u64,
        fragment_live_bytes: (FRAGMENT_LIVE_WORDS * size_of::<u64>()) as u64,
        fragment_retained_bytes: (FRAGMENT_RETAINED_WORDS * size_of::<u64>()) as u64,
        fragment_slack_bytes: (FRAGMENT_SLACK_WORDS * size_of::<u64>()) as u64,
        peak_retained_storage_bytes: if moving {
            (MOVING_PEAK_RETAINED_WORDS * size_of::<u64>()) as u64
        } else {
            (INITIAL_RETAINED_WORDS * size_of::<u64>()) as u64
        },
        final_retained_storage_bytes: if moving {
            (MOVING_FINAL_RETAINED_WORDS * size_of::<u64>()) as u64
        } else {
            (INITIAL_RETAINED_WORDS * size_of::<u64>()) as u64
        },
        final_process_retained_bytes: if moving {
            (PROCESS_LIVE_WORDS * size_of::<u64>()) as u64
        } else {
            (PROCESS_RETAINED_WORDS * size_of::<u64>()) as u64
        },
        final_process_free_bytes: if moving {
            0
        } else {
            (PROCESS_FREE_WORDS * size_of::<u64>()) as u64
        },
        final_process_holes: u64::from(!moving),
        mark_metadata_bytes: mark_bytes,
        forwarding_metadata_bytes: if moving {
            (YOUNG_TOTAL_OBJECTS * size_of::<usize>()) as u64
        } else {
            0
        },
        transient_call_fragment_bytes: if candidate
            == CollectorRootCandidate::MovingFreezeCallFragment
        {
            (3 * size_of::<u64>()) as u64
        } else {
            0
        },
    }
}

#[must_use]
pub fn collector_packet(candidate: CollectorRootCandidate) -> CollectorPacket {
    let mut freeze_fragment_work = FreezeFragmentWork::default();
    let mut borrow_work = BorrowWork::default();
    let mut graph = build_graph(candidate, &mut freeze_fragment_work, &mut borrow_work);
    let values_before = root_values(&graph);
    let sharing_before = sharing(&graph);

    let p2_word = tuple_field(&graph, graph.roots[0], 1);
    let live_ticket = ticket_for_decoded(&graph, graph.decode_ref(p2_word));
    let dead_word = graph.encode_ref(Space::Young, YOUNG_DEAD_LIST_START, TAG_CONS);
    let dead_ticket = ticket_for_decoded(&graph, graph.decode_ref(dead_word));

    let mut graph_work = GraphWork::default();
    let mut root_work = RootWork::default();
    let mut generational_work = GenerationalWork::default();
    let mut mark_sweep_work = MarkSweepWork::default();

    if candidate.is_moving() {
        if candidate == CollectorRootCandidate::MovingRewritableSlots {
            validate_structural_borrow(&graph, live_ticket, &mut borrow_work);
        }
        borrow_work.released_before_collection = 1;
        collect_moving(
            &mut graph,
            &mut graph_work,
            &mut root_work,
            &mut generational_work,
        );
        let new_p2 = tuple_field(&graph, graph.roots[0], 1);
        let new_ticket = ticket_for_decoded(&graph, graph.decode_ref(new_p2));
        validate_structural_borrow(&graph, new_ticket, &mut borrow_work);
    } else {
        collect_nonmoving_with_borrow(
            &mut graph,
            &mut graph_work,
            &mut root_work,
            &mut mark_sweep_work,
            &mut borrow_work,
            live_ticket,
        );
    }

    let mut stale_root_work = StaleRootWork::default();
    record_stale_check(&graph, live_ticket, &mut stale_root_work);
    record_stale_check(&graph, dead_ticket, &mut stale_root_work);

    let packet = CollectorPacket {
        candidate,
        logical_shape: LogicalShape::COMMON,
        graph_work,
        root_work,
        generational_work,
        mark_sweep_work,
        borrow_work,
        freeze_fragment_work,
        stale_root_work,
        memory: collector_memory(candidate),
        values_before,
        values_after: root_values(&graph),
        sharing_before,
        sharing_after: sharing(&graph),
    };
    assert!(packet.conserves());
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_candidate_conserves_values_sharing_roots_and_owner_provenance() {
        for candidate in CollectorRootCandidate::ALL {
            let packet = collector_packet(candidate);
            assert!(packet.conserves(), "{}", candidate.name());
            assert_eq!(packet.values_before, packet.values_after);
            assert_eq!(packet.sharing_before.alias_pairs, 7);
            assert_eq!(packet.sharing_after.alias_pairs, 7);
            assert!(packet.sharing_after.distinct_literal_generations);
            assert!(packet.sharing_after.fragment_interior_alias);
        }
    }

    #[test]
    fn moving_candidates_exercise_a_real_remembered_old_to_young_edge() {
        for candidate in [
            CollectorRootCandidate::MovingRewritableSlots,
            CollectorRootCandidate::MovingFreezeCallFragment,
        ] {
            let packet = collector_packet(candidate);
            assert_eq!(packet.generational_work.old_to_young_barrier_writes, 1);
            assert_eq!(packet.generational_work.remembered_entries_scanned, 1);
            assert_eq!(packet.generational_work.remembered_edges_rewritten, 1);
            assert_eq!(packet.generational_work.young_objects_copied, 35);
            assert_eq!(packet.generational_work.young_words_copied, 76);
            assert_eq!(packet.generational_work.young_words_promoted, 0);
            assert_eq!(packet.root_work.slots_rewritten, 4);
            assert_eq!(packet.stale_root_work.generation_rejections, 2);
        }
    }

    #[test]
    fn nonmoving_candidates_retain_pages_but_reclaim_one_reusable_hole() {
        for candidate in [
            CollectorRootCandidate::NonmovingHybridBorrow,
            CollectorRootCandidate::NonmovingSafeBorrow,
        ] {
            let packet = collector_packet(candidate);
            assert_eq!(packet.mark_sweep_work.mark_bitmap_bits, 87);
            assert_eq!(packet.mark_sweep_work.mark_bitmap_bytes, 15);
            assert_eq!(packet.mark_sweep_work.objects_swept, 16);
            assert_eq!(packet.mark_sweep_work.words_reclaimed, 32);
            assert_eq!(packet.mark_sweep_work.coalesced_holes, 1);
            assert_eq!(packet.memory.final_process_free_bytes, 256);
            assert_eq!(packet.borrow_work.survived_collection, 1);
            assert_eq!(packet.borrow_work.address_stability_failures, 0);
            assert_eq!(packet.stale_root_work.swept_object_rejections, 1);
        }
    }

    #[test]
    fn freeze_candidate_diverts_and_integrates_one_exact_call_fragment() {
        let packet = collector_packet(CollectorRootCandidate::MovingFreezeCallFragment);
        let work = packet.freeze_fragment_work;
        assert_eq!(work.freeze_scopes, 1);
        assert_eq!(work.collection_requests_deferred, 1);
        assert_eq!(work.call_fragments_allocated, 1);
        assert_eq!(work.call_fragment_words_allocated, 3);
        assert_eq!(work.call_fragment_words_integrated, 3);
        assert_eq!(work.call_fragment_roots_installed, 1);
        assert_eq!(work.call_fragments_retired, 1);
        assert_eq!(work.thaw_events, 1);
        assert_eq!(work.direct_process_words_allocated, 0);
    }

    #[test]
    fn storage_and_forwarding_counters_are_exact() {
        let moving = collector_packet(CollectorRootCandidate::MovingRewritableSlots);
        assert_eq!(moving.generational_work.forwarding_probes, 38);
        assert_eq!(moving.generational_work.forwarding_inserts, 35);
        assert_eq!(moving.generational_work.forwarding_hits, 3);
        assert_eq!(moving.memory.initial_live_payload_bytes, 1_240);
        assert_eq!(moving.memory.initial_retained_storage_bytes, 5_056);
        assert_eq!(moving.memory.peak_retained_storage_bytes, 5_664);
        assert_eq!(moving.memory.final_retained_storage_bytes, 4_800);
        assert_eq!(moving.memory.fragment_slack_bytes, 3_560);
        assert_eq!(moving.memory.root_ticket_inline_bytes, 40);
        assert_eq!(moving.memory.structural_borrow_inline_bytes, 56);

        let nonmoving = collector_packet(CollectorRootCandidate::NonmovingSafeBorrow);
        assert_eq!(nonmoving.mark_sweep_work.mark_probes, 79);
        assert_eq!(nonmoving.mark_sweep_work.mark_inserts, 71);
        assert_eq!(nonmoving.mark_sweep_work.mark_hits, 8);
        assert_eq!(nonmoving.memory.final_retained_storage_bytes, 5_056);

        let freeze = collector_packet(CollectorRootCandidate::MovingFreezeCallFragment);
        assert_eq!(freeze.memory.freeze_token_inline_bytes, 16);
        assert_eq!(freeze.memory.call_fragment_owner_inline_bytes, 16);
    }
}
