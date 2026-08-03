//! Repeated-collection, hole-reuse, and public-authority follow-on packet.

use core::marker::PhantomData;
use core::mem::size_of;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use crate::fragment_tournament::{CollectorCallFragmentPacket, collector_call_fragment_packet};

const WORD_BYTES: usize = size_of::<u64>();
const MOVING_CYCLES: usize = 4;
const ROOT_SLOTS: usize = 4;
const OLD_ANCHORS: usize = 12;
const OBJECT_WORDS: usize = 2;
const LONG_LIVED_OBJECTS: usize = 4;
const MEDIUM_LIVED_OBJECTS: usize = 4;
const MUTATION_CHAINS: usize = 12;
const MUTATION_CHAIN_OBJECTS: usize = 2;
const PAGE_WORDS: usize = 64;
const INITIAL_PAGES: usize = 4;
const PAGE_OBJECT_WORDS: usize = 8;
const PAGE_OBJECTS: usize = PAGE_WORDS / PAGE_OBJECT_WORDS;
const POST_SWEEP_REQUESTS: [usize; 6] = [24, 16, 8, 24, 16, 8];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectorWorkload {
    SparseClustered,
    BalancedAlternating,
    DenseScattered,
}

impl CollectorWorkload {
    pub const ALL: [Self; 3] = [
        Self::SparseClustered,
        Self::BalancedAlternating,
        Self::DenseScattered,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SparseClustered => "sparse_clustered",
            Self::BalancedAlternating => "balanced_alternating",
            Self::DenseScattered => "dense_scattered",
        }
    }

    const fn remembered_edges(self) -> usize {
        match self {
            Self::SparseClustered => 1,
            Self::BalancedAlternating => 4,
            Self::DenseScattered => 12,
        }
    }

    const fn page_slot_is_live(self, slot: usize) -> bool {
        match self {
            Self::SparseClustered => slot < 2,
            Self::BalancedAlternating => slot.is_multiple_of(2),
            Self::DenseScattered => slot != 1 && slot != 6,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MovingRootWork {
    pub slots_scanned: u64,
    pub slots_rewritten: u64,
    pub slots_preserved: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MovingCollectionWork {
    pub minor_collections: u64,
    pub source_objects_visited: u64,
    pub source_words_visited: u64,
    pub fields_scanned: u64,
    pub reference_fields_scanned: u64,
    pub forwarding_probes: u64,
    pub forwarding_inserts: u64,
    pub forwarding_hits: u64,
    pub objects_copied: u64,
    pub words_copied: u64,
    pub promotion_age_checks: u64,
    pub objects_promoted: u64,
    pub words_promoted: u64,
    pub young_objects_reclaimed: u64,
    pub young_words_reclaimed: u64,
    pub graph_references_rewritten: u64,
    pub graph_references_preserved: u64,
    pub barrier_writes: u64,
    pub remembered_entries_scanned: u64,
    pub remembered_edges_rewritten: u64,
    pub remembered_edges_preserved: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovingMemory {
    pub execution_word_bytes: u64,
    pub root_slot_bytes: u64,
    pub initial_payload_bytes: u64,
    pub peak_payload_bytes: u64,
    pub final_live_payload_bytes: u64,
    pub final_retained_payload_bytes: u64,
    pub final_retained_slack_bytes: u64,
    pub final_old_payload_bytes: u64,
    pub final_young_payload_bytes: u64,
    pub peak_modeled_forwarding_slot_bytes: u64,
    pub forwarding_structure_overhead_available: bool,
    pub allocator_metadata_available: bool,
    pub locality_cost_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovingFollowonPacket {
    pub workload: CollectorWorkload,
    pub promotion_age: u8,
    pub cycles: u64,
    pub mutation_edges_per_cycle: u64,
    pub logical_objects_allocated: u64,
    pub logical_words_allocated: u64,
    pub root_work: MovingRootWork,
    pub work: MovingCollectionWork,
    pub memory: MovingMemory,
    pub semantic_checks: u64,
    pub semantic_failures: u64,
    pub final_semantic_digest: u64,
}

impl MovingFollowonPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.cycles == MOVING_CYCLES as u64
            && self.root_work.slots_scanned
                == self.root_work.slots_rewritten + self.root_work.slots_preserved
            && self.work.forwarding_probes
                == self.work.forwarding_inserts + self.work.forwarding_hits
            && self.work.forwarding_inserts == self.work.objects_copied
            && self.work.words_copied == self.work.objects_copied * OBJECT_WORDS as u64
            && self.work.promotion_age_checks == self.work.objects_copied
            && self.work.words_promoted == self.work.objects_promoted * OBJECT_WORDS as u64
            && self.work.barrier_writes == self.mutation_edges_per_cycle * self.cycles
            && self.work.remembered_entries_scanned == self.work.barrier_writes
            && self.memory.final_retained_payload_bytes
                == self.memory.final_live_payload_bytes + self.memory.final_retained_slack_bytes
            && self.semantic_checks == self.cycles
            && self.semantic_failures == 0
            && !self.memory.forwarding_structure_overhead_available
            && !self.memory.allocator_metadata_available
            && !self.memory.locality_cost_available
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NonmovingWork {
    pub collections: u64,
    pub root_slots_scanned: u64,
    pub root_slots_rewritten: u64,
    pub mark_probes: u64,
    pub mark_inserts: u64,
    pub mark_hits: u64,
    pub objects_visited: u64,
    pub words_visited: u64,
    pub fields_scanned: u64,
    pub sweep_objects_visited: u64,
    pub objects_swept: u64,
    pub words_reclaimed: u64,
    pub initial_coalesced_holes: u64,
    pub allocation_requests: u64,
    pub allocation_words: u64,
    pub hole_search_probes: u64,
    pub hole_reuses: u64,
    pub hole_words_reused: u64,
    pub hole_exact_fits: u64,
    pub hole_splits: u64,
    pub pages_added: u64,
    pub new_page_allocation_words: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonmovingMemory {
    pub execution_word_bytes: u64,
    pub root_slot_bytes: u64,
    pub initial_pages: u64,
    pub final_pages: u64,
    pub page_words: u64,
    pub initial_live_payload_bytes: u64,
    pub initial_retained_payload_bytes: u64,
    pub peak_payload_bytes: u64,
    pub final_live_payload_bytes: u64,
    pub final_retained_payload_bytes: u64,
    pub final_free_payload_bytes: u64,
    pub mark_bitmap_bytes: u64,
    pub initial_page_metadata_bytes: u64,
    pub final_page_metadata_bytes: u64,
    pub peak_hole_metadata_bytes: u64,
    pub final_holes: u64,
    pub allocator_metadata_available: bool,
    pub locality_cost_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonmovingFollowonPacket {
    pub workload: CollectorWorkload,
    pub live_density_numerator: u64,
    pub live_density_denominator: u64,
    pub work: NonmovingWork,
    pub memory: NonmovingMemory,
    pub aliases_preserved: u64,
    pub semantic_digest_before: u64,
    pub semantic_digest_after_sweep: u64,
    pub allocation_digest: u64,
}

impl NonmovingFollowonPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.work.collections == 1
            && self.work.root_slots_rewritten == 0
            && self.work.mark_probes == self.work.mark_inserts + self.work.mark_hits
            && self.work.allocation_requests == POST_SWEEP_REQUESTS.len() as u64
            && self.work.allocation_words == POST_SWEEP_REQUESTS.iter().sum::<usize>() as u64
            && self.work.hole_reuses + self.work.pages_added == self.work.allocation_requests
            && self.work.hole_words_reused + self.work.new_page_allocation_words
                == self.work.allocation_words
            && self.memory.root_slot_bytes
                == self.work.root_slots_scanned * self.memory.execution_word_bytes
            && self.memory.final_retained_payload_bytes
                == self.memory.final_live_payload_bytes + self.memory.final_free_payload_bytes
            && self.semantic_digest_before == self.semantic_digest_after_sweep
            && self.aliases_preserved == INITIAL_PAGES as u64
            && !self.memory.allocator_metadata_available
            && !self.memory.locality_cost_available
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallFragmentFollowonPacket {
    pub roots_built: u64,
    pub roots_integrated: u64,
    pub built_words: u64,
    pub integrated_words: u64,
    pub references_swizzled: u64,
    pub root_offsets_rewritten: u64,
    pub cross_root_alias_relations: u64,
    pub source_copy_passes: u64,
    pub source_words_copied: u64,
    pub fragment_bytes_attached: u64,
    pub manifest_entries_transferred: u64,
    pub manifest_release_attempts: u64,
    pub manifest_release_successes: u64,
    pub duplicate_manifest_releases: u64,
    pub binary_releases: u64,
    pub resource_releases: u64,
    pub literal_releases: u64,
    pub authority_transitions: u64,
    pub stale_authority_checks: u64,
    pub stale_authority_rejections: u64,
    pub semantic_observations_preserved: bool,
    pub provenance_digest_before: u64,
    pub provenance_digest_after: u64,
    pub peak_payload_bytes: u64,
    pub receiver_retained_payload_bytes: u64,
    pub manifest_metadata_bytes: u64,
}

impl CallFragmentFollowonPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.roots_built == 3
            && self.roots_integrated == self.roots_built
            && self.root_offsets_rewritten == self.roots_built
            && self.integrated_words < self.built_words
            && self.cross_root_alias_relations == 7
            && self.source_copy_passes == 0
            && self.source_words_copied == 0
            && self.manifest_entries_transferred == 3
            && self.manifest_release_attempts == self.manifest_release_successes
            && self.manifest_release_successes == 3
            && self.duplicate_manifest_releases == 0
            && self.binary_releases == 1
            && self.resource_releases == 1
            && self.literal_releases == 1
            && self.authority_transitions == 4
            && self.stale_authority_checks == self.stale_authority_rejections
            && self.semantic_observations_preserved
            && self.provenance_digest_before == self.provenance_digest_after
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorFollowonPacket {
    pub moving: Vec<MovingFollowonPacket>,
    pub nonmoving: Vec<NonmovingFollowonPacket>,
    pub call_fragment: CallFragmentFollowonPacket,
    pub generated_code_root_dependency: &'static str,
}

impl CollectorFollowonPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.moving.len() == CollectorWorkload::ALL.len() * 3
            && self.nonmoving.len() == CollectorWorkload::ALL.len()
            && self.moving.iter().all(MovingFollowonPacket::conserves)
            && self
                .nonmoving
                .iter()
                .all(NonmovingFollowonPacket::conserves)
            && self.call_fragment.conserves()
            && self.generated_code_root_dependency == "RA-6"
    }
}

fn call_fragment_summary(raw: CollectorCallFragmentPacket) -> CallFragmentFollowonPacket {
    let authority_transitions = raw.authority.mutable_to_unique
        + raw.authority.unique_to_attached
        + raw.authority.attached_to_integrated
        + raw.authority.integrated_to_retired;
    let provenance_digest_before = raw
        .values_before
        .iter()
        .fold(0_u64, |digest, value| mix(digest, value.provenance_digest));
    let provenance_digest_after = raw
        .values_after
        .iter()
        .fold(0_u64, |digest, value| mix(digest, value.provenance_digest));
    assert!(raw.conserves());
    CallFragmentFollowonPacket {
        roots_built: raw.roots_built,
        roots_integrated: raw.roots_integrated,
        built_words: raw.built_words,
        integrated_words: raw.integrated_words,
        references_swizzled: raw.integrated_references_swizzled,
        root_offsets_rewritten: raw.root_offsets_rewritten,
        cross_root_alias_relations: raw.cross_root_alias_relations,
        source_copy_passes: raw.construction.source_copy_passes,
        source_words_copied: raw.construction.source_words_copied,
        fragment_bytes_attached: raw.delivery.fragment_bytes_attached,
        manifest_entries_transferred: raw.manifest_entries_transferred,
        manifest_release_attempts: raw.releases.release_attempts,
        manifest_release_successes: raw.releases.release_successes,
        duplicate_manifest_releases: raw.releases.duplicate_release_attempts,
        binary_releases: raw.releases.binary_releases,
        resource_releases: raw.releases.resource_releases,
        literal_releases: raw.releases.literal_releases,
        authority_transitions,
        stale_authority_checks: raw.authority.stale_owner_checks,
        stale_authority_rejections: raw.authority.stale_owner_rejections,
        semantic_observations_preserved: raw.values_before == raw.values_after,
        provenance_digest_before,
        provenance_digest_after,
        peak_payload_bytes: raw.peak_payload_bytes,
        receiver_retained_payload_bytes: raw.receiver_retained_payload_bytes,
        manifest_metadata_bytes: raw.manifest_metadata_bytes,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MovingRef {
    id: u32,
    incarnation: u32,
}

#[derive(Debug, Clone)]
struct MovingObject {
    reference: MovingRef,
    age: u8,
    child: Option<MovingRef>,
    value: u64,
}

#[derive(Debug)]
struct MovingHeap {
    next_id: u32,
    old: BTreeMap<u32, MovingObject>,
    young: BTreeMap<u32, MovingObject>,
    roots: [Option<MovingRef>; ROOT_SLOTS],
    anchors: [Option<MovingRef>; OLD_ANCHORS],
    remembered: Vec<usize>,
    logical_objects_allocated: u64,
    peak_payload_words: usize,
    peak_forwarding_slots: usize,
}

impl MovingHeap {
    fn new() -> Self {
        Self {
            next_id: 1,
            old: BTreeMap::new(),
            young: BTreeMap::new(),
            roots: [None; ROOT_SLOTS],
            anchors: [None; OLD_ANCHORS],
            remembered: Vec::new(),
            logical_objects_allocated: 0,
            peak_payload_words: OLD_ANCHORS * OBJECT_WORDS,
            peak_forwarding_slots: 0,
        }
    }

    fn allocate_chain(&mut self, objects: usize) -> Vec<MovingRef> {
        let mut child = None;
        let mut reversed = Vec::with_capacity(objects);
        for _ in 0..objects {
            let reference = MovingRef {
                id: self.next_id,
                incarnation: 1,
            };
            self.next_id += 1;
            self.young.insert(
                reference.id,
                MovingObject {
                    reference,
                    age: 0,
                    child,
                    value: u64::from(reference.id) * 17 + 5,
                },
            );
            self.logical_objects_allocated += 1;
            reversed.push(reference);
            child = Some(reference);
        }
        reversed.reverse();
        self.record_retained_peak(0);
        reversed
    }

    fn install_mutations(
        &mut self,
        workload: CollectorWorkload,
        heads: &[MovingRef],
        work: &mut MovingCollectionWork,
    ) {
        self.anchors.fill(None);
        self.remembered.clear();
        for (index, head) in heads
            .iter()
            .copied()
            .take(workload.remembered_edges())
            .enumerate()
        {
            self.anchors[index] = Some(head);
            self.remembered.push(index);
            work.barrier_writes += 1;
        }
        self.roots[3] = Some(heads[0]);
    }

    fn object(&self, reference: MovingRef) -> &MovingObject {
        let object = self
            .young
            .get(&reference.id)
            .or_else(|| self.old.get(&reference.id))
            .expect("moving reference names a retained object");
        assert_eq!(object.reference, reference);
        object
    }

    fn retained_words(&self) -> usize {
        (self.old.len() + self.young.len() + OLD_ANCHORS) * OBJECT_WORDS
    }

    fn record_retained_peak(&mut self, transient_words: usize) {
        self.peak_payload_words = self
            .peak_payload_words
            .max(self.retained_words() + transient_words);
    }

    fn semantic_digest(&self) -> u64 {
        let mut digest = 0x6d6f_7669_6e67_0001_u64;
        let mut queue = VecDeque::new();
        for (index, root) in self.roots.iter().copied().enumerate() {
            digest = mix(digest, index as u64);
            if let Some(reference) = root {
                digest = mix(digest, u64::from(reference.id));
                queue.push_back(reference);
            }
        }
        for (index, edge) in self.anchors.iter().copied().enumerate() {
            digest = mix(digest, (index as u64) << 32);
            if let Some(reference) = edge {
                digest = mix(digest, u64::from(reference.id));
                queue.push_back(reference);
            }
        }
        let mut seen = BTreeSet::new();
        while let Some(reference) = queue.pop_front() {
            if !seen.insert(reference.id) {
                continue;
            }
            let object = self.object(reference);
            digest = mix(digest, u64::from(reference.id));
            digest = mix(digest, object.value);
            if let Some(child) = object.child {
                queue.push_back(child);
            }
        }
        digest
    }

    fn live_words(&self) -> usize {
        let mut queue = self
            .roots
            .iter()
            .chain(&self.anchors)
            .filter_map(|root| *root)
            .collect::<VecDeque<_>>();
        let mut seen = BTreeSet::new();
        while let Some(reference) = queue.pop_front() {
            if !seen.insert(reference.id) {
                continue;
            }
            if let Some(child) = self.object(reference).child {
                queue.push_back(child);
            }
        }
        (seen.len() + OLD_ANCHORS) * OBJECT_WORDS
    }

    fn collect(
        &mut self,
        promotion_age: u8,
        root_work: &mut MovingRootWork,
        work: &mut MovingCollectionWork,
    ) {
        work.minor_collections += 1;
        let from_young = core::mem::take(&mut self.young);
        let fromspace_payload_words =
            (self.old.len() + OLD_ANCHORS + from_young.len()) * OBJECT_WORDS;
        self.peak_forwarding_slots = self.peak_forwarding_slots.max(from_young.len());
        let mut to_young = BTreeMap::new();
        let mut to_old = BTreeMap::new();
        let mut forwarding = BTreeMap::new();
        let mut queue = VecDeque::new();

        for root in &mut self.roots {
            root_work.slots_scanned += 1;
            match *root {
                Some(reference) if from_young.contains_key(&reference.id) => {
                    *root = Some(forward(
                        reference,
                        promotion_age,
                        &from_young,
                        &self.old,
                        &mut to_young,
                        &mut to_old,
                        &mut forwarding,
                        &mut queue,
                        work,
                    ));
                    root_work.slots_rewritten += 1;
                }
                _ => root_work.slots_preserved += 1,
            }
        }

        work.remembered_entries_scanned += self.remembered.len() as u64;
        for index in self.remembered.iter().copied() {
            let reference = self.anchors[index].expect("remembered edge is present");
            if from_young.contains_key(&reference.id) {
                self.anchors[index] = Some(forward(
                    reference,
                    promotion_age,
                    &from_young,
                    &self.old,
                    &mut to_young,
                    &mut to_old,
                    &mut forwarding,
                    &mut queue,
                    work,
                ));
                work.remembered_edges_rewritten += 1;
            } else {
                work.remembered_edges_preserved += 1;
            }
        }

        while let Some((id, promoted)) = queue.pop_front() {
            let child = if promoted {
                to_old[&id].child
            } else {
                to_young[&id].child
            };
            work.source_objects_visited += 1;
            work.source_words_visited += OBJECT_WORDS as u64;
            work.fields_scanned += 1;
            let rewritten_child = child.map(|reference| {
                work.reference_fields_scanned += 1;
                if from_young.contains_key(&reference.id) {
                    work.graph_references_rewritten += 1;
                    forward(
                        reference,
                        promotion_age,
                        &from_young,
                        &self.old,
                        &mut to_young,
                        &mut to_old,
                        &mut forwarding,
                        &mut queue,
                        work,
                    )
                } else {
                    work.graph_references_preserved += 1;
                    reference
                }
            });
            if promoted {
                to_old.get_mut(&id).expect("promoted object exists").child = rewritten_child;
            } else {
                to_young.get_mut(&id).expect("young survivor exists").child = rewritten_child;
            }
        }

        let reclaimed_objects = from_young.len() - forwarding.len();
        work.young_objects_reclaimed += reclaimed_objects as u64;
        work.young_words_reclaimed += (reclaimed_objects * OBJECT_WORDS) as u64;
        let transient_words = forwarding.len() * OBJECT_WORDS;
        self.peak_payload_words = self
            .peak_payload_words
            .max(fromspace_payload_words + transient_words);
        self.young = to_young;
        self.old.extend(to_old);
    }
}

#[allow(clippy::too_many_arguments)]
fn forward(
    reference: MovingRef,
    promotion_age: u8,
    from_young: &BTreeMap<u32, MovingObject>,
    old: &BTreeMap<u32, MovingObject>,
    to_young: &mut BTreeMap<u32, MovingObject>,
    to_old: &mut BTreeMap<u32, MovingObject>,
    forwarding: &mut BTreeMap<u32, MovingRef>,
    queue: &mut VecDeque<(u32, bool)>,
    work: &mut MovingCollectionWork,
) -> MovingRef {
    if let Some(object) = old.get(&reference.id) {
        assert_eq!(object.reference, reference);
        return reference;
    }
    let source = &from_young[&reference.id];
    assert_eq!(source.reference, reference);
    work.forwarding_probes += 1;
    if let Some(forwarded) = forwarding.get(&reference.id) {
        work.forwarding_hits += 1;
        return *forwarded;
    }

    let age = source.age + 1;
    let promoted = age >= promotion_age;
    let forwarded = MovingRef {
        id: source.reference.id,
        incarnation: source.reference.incarnation + 1,
    };
    let copied = MovingObject {
        reference: forwarded,
        age,
        child: source.child,
        value: source.value,
    };
    if promoted {
        to_old.insert(forwarded.id, copied);
        work.objects_promoted += 1;
        work.words_promoted += OBJECT_WORDS as u64;
    } else {
        to_young.insert(forwarded.id, copied);
    }
    forwarding.insert(reference.id, forwarded);
    queue.push_back((reference.id, promoted));
    work.forwarding_inserts += 1;
    work.objects_copied += 1;
    work.words_copied += OBJECT_WORDS as u64;
    work.promotion_age_checks += 1;
    forwarded
}

fn moving_packet(workload: CollectorWorkload, promotion_age: u8) -> MovingFollowonPacket {
    assert!((1..=3).contains(&promotion_age));
    let mut heap = MovingHeap::new();
    let long = heap.allocate_chain(LONG_LIVED_OBJECTS);
    let medium = heap.allocate_chain(MEDIUM_LIVED_OBJECTS);
    heap.roots[0] = Some(long[0]);
    heap.roots[1] = Some(long[2]);
    heap.roots[2] = Some(medium[0]);
    let mut initial_payload_words = 0;
    let mut root_work = MovingRootWork::default();
    let mut work = MovingCollectionWork::default();
    let mut semantic_checks = 0;
    let mut semantic_failures = 0;

    for cycle in 0..MOVING_CYCLES {
        if cycle == 2 {
            heap.roots[2] = None;
        }
        let mutation_heads = (0..MUTATION_CHAINS)
            .map(|_| heap.allocate_chain(MUTATION_CHAIN_OBJECTS)[0])
            .collect::<Vec<_>>();
        heap.install_mutations(workload, &mutation_heads, &mut work);
        if cycle == 0 {
            initial_payload_words = heap.retained_words();
        }
        let before = heap.semantic_digest();
        heap.collect(promotion_age, &mut root_work, &mut work);
        let after = heap.semantic_digest();
        semantic_checks += 1;
        semantic_failures += u64::from(before != after);
    }

    let final_retained_words = heap.retained_words();
    let final_live_words = heap.live_words();
    let packet = MovingFollowonPacket {
        workload,
        promotion_age,
        cycles: MOVING_CYCLES as u64,
        mutation_edges_per_cycle: workload.remembered_edges() as u64,
        logical_objects_allocated: heap.logical_objects_allocated,
        logical_words_allocated: heap.logical_objects_allocated * OBJECT_WORDS as u64,
        root_work,
        work,
        memory: MovingMemory {
            execution_word_bytes: WORD_BYTES as u64,
            root_slot_bytes: (ROOT_SLOTS * WORD_BYTES) as u64,
            initial_payload_bytes: (initial_payload_words * WORD_BYTES) as u64,
            peak_payload_bytes: (heap.peak_payload_words * WORD_BYTES) as u64,
            final_live_payload_bytes: (final_live_words * WORD_BYTES) as u64,
            final_retained_payload_bytes: (final_retained_words * WORD_BYTES) as u64,
            final_retained_slack_bytes: ((final_retained_words - final_live_words) * WORD_BYTES)
                as u64,
            final_old_payload_bytes: ((heap.old.len() + OLD_ANCHORS) * OBJECT_WORDS * WORD_BYTES)
                as u64,
            final_young_payload_bytes: (heap.young.len() * OBJECT_WORDS * WORD_BYTES) as u64,
            peak_modeled_forwarding_slot_bytes: (heap.peak_forwarding_slots * size_of::<usize>())
                as u64,
            forwarding_structure_overhead_available: false,
            allocator_metadata_available: false,
            locality_cost_available: false,
        },
        semantic_checks,
        semantic_failures,
        final_semantic_digest: heap.semantic_digest(),
    };
    assert!(packet.conserves());
    packet
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct PageDescriptor {
    base: u64,
    used_words: u32,
    capacity_words: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageObject {
    id: u32,
    page: usize,
    start: usize,
    words: usize,
    marked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hole {
    page: usize,
    start: usize,
    words: usize,
}

fn assert_nonmoving_extents_disjoint(
    objects: &[PageObject],
    allocations: &[Hole],
    holes: &[Hole],
    pages: usize,
) {
    let mut extents = objects
        .iter()
        .filter(|object| object.marked)
        .map(|object| (object.page, object.start, object.words))
        .chain(
            allocations
                .iter()
                .chain(holes)
                .map(|extent| (extent.page, extent.start, extent.words)),
        )
        .collect::<Vec<_>>();
    extents.sort_unstable();

    for &(page, start, words) in &extents {
        assert!(page < pages);
        assert!(words > 0);
        assert!(start + words <= PAGE_WORDS);
    }
    for (index, &(left_page, left_start, left_words)) in extents.iter().enumerate() {
        let left_end = left_start + left_words;
        for &(right_page, right_start, right_words) in &extents[index + 1..] {
            if left_page != right_page {
                continue;
            }
            let right_end = right_start + right_words;
            assert!(left_end <= right_start || right_end <= left_start);
        }
    }
}

fn page_semantic_digest(objects: &[PageObject], roots: &[u32]) -> u64 {
    let mut digest = 0x7061_6765_0000_0001_u64;
    for (index, id) in roots.iter().copied().enumerate() {
        let object = objects
            .iter()
            .find(|object| object.id == id)
            .expect("page root names an allocated object");
        digest = mix(digest, index as u64);
        digest = mix(digest, u64::from(object.id));
        digest = mix(digest, (object.page * PAGE_WORDS + object.start) as u64);
    }
    digest
}

fn coalesce_holes(mut holes: Vec<Hole>) -> Vec<Hole> {
    holes.sort_by_key(|hole| (hole.page, hole.start));
    let mut coalesced: Vec<Hole> = Vec::new();
    for hole in holes {
        if let Some(previous) = coalesced.last_mut()
            && previous.page == hole.page
            && previous.start + previous.words == hole.start
        {
            previous.words += hole.words;
            continue;
        }
        coalesced.push(hole);
    }
    coalesced
}

fn insert_hole(holes: &mut Vec<Hole>, hole: Hole) {
    let position = holes
        .binary_search_by_key(&(hole.page, hole.start), |entry| (entry.page, entry.start))
        .unwrap_or_else(|index| index);
    holes.insert(position, hole);
}

fn nonmoving_packet(workload: CollectorWorkload) -> NonmovingFollowonPacket {
    let mut objects = Vec::new();
    let mut roots = Vec::new();
    let mut next_id = 1_u32;
    let mut live_objects = 0;
    for page in 0..INITIAL_PAGES {
        let mut first_live = None;
        for slot in 0..PAGE_OBJECTS {
            let live = workload.page_slot_is_live(slot);
            let object = PageObject {
                id: next_id,
                page,
                start: slot * PAGE_OBJECT_WORDS,
                words: PAGE_OBJECT_WORDS,
                marked: false,
            };
            if live {
                roots.push(next_id);
                first_live.get_or_insert(next_id);
                live_objects += 1;
            }
            objects.push(object);
            next_id += 1;
        }
        roots.push(first_live.expect("every page profile retains an object"));
    }

    let semantic_before = page_semantic_digest(&objects, &roots);
    let mut work = NonmovingWork {
        collections: 1,
        root_slots_scanned: roots.len() as u64,
        sweep_objects_visited: objects.len() as u64,
        ..NonmovingWork::default()
    };
    let mut marked = BTreeSet::new();
    for id in &roots {
        work.mark_probes += 1;
        if !marked.insert(*id) {
            work.mark_hits += 1;
            continue;
        }
        work.mark_inserts += 1;
        let object = objects
            .iter_mut()
            .find(|object| object.id == *id)
            .expect("mark root names an object");
        object.marked = true;
        work.objects_visited += 1;
        work.words_visited += object.words as u64;
        work.fields_scanned += (object.words - 1) as u64;
    }

    let mut dead_holes = Vec::new();
    for object in &objects {
        if !object.marked {
            work.objects_swept += 1;
            work.words_reclaimed += object.words as u64;
            dead_holes.push(Hole {
                page: object.page,
                start: object.start,
                words: object.words,
            });
        }
    }
    let mut holes = coalesce_holes(dead_holes);
    work.initial_coalesced_holes = holes.len() as u64;
    let mut peak_holes = holes.len();
    let semantic_after_sweep = page_semantic_digest(&objects, &roots);
    let mut pages = INITIAL_PAGES;
    let mut allocations = Vec::with_capacity(POST_SWEEP_REQUESTS.len());
    let mut allocation_digest = 0x616c_6c6f_6300_0001_u64;

    for request in POST_SWEEP_REQUESTS {
        work.allocation_requests += 1;
        work.allocation_words += request as u64;
        let mut match_index = None;
        for (index, hole) in holes.iter().enumerate() {
            work.hole_search_probes += 1;
            if hole.words >= request {
                match_index = Some(index);
                break;
            }
        }
        let (page, start) = if let Some(index) = match_index {
            let hole = holes[index];
            work.hole_reuses += 1;
            work.hole_words_reused += request as u64;
            if hole.words == request {
                work.hole_exact_fits += 1;
                holes.remove(index);
            } else {
                work.hole_splits += 1;
                holes[index].start += request;
                holes[index].words -= request;
            }
            (hole.page, hole.start)
        } else {
            let page = pages;
            pages += 1;
            work.pages_added += 1;
            work.new_page_allocation_words += request as u64;
            if request < PAGE_WORDS {
                insert_hole(
                    &mut holes,
                    Hole {
                        page,
                        start: request,
                        words: PAGE_WORDS - request,
                    },
                );
            }
            (page, 0)
        };
        peak_holes = peak_holes.max(holes.len());
        allocations.push(Hole {
            page,
            start,
            words: request,
        });
        allocation_digest = mix(allocation_digest, request as u64);
        allocation_digest = mix(allocation_digest, (page * PAGE_WORDS + start) as u64);
    }

    let final_free_words = holes.iter().map(|hole| hole.words).sum::<usize>();
    let initial_live_words = live_objects * PAGE_OBJECT_WORDS;
    let allocation_words = POST_SWEEP_REQUESTS.iter().sum::<usize>();
    let final_live_words = initial_live_words + allocation_words;
    let retained_words = pages * PAGE_WORDS;
    assert_eq!(retained_words, final_live_words + final_free_words);
    assert_nonmoving_extents_disjoint(&objects, &allocations, &holes, pages);
    let packet = NonmovingFollowonPacket {
        workload,
        live_density_numerator: live_objects as u64,
        live_density_denominator: (INITIAL_PAGES * PAGE_OBJECTS) as u64,
        work,
        memory: NonmovingMemory {
            execution_word_bytes: WORD_BYTES as u64,
            root_slot_bytes: (roots.len() * WORD_BYTES) as u64,
            initial_pages: INITIAL_PAGES as u64,
            final_pages: pages as u64,
            page_words: PAGE_WORDS as u64,
            initial_live_payload_bytes: (initial_live_words * WORD_BYTES) as u64,
            initial_retained_payload_bytes: (INITIAL_PAGES * PAGE_WORDS * WORD_BYTES) as u64,
            peak_payload_bytes: (retained_words * WORD_BYTES) as u64,
            final_live_payload_bytes: (final_live_words * WORD_BYTES) as u64,
            final_retained_payload_bytes: (retained_words * WORD_BYTES) as u64,
            final_free_payload_bytes: (final_free_words * WORD_BYTES) as u64,
            mark_bitmap_bytes: (INITIAL_PAGES * PAGE_OBJECTS).div_ceil(8) as u64,
            initial_page_metadata_bytes: (INITIAL_PAGES * size_of::<PageDescriptor>()) as u64,
            final_page_metadata_bytes: (pages * size_of::<PageDescriptor>()) as u64,
            peak_hole_metadata_bytes: (peak_holes * size_of::<Hole>()) as u64,
            final_holes: holes.len() as u64,
            allocator_metadata_available: false,
            locality_cost_available: false,
        },
        aliases_preserved: INITIAL_PAGES as u64,
        semantic_digest_before: semantic_before,
        semantic_digest_after_sweep: semantic_after_sweep,
        allocation_digest,
    };
    assert!(packet.conserves());
    packet
}

#[must_use]
pub fn collector_followon_packet() -> CollectorFollowonPacket {
    let moving = CollectorWorkload::ALL
        .into_iter()
        .flat_map(|workload| {
            [1, 2, 3].map(move |promotion_age| moving_packet(workload, promotion_age))
        })
        .collect();
    let nonmoving = CollectorWorkload::ALL
        .into_iter()
        .map(nonmoving_packet)
        .collect();
    let packet = CollectorFollowonPacket {
        moving,
        nonmoving,
        call_fragment: call_fragment_summary(collector_call_fragment_packet()),
        generated_code_root_dependency: "RA-6",
    };
    assert!(packet.conserves());
    packet
}

fn mix(seed: u64, value: u64) -> u64 {
    seed.rotate_left(13)
        .wrapping_mul(0x9e37_79b1_85eb_ca87)
        .wrapping_add(value ^ 0xa076_1d64_78bd_642f)
}

pub enum ProcessOne {}

pub enum ProcessTwo {}

#[derive(Debug)]
pub struct ShadowRootOwner<P> {
    owner_id: u64,
    roots: Vec<Box<[u64]>>,
    collections: u64,
    _process: PhantomData<fn(P) -> P>,
}

/// A feature-gated public-root owner used only to prove the RA-1 authority.
///
/// DREAM's modeled suspension boundary accepts owned `Send + 'static` state.
/// A structural borrow does not satisfy that contract:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{
///     ProcessOne, ShadowRootOwner, suspend_owned,
/// };
///
/// let mut owner = ShadowRootOwner::<ProcessOne>::new(1, vec![vec![1, 2, 3]]);
/// let mut scope = owner.enter();
/// let borrowed = scope.borrow_root(0);
/// suspend_owned(borrowed);
/// ```
///
/// A structural borrow cannot escape its owner and call scope:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{
///     ProcessOne, ShadowRootOwner, StructuralRootBorrow,
/// };
///
/// fn escape<'a>() -> StructuralRootBorrow<'a, ProcessOne> {
///     let mut owner = ShadowRootOwner::new(1, vec![vec![1, 2, 3]]);
///     let mut scope = owner.enter();
///     scope.borrow_root(0)
/// }
/// ```
///
/// Mutation requires the exclusive root-scope capability and conflicts with a
/// live structural borrow:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{ProcessOne, ShadowRootOwner};
///
/// let mut owner = ShadowRootOwner::<ProcessOne>::new(1, vec![vec![1, 2, 3]]);
/// let mut scope = owner.enter();
/// let borrowed = scope.borrow_root(0);
/// scope.mutate_root(0, 0, 9);
/// drop(borrowed);
/// ```
///
/// Collection requires the same exclusive capability:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{ProcessOne, ShadowRootOwner};
///
/// let mut owner = ShadowRootOwner::<ProcessOne>::new(1, vec![vec![1, 2, 3]]);
/// let mut scope = owner.enter();
/// let borrowed = scope.borrow_root(0);
/// scope.collect();
/// drop(borrowed);
/// ```
///
/// A freeze scope is likewise call-scoped and cannot cross the owned
/// suspension boundary:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{
///     ProcessOne, ShadowRootOwner, suspend_owned,
/// };
///
/// let mut owner = ShadowRootOwner::<ProcessOne>::new(1, vec![vec![1, 2, 3]]);
/// let mut scope = owner.enter();
/// let frozen = scope.freeze();
/// suspend_owned(frozen);
/// ```
///
/// It cannot escape the call scope:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{FreezeScope, ProcessOne, ShadowRootOwner};
///
/// fn escape<'a>() -> FreezeScope<'a, 'a, ProcessOne> {
///     let mut owner = ShadowRootOwner::new(1, vec![vec![1, 2, 3]]);
///     let mut scope = owner.enter();
///     scope.freeze()
/// }
/// ```
///
/// Mutation and collection conflict with the freeze scope's exclusive borrow:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{ProcessOne, ShadowRootOwner};
///
/// let mut owner = ShadowRootOwner::<ProcessOne>::new(1, vec![vec![1, 2, 3]]);
/// let mut scope = owner.enter();
/// let frozen = scope.freeze();
/// scope.collect();
/// scope.mutate_root(0, 0, 9);
/// drop(frozen);
/// ```
///
/// Different bounded marker controls cannot be mixed at re-entry:
///
/// ```compile_fail
/// use dreamvm_term::collector_tournament::{
///     ProcessOne, ProcessTwo, ShadowRootOwner,
/// };
///
/// let mut first = ShadowRootOwner::<ProcessOne>::new(1, vec![vec![1]]);
/// let second = ShadowRootOwner::<ProcessTwo>::new(2, vec![vec![2]]);
/// let wrong = second.reentry_capability();
/// let mut scope = first.enter();
/// scope.reenter(&wrong);
/// ```
///
/// `ProcessOne` and `ProcessTwo` are tournament controls, not a proposal to
/// mint one nominal Rust type per runtime process. Owners with the same marker
/// still validate `owner_id` dynamically. Production additionally requires VM
/// identity, PID generation, directory generation, and owner epoch in that
/// dynamic capability.
impl<P> ShadowRootOwner<P> {
    #[must_use]
    pub fn new(owner_id: u64, roots: Vec<Vec<u64>>) -> Self {
        Self {
            owner_id,
            roots: roots.into_iter().map(Vec::into_boxed_slice).collect(),
            collections: 0,
            _process: PhantomData,
        }
    }

    #[must_use]
    pub fn enter(&mut self) -> RootScope<'_, P> {
        RootScope {
            owner: self,
            _not_send: PhantomData,
        }
    }

    #[must_use]
    pub fn reentry_capability(&self) -> ReentryCapability<P> {
        ReentryCapability {
            owner_id: self.owner_id,
            _process: PhantomData,
        }
    }
}

#[derive(Debug)]
pub struct RootScope<'owner, P> {
    owner: &'owner mut ShadowRootOwner<P>,
    _not_send: PhantomData<Rc<()>>,
}

impl<'owner, P> RootScope<'owner, P> {
    #[must_use]
    pub fn borrow_root(&mut self, index: usize) -> StructuralRootBorrow<'_, P> {
        StructuralRootBorrow {
            words: &self.owner.roots[index],
            _process: PhantomData,
            _not_send: PhantomData,
        }
    }

    pub fn mutate_root(&mut self, root: usize, word: usize, value: u64) {
        self.owner.roots[root][word] = value;
    }

    pub fn collect(&mut self) {
        self.owner.collections += 1;
    }

    #[must_use]
    pub fn freeze<'scope>(&'scope mut self) -> FreezeScope<'scope, 'owner, P> {
        FreezeScope {
            scope: self,
            _not_send: PhantomData,
        }
    }

    pub fn reenter(&mut self, capability: &ReentryCapability<P>) {
        assert_eq!(self.owner.owner_id, capability.owner_id);
    }
}

#[derive(Debug)]
pub struct StructuralRootBorrow<'scope, P> {
    words: &'scope [u64],
    _process: PhantomData<fn(P) -> P>,
    _not_send: PhantomData<Rc<()>>,
}

impl<P> StructuralRootBorrow<'_, P> {
    #[must_use]
    pub fn words(&self) -> &[u64] {
        self.words
    }
}

#[derive(Debug)]
pub struct FreezeScope<'scope, 'owner, P> {
    scope: &'scope mut RootScope<'owner, P>,
    _not_send: PhantomData<Rc<()>>,
}

impl<P> FreezeScope<'_, '_, P> {
    #[must_use]
    pub fn build_owned_result(&self, words: Vec<u64>) -> Vec<u64> {
        let _ = self.scope.owner.owner_id;
        words
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReentryCapability<P> {
    owner_id: u64,
    _process: PhantomData<fn(P) -> P>,
}

pub fn suspend_owned<T: Send + 'static>(owned: T) {
    drop(owned);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_matrix_conserves_and_exposes_promotion_tradeoffs() {
        let packet = collector_followon_packet();
        assert!(packet.conserves());
        for workload in CollectorWorkload::ALL {
            let rows = packet
                .moving
                .iter()
                .filter(|row| row.workload == workload)
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|row| row.conserves()));
            assert!(rows[0].work.words_copied < rows[1].work.words_copied);
            assert!(rows[1].work.words_copied < rows[2].work.words_copied);
            assert!(
                rows[0].memory.final_retained_slack_bytes
                    > rows[1].memory.final_retained_slack_bytes
            );
            assert!(
                rows[1].memory.final_retained_slack_bytes
                    > rows[2].memory.final_retained_slack_bytes
            );
        }
    }

    #[test]
    fn nonmoving_rows_reuse_real_holes_and_report_fragmentation() {
        let packet = collector_followon_packet();
        for row in &packet.nonmoving {
            assert!(row.conserves());
            assert!(row.work.hole_reuses > 0);
            assert!(row.work.hole_search_probes >= row.work.hole_reuses);
            assert_eq!(row.work.root_slots_rewritten, 0);
        }
        let sparse = &packet.nonmoving[0];
        let alternating = &packet.nonmoving[1];
        assert_eq!(sparse.work.pages_added, 0);
        assert!(alternating.work.pages_added > 0);
        assert!(alternating.work.hole_search_probes > sparse.work.hole_search_probes);
    }

    #[test]
    fn authority_allows_owned_suspend_and_exact_capability_reentry() {
        suspend_owned(vec![1_u64, 2, 3]);
        let mut owner = ShadowRootOwner::<ProcessOne>::new(7, vec![vec![1, 2, 3]]);
        let capability = owner.reentry_capability();
        let mut scope = owner.enter();
        assert_eq!(scope.borrow_root(0).words(), [1, 2, 3]);
        scope.reenter(&capability);
        {
            let frozen = scope.freeze();
            assert_eq!(frozen.build_owned_result(vec![4, 5]), [4, 5]);
        }
        scope.collect();
        scope.mutate_root(0, 1, 9);
        assert_eq!(scope.borrow_root(0).words(), [1, 9, 3]);
    }

    #[test]
    #[should_panic(expected = "assertion `left == right` failed")]
    fn same_marker_wrong_owner_reentry_rejects_dynamically() {
        let mut first = ShadowRootOwner::<ProcessOne>::new(7, vec![vec![1]]);
        let second = ShadowRootOwner::<ProcessOne>::new(8, vec![vec![2]]);
        let wrong = second.reentry_capability();
        first.enter().reenter(&wrong);
    }
}
