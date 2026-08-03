//! Shadow-only fragment construction, ownership, and retained-slack tournament.
//!
//! This module does not reuse or alter [`crate::Term`], a production mailbox,
//! or the production collector. It gives a small set of safe fragment layouts
//! the same logical graphs and exercises consuming owner transitions with
//! deterministic work and storage counters.

#![allow(missing_docs)]

use core::mem::size_of;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const WORD_BYTES: usize = size_of::<u64>();
const TAG_MASK: u64 = 0b111;
const TAG_REF: u64 = 0b000;
const TAG_SMALL: u64 = 0b001;
const TAG_ATOM: u64 = 0b010;
const TAG_EXTERNAL: u64 = 0b011;
const TAG_HEADER: u64 = 0b100;
const TAG_TEMP_REF: u64 = 0b101;
const REF_SEGMENT_SHIFT: u32 = 48;
const REF_OFFSET_SHIFT: u32 = 3;
const REF_OFFSET_MASK: u64 = (1_u64 << (REF_SEGMENT_SHIFT - REF_OFFSET_SHIFT)) - 1;
const VALUE_SHIFT: u32 = 3;
const INLINE_TINY_WORDS: usize = 12;
const CHUNK_WORDS: usize = 32;
const SLACK_CHUNK_WORDS: usize = 256;
const VM_ONE: VmId = VmId(1);
const VM_TWO: VmId = VmId(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VmId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MessageShape {
    Tiny,
    NormalShared,
    SlackHeavy,
}

impl MessageShape {
    pub const ALL: [Self; 3] = [Self::Tiny, Self::NormalShared, Self::SlackHeavy];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tiny => "tiny",
            Self::NormalShared => "normal_shared",
            Self::SlackHeavy => "slack_heavy",
        }
    }

    const fn ordinal(self) -> u64 {
        match self {
            Self::Tiny => 1,
            Self::NormalShared => 2,
            Self::SlackHeavy => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstructionCandidate {
    ExactOffset,
    ChunkedOffset,
    SealTimeSwizzled,
}

impl ConstructionCandidate {
    pub const ALL: [Self; 3] = [
        Self::ExactOffset,
        Self::ChunkedOffset,
        Self::SealTimeSwizzled,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ExactOffset => "exact_offset",
            Self::ChunkedOffset => "chunked_offset",
            Self::SealTimeSwizzled => "seal_time_swizzled",
        }
    }

    const fn ordinal(self) -> u64 {
        match self {
            Self::ExactOffset => 1,
            Self::ChunkedOffset => 2,
            Self::SealTimeSwizzled => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryCandidate {
    TinyInline,
    TinyAttached,
    NormalAttachedUnique,
    NormalAttachedShared,
    NormalDirectReceiver,
    NormalCrossVmBoundaryCopy,
    SlackAttachedRetain,
    SlackSegmentAdoption,
    SlackCollectorIntegration,
}

impl DeliveryCandidate {
    pub const ALL: [Self; 9] = [
        Self::TinyInline,
        Self::TinyAttached,
        Self::NormalAttachedUnique,
        Self::NormalAttachedShared,
        Self::NormalDirectReceiver,
        Self::NormalCrossVmBoundaryCopy,
        Self::SlackAttachedRetain,
        Self::SlackSegmentAdoption,
        Self::SlackCollectorIntegration,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TinyInline => "tiny_inline",
            Self::TinyAttached => "tiny_attached",
            Self::NormalAttachedUnique => "normal_attached_unique",
            Self::NormalAttachedShared => "normal_attached_shared",
            Self::NormalDirectReceiver => "normal_direct_receiver",
            Self::NormalCrossVmBoundaryCopy => "normal_cross_vm_boundary_copy",
            Self::SlackAttachedRetain => "slack_attached_retain",
            Self::SlackSegmentAdoption => "slack_segment_adoption",
            Self::SlackCollectorIntegration => "slack_collector_integration",
        }
    }

    #[must_use]
    pub const fn shape(self) -> MessageShape {
        match self {
            Self::TinyInline | Self::TinyAttached => MessageShape::Tiny,
            Self::NormalAttachedUnique
            | Self::NormalAttachedShared
            | Self::NormalDirectReceiver
            | Self::NormalCrossVmBoundaryCopy => MessageShape::NormalShared,
            Self::SlackAttachedRetain
            | Self::SlackSegmentAdoption
            | Self::SlackCollectorIntegration => MessageShape::SlackHeavy,
        }
    }

    #[must_use]
    pub const fn construction(self) -> ConstructionCandidate {
        match self {
            Self::SlackSegmentAdoption => ConstructionCandidate::ChunkedOffset,
            Self::TinyInline
            | Self::TinyAttached
            | Self::NormalAttachedUnique
            | Self::NormalAttachedShared
            | Self::NormalDirectReceiver
            | Self::NormalCrossVmBoundaryCopy
            | Self::SlackAttachedRetain
            | Self::SlackCollectorIntegration => ConstructionCandidate::ExactOffset,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestKind {
    Binary,
    Resource,
    Literal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceAuthority {
    SenderRetained,
    ConsumingBuilder,
    FreshUnpublished,
    FreshAliased,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AuthorityState {
    MutableBuilder,
    Unique,
    Shared,
    Attached,
    Integrated,
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(C)]
pub struct Location {
    pub offset: u32,
    pub segment: u16,
    reserved: u16,
}

impl Location {
    const fn new(segment: usize, offset: usize) -> Self {
        Self {
            offset: offset as u32,
            segment: segment as u16,
            reserved: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct ManifestMetadata {
    identity: u64,
    origin_vm: u32,
    generation: u16,
    segment: u8,
    kind: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct SegmentMetadata {
    owner_base: u64,
    used_words: u32,
    capacity_words: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct MessageMetadata {
    owner_id: u64,
    root: Location,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct ProcessAttachmentMetadata {
    owner_id: u64,
    root: Location,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct OwnerTicket {
    pub owner_id: u64,
    pub root: Location,
    pub generation: u32,
    pub vm: VmId,
    pub state: AuthorityState,
    reserved: [u8; 3],
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogicalShape {
    pub nodes: u64,
    pub fields: u64,
    pub words: u64,
    pub internal_references: u64,
    pub external_references: u64,
    pub manifest_entries: u64,
    pub live_manifest_entries_after_escape: u64,
    pub alias_relations: u64,
    pub escaped_words: u64,
    pub escaped_alias_relations: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConstructionWork {
    pub sizing_node_visits: u64,
    pub sizing_field_visits: u64,
    pub source_node_visits: u64,
    pub source_field_visits: u64,
    pub seal_node_visits: u64,
    pub seal_field_visits: u64,
    pub source_copy_passes: u64,
    pub source_words_copied: u64,
    pub payload_allocations: u64,
    pub payload_words_written: u64,
    pub temporary_words_retained: u64,
    pub seal_words_copied: u64,
    pub temporary_handles_written: u64,
    pub offset_references_written: u64,
    pub seal_swizzles: u64,
    pub root_offsets_written: u64,
    pub manifest_entries_recorded: u64,
    pub directed_edges_validated: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthorityWork {
    pub mutable_to_unique: u64,
    pub mutable_to_integrated: u64,
    pub mutable_to_retired: u64,
    pub unique_to_shared: u64,
    pub unique_to_attached: u64,
    pub unique_to_retired: u64,
    pub shared_to_attached: u64,
    pub attached_to_integrated: u64,
    pub attached_to_retired: u64,
    pub integrated_to_retired: u64,
    pub stale_owner_checks: u64,
    pub stale_owner_rejections: u64,
    pub vm_checks: u64,
    pub vm_accepts: u64,
    pub vm_rejections: u64,
    pub shared_integration_rejections: u64,
    pub direct_construction_accepts: u64,
    pub direct_sender_rejections: u64,
    pub direct_alias_rejections: u64,
    pub atomic_refcount_initializations: u64,
    pub atomic_refcount_increments: u64,
    pub atomic_refcount_decrements: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeliveryWork {
    pub message_envelopes_allocated: u64,
    pub receiver_allocations: u64,
    pub receiver_words_copied: u64,
    pub receiver_references_swizzled: u64,
    pub fragments_attached: u64,
    pub fragment_bytes_attached: u64,
    pub segments_adopted: u64,
    pub segments_retired: u64,
    pub words_integrated: u64,
    pub manifest_entries_transferred: u64,
    pub boundary_copy_words: u64,
    pub boundary_manifest_entries_acquired: u64,
    pub mailbox_roots_removed: u64,
    pub escaped_subterms_retained: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FragmentMemory {
    pub execution_word_bytes: u64,
    pub live_payload_bytes: u64,
    pub retained_payload_bytes: u64,
    pub retained_slack_bytes: u64,
    pub peak_payload_bytes: u64,
    pub segment_count: u64,
    pub segment_metadata_bytes: u64,
    pub root_offset_bytes: u64,
    pub manifest_metadata_bytes: u64,
    pub owner_ticket_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeliveryMemory {
    pub initial_live_bytes: u64,
    pub initial_retained_bytes: u64,
    pub initial_slack_bytes: u64,
    pub escaped_live_bytes: u64,
    pub escaped_retained_bytes: u64,
    pub escaped_slack_bytes: u64,
    pub final_receiver_retained_bytes: u64,
    pub final_receiver_slack_bytes: u64,
    pub peak_retained_bytes: u64,
    pub message_metadata_bytes: u64,
    pub process_metadata_bytes: u64,
    pub root_offset_bytes: u64,
    pub manifest_metadata_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticObservation {
    pub equality_digest: u64,
    pub ordering_digest: u64,
    pub hash_digest: u64,
    pub formatting_digest: u64,
    pub formatted_bytes: u64,
    pub nodes_visited: u64,
    pub fields_visited: u64,
    pub small_sum: i64,
    pub atoms_seen: u64,
    pub binaries_seen: u64,
    pub resources_seen: u64,
    pub literals_seen: u64,
    pub alias_relations: u64,
    pub provenance_digest: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReleaseSummary {
    pub manifest_entries: u64,
    pub release_attempts: u64,
    pub release_successes: u64,
    pub duplicate_release_attempts: u64,
    pub binary_releases: u64,
    pub resource_releases: u64,
    pub literal_releases: u64,
    pub live_entry_releases: u64,
    pub dead_entry_releases: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstructionPacket {
    pub shape: MessageShape,
    pub candidate: ConstructionCandidate,
    pub logical: LogicalShape,
    pub work: ConstructionWork,
    pub authority: AuthorityWork,
    pub memory: FragmentMemory,
    pub value: SemanticObservation,
    pub releases: ReleaseSummary,
    pub flat_word_identity_with_exact: bool,
    pub representation_independent_identity_words: u64,
}

impl ConstructionPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.work.source_copy_passes == 1
            && self.work.source_words_copied == self.logical.words
            && self.work.manifest_entries_recorded == self.logical.manifest_entries
            && self.work.root_offsets_written == 1
            && self.releases.manifest_entries == self.logical.manifest_entries
            && self.releases.release_successes == self.logical.manifest_entries
            && self.releases.release_attempts == self.logical.manifest_entries
            && self.releases.duplicate_release_attempts == 0
            && self.authority.stale_owner_checks == self.authority.stale_owner_rejections
            && self.value.alias_relations == self.logical.alias_relations
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryPacket {
    pub candidate: DeliveryCandidate,
    pub shape: MessageShape,
    pub construction: ConstructionCandidate,
    pub logical: LogicalShape,
    pub construction_work: ConstructionWork,
    pub authority: AuthorityWork,
    pub delivery: DeliveryWork,
    pub memory: DeliveryMemory,
    pub sender_before: SemanticObservation,
    pub sender_after: SemanticObservation,
    pub escaped_before: SemanticObservation,
    pub escaped_after: SemanticObservation,
    pub releases: ReleaseSummary,
    pub sender_observation_preserved: bool,
    pub destination_vm: VmId,
}

impl DeliveryPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.sender_observation_preserved
            && self.sender_before == self.sender_after
            && self.escaped_before == self.escaped_after
            && self.escaped_after.alias_relations == self.logical.escaped_alias_relations
            && self.authority.stale_owner_checks == self.authority.stale_owner_rejections
            && self.releases.release_attempts == self.releases.release_successes
            && self.releases.duplicate_release_attempts == 0
            && self.releases.binary_releases == self.releases.resource_releases
            && self.releases.resource_releases == self.releases.literal_releases
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailurePacket {
    pub entries_recorded: u64,
    pub authority: AuthorityWork,
    pub releases: ReleaseSummary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CollectorCallFragmentPacket {
    pub(super) roots_built: u64,
    pub(super) roots_integrated: u64,
    pub(super) built_words: u64,
    pub(super) integrated_words: u64,
    pub(super) integrated_references_swizzled: u64,
    pub(super) root_offsets_rewritten: u64,
    pub(super) manifest_entries_transferred: u64,
    pub(super) cross_root_alias_relations: u64,
    pub(super) construction: ConstructionWork,
    pub(super) authority: AuthorityWork,
    pub(super) delivery: DeliveryWork,
    pub(super) values_before: [SemanticObservation; 3],
    pub(super) values_after: [SemanticObservation; 3],
    pub(super) releases: ReleaseSummary,
    pub(super) peak_payload_bytes: u64,
    pub(super) receiver_retained_payload_bytes: u64,
    pub(super) manifest_metadata_bytes: u64,
}

impl CollectorCallFragmentPacket {
    #[must_use]
    pub(super) fn conserves(&self) -> bool {
        self.roots_built == 3
            && self.roots_integrated == self.roots_built
            && self.root_offsets_rewritten == self.roots_built
            && self.values_before == self.values_after
            && self.cross_root_alias_relations == 7
            && self.manifest_entries_transferred == 3
            && self.releases.release_attempts == self.releases.release_successes
            && self.releases.release_successes == 3
            && self.releases.duplicate_release_attempts == 0
            && self.releases.binary_releases == 1
            && self.releases.resource_releases == 1
            && self.releases.literal_releases == 1
            && self.authority.stale_owner_checks == self.authority.stale_owner_rejections
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Small(i64),
    Atom(u32),
    Node(usize),
    External(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalNode {
    group: u8,
    fields: Vec<Field>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ManifestSpec {
    identity: u64,
    kind: ManifestKind,
    origin_vm: VmId,
    generation: u16,
    live_after_escape: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogicalGraph {
    shape: MessageShape,
    root: usize,
    escape_root: usize,
    nodes: Vec<LogicalNode>,
    manifest: Vec<ManifestSpec>,
}

impl LogicalGraph {
    fn logical_shape(&self) -> LogicalShape {
        let fields = self
            .nodes
            .iter()
            .map(|node| node.fields.len())
            .sum::<usize>();
        let internal_references = self
            .nodes
            .iter()
            .flat_map(|node| &node.fields)
            .filter(|field| matches!(field, Field::Node(_)))
            .count();
        let external_references = self
            .nodes
            .iter()
            .flat_map(|node| &node.fields)
            .filter(|field| matches!(field, Field::External(_)))
            .count();
        let escaped = self.reachable_logical(self.escape_root);
        let escaped_words = escaped
            .iter()
            .map(|node| self.nodes[*node].fields.len() + 1)
            .sum::<usize>();
        LogicalShape {
            nodes: self.nodes.len() as u64,
            fields: fields as u64,
            words: (self.nodes.len() + fields) as u64,
            internal_references: internal_references as u64,
            external_references: external_references as u64,
            manifest_entries: self.manifest.len() as u64,
            live_manifest_entries_after_escape: self
                .manifest
                .iter()
                .filter(|entry| entry.live_after_escape)
                .count() as u64,
            alias_relations: self.logical_aliases(self.root),
            escaped_words: escaped_words as u64,
            escaped_alias_relations: self.logical_aliases(self.escape_root),
        }
    }

    fn reachable_logical(&self, root: usize) -> BTreeSet<usize> {
        let mut queue = VecDeque::from([root]);
        let mut seen = BTreeSet::new();
        while let Some(node) = queue.pop_front() {
            if !seen.insert(node) {
                continue;
            }
            for field in &self.nodes[node].fields {
                if let Field::Node(child) = field {
                    queue.push_back(*child);
                }
            }
        }
        seen
    }

    fn logical_aliases(&self, root: usize) -> u64 {
        let reachable = self.reachable_logical(root);
        let mut incoming = BTreeMap::<usize, u64>::new();
        for node in reachable {
            for field in &self.nodes[node].fields {
                if let Field::Node(child) = field {
                    *incoming.entry(*child).or_default() += 1;
                }
            }
        }
        incoming.values().map(|count| count.saturating_sub(1)).sum()
    }
}

fn manifest_triplet(base: u64, origin_vm: VmId, live: bool) -> [ManifestSpec; 3] {
    [
        ManifestSpec {
            identity: base,
            kind: ManifestKind::Binary,
            origin_vm,
            generation: 0,
            live_after_escape: live,
        },
        ManifestSpec {
            identity: base + 1,
            kind: ManifestKind::Resource,
            origin_vm,
            generation: 0,
            live_after_escape: live,
        },
        ManifestSpec {
            identity: base + 2,
            kind: ManifestKind::Literal,
            origin_vm,
            generation: 7,
            live_after_escape: live,
        },
    ]
}

fn tiny_graph(origin_vm: VmId) -> LogicalGraph {
    let manifest = manifest_triplet(10_000, origin_vm, true).to_vec();
    LogicalGraph {
        shape: MessageShape::Tiny,
        root: 0,
        escape_root: 0,
        nodes: vec![
            LogicalNode {
                group: 0,
                fields: vec![
                    Field::Node(1),
                    Field::Node(1),
                    Field::External(0),
                    Field::External(1),
                    Field::External(2),
                ],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Small(11), Field::Atom(17)],
            },
        ],
        manifest,
    }
}

fn normal_graph(origin_vm: VmId) -> LogicalGraph {
    let manifest = manifest_triplet(20_000, origin_vm, true).to_vec();
    let mut nodes = vec![
        LogicalNode {
            group: 0,
            fields: vec![
                Field::Node(1),
                Field::Node(2),
                Field::External(0),
                Field::External(1),
                Field::External(2),
            ],
        },
        LogicalNode {
            group: 0,
            fields: vec![Field::Node(3), Field::Node(7), Field::Atom(23)],
        },
        LogicalNode {
            group: 0,
            fields: vec![Field::Node(3), Field::Node(7), Field::Small(202)],
        },
    ];
    for index in 0..16 {
        let tail = if index == 15 {
            Field::Atom(0)
        } else {
            Field::Node(3 + index + 1)
        };
        nodes.push(LogicalNode {
            group: 0,
            fields: vec![Field::Small((index + 1) as i64), tail],
        });
    }
    LogicalGraph {
        shape: MessageShape::NormalShared,
        root: 0,
        escape_root: 0,
        nodes,
        manifest,
    }
}

fn collector_call_graph(origin_vm: VmId) -> LogicalGraph {
    let manifest = manifest_triplet(25_000, origin_vm, true).to_vec();
    LogicalGraph {
        shape: MessageShape::NormalShared,
        root: 0,
        escape_root: 1,
        nodes: vec![
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(1), Field::Node(2), Field::Node(3)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(4), Field::Node(5), Field::External(0)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(4), Field::Node(6), Field::External(1)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(4), Field::Node(6), Field::External(2)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(7), Field::Node(7), Field::Atom(31)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(4), Field::Small(501)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Node(4), Field::Node(7)],
            },
            LogicalNode {
                group: 0,
                fields: vec![Field::Small(777), Field::Atom(37)],
            },
        ],
        manifest,
    }
}

fn slack_graph(origin_vm: VmId) -> LogicalGraph {
    let mut manifest = manifest_triplet(30_000, origin_vm, true).to_vec();
    manifest.extend(manifest_triplet(40_000, origin_vm, false));
    let mut nodes = vec![
        LogicalNode {
            group: 0,
            fields: vec![
                Field::Node(1),
                Field::Node(1),
                Field::External(0),
                Field::External(1),
                Field::External(2),
            ],
        },
        LogicalNode {
            group: 0,
            fields: vec![Field::Small(41), Field::Atom(29)],
        },
        LogicalNode {
            group: 1,
            fields: vec![
                Field::Node(0),
                Field::Node(0),
                Field::Node(3),
                Field::External(3),
                Field::External(4),
                Field::External(5),
            ],
        },
    ];
    for index in 0..256 {
        let tail = if index == 255 {
            Field::Atom(0)
        } else {
            Field::Node(3 + index + 1)
        };
        nodes.push(LogicalNode {
            group: 1,
            fields: vec![Field::Small(1_000 + index as i64), tail],
        });
    }
    LogicalGraph {
        shape: MessageShape::SlackHeavy,
        root: 2,
        escape_root: 0,
        nodes,
        manifest,
    }
}

fn logical_graph(shape: MessageShape, origin_vm: VmId) -> LogicalGraph {
    match shape {
        MessageShape::Tiny => tiny_graph(origin_vm),
        MessageShape::NormalShared => normal_graph(origin_vm),
        MessageShape::SlackHeavy => slack_graph(origin_vm),
    }
}

#[derive(Debug)]
struct ReleaseProbe {
    spec: ManifestSpec,
    released: AtomicBool,
    attempts: AtomicU64,
    successes: AtomicU64,
}

impl ReleaseProbe {
    fn new(spec: ManifestSpec) -> Self {
        Self {
            spec,
            released: AtomicBool::new(false),
            attempts: AtomicU64::new(0),
            successes: AtomicU64::new(0),
        }
    }

    fn release(&self) {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self
            .released
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.successes.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[derive(Debug)]
struct ManifestEntry {
    slot: usize,
    metadata: ManifestMetadata,
    probe: Arc<ReleaseProbe>,
}

impl ManifestEntry {
    fn new(spec: ManifestSpec, slot: usize, segment: usize) -> (Self, Arc<ReleaseProbe>) {
        let probe = Arc::new(ReleaseProbe::new(spec));
        (
            Self {
                slot,
                metadata: ManifestMetadata {
                    identity: spec.identity,
                    origin_vm: spec.origin_vm.0,
                    generation: spec.generation,
                    segment: segment as u8,
                    kind: manifest_kind_code(spec.kind),
                },
                probe: Arc::clone(&probe),
            },
            probe,
        )
    }

    fn id(&self) -> usize {
        self.slot
    }
}

impl Drop for ManifestEntry {
    fn drop(&mut self) {
        self.probe.release();
    }
}

const fn manifest_kind_code(kind: ManifestKind) -> u8 {
    match kind {
        ManifestKind::Binary => 1,
        ManifestKind::Resource => 2,
        ManifestKind::Literal => 3,
    }
}

fn release_summary(probes: &[Arc<ReleaseProbe>]) -> ReleaseSummary {
    let mut summary = ReleaseSummary {
        manifest_entries: probes.len() as u64,
        ..ReleaseSummary::default()
    };
    for probe in probes {
        let attempts = probe.attempts.load(Ordering::SeqCst);
        let successes = probe.successes.load(Ordering::SeqCst);
        summary.release_attempts += attempts;
        summary.release_successes += successes;
        summary.duplicate_release_attempts += attempts.saturating_sub(successes);
        if successes != 0 {
            match probe.spec.kind {
                ManifestKind::Binary => summary.binary_releases += successes,
                ManifestKind::Resource => summary.resource_releases += successes,
                ManifestKind::Literal => summary.literal_releases += successes,
            }
            if probe.spec.live_after_escape {
                summary.live_entry_releases += successes;
            } else {
                summary.dead_entry_releases += successes;
            }
        }
    }
    summary
}

#[derive(Debug, Clone)]
struct AuthorityCell {
    owner_id: u64,
    generation: u32,
    vm: VmId,
    state: Cell<AuthorityState>,
}

#[derive(Debug, Clone)]
struct AuthorityGuard(Rc<AuthorityCell>);

impl AuthorityGuard {
    fn new(owner_id: u64, vm: VmId, state: AuthorityState) -> Self {
        Self(Rc::new(AuthorityCell {
            owner_id,
            generation: 1,
            vm,
            state: Cell::new(state),
        }))
    }

    fn ticket(&self, root: Location) -> OwnerTicket {
        OwnerTicket {
            owner_id: self.0.owner_id,
            root,
            generation: self.0.generation,
            vm: self.0.vm,
            state: self.0.state.get(),
            reserved: [0; 3],
        }
    }

    fn transition(&self, expected: AuthorityState, next: AuthorityState, work: &mut AuthorityWork) {
        assert_eq!(self.0.state.get(), expected);
        self.0.state.set(next);
        match (expected, next) {
            (AuthorityState::MutableBuilder, AuthorityState::Unique) => {
                work.mutable_to_unique += 1;
            }
            (AuthorityState::MutableBuilder, AuthorityState::Integrated) => {
                work.mutable_to_integrated += 1;
            }
            (AuthorityState::MutableBuilder, AuthorityState::Retired) => {
                work.mutable_to_retired += 1;
            }
            (AuthorityState::Unique, AuthorityState::Shared) => work.unique_to_shared += 1,
            (AuthorityState::Unique, AuthorityState::Attached) => {
                work.unique_to_attached += 1;
            }
            (AuthorityState::Unique, AuthorityState::Retired) => work.unique_to_retired += 1,
            (AuthorityState::Shared, AuthorityState::Attached) => {
                work.shared_to_attached += 1;
            }
            (AuthorityState::Attached, AuthorityState::Integrated) => {
                work.attached_to_integrated += 1;
            }
            (AuthorityState::Attached, AuthorityState::Retired) => {
                work.attached_to_retired += 1;
            }
            (AuthorityState::Integrated, AuthorityState::Retired) => {
                work.integrated_to_retired += 1;
            }
            _ => panic!("invalid shadow authority transition"),
        }
    }

    fn validate_ticket(&self, ticket: OwnerTicket) -> bool {
        ticket.owner_id == self.0.owner_id
            && ticket.generation == self.0.generation
            && ticket.vm == self.0.vm
            && ticket.state == self.0.state.get()
    }

    fn vm(&self) -> VmId {
        self.0.vm
    }
}

fn record_stale(guard: &AuthorityGuard, ticket: OwnerTicket, work: &mut AuthorityWork) {
    work.stale_owner_checks += 1;
    if !guard.validate_ticket(ticket) {
        work.stale_owner_rejections += 1;
    }
}

fn check_vm(guard: &AuthorityGuard, destination: VmId, work: &mut AuthorityWork) -> bool {
    work.vm_checks += 1;
    if guard.vm() == destination {
        work.vm_accepts += 1;
        true
    } else {
        work.vm_rejections += 1;
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodePlacement {
    location: Location,
    words: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LayoutPlan {
    placements: Vec<NodePlacement>,
    capacities: Vec<usize>,
}

impl LayoutPlan {
    fn retained_words(&self) -> usize {
        self.capacities.iter().sum()
    }
}

fn exact_plan(graph: &LogicalGraph) -> LayoutPlan {
    let mut offset = 0;
    let placements = graph
        .nodes
        .iter()
        .map(|node| {
            let words = node.fields.len() + 1;
            let placement = NodePlacement {
                location: Location::new(0, offset),
                words,
            };
            offset += words;
            placement
        })
        .collect();
    LayoutPlan {
        placements,
        capacities: vec![offset],
    }
}

fn chunk_capacity(shape: MessageShape, group: u8) -> usize {
    match shape {
        MessageShape::Tiny => 16,
        MessageShape::NormalShared => CHUNK_WORDS,
        MessageShape::SlackHeavy if group == 0 => 16,
        MessageShape::SlackHeavy => SLACK_CHUNK_WORDS,
    }
}

fn chunked_plan(graph: &LogicalGraph) -> LayoutPlan {
    let mut placements = Vec::with_capacity(graph.nodes.len());
    let mut capacities = Vec::new();
    let mut current_group = None;
    let mut segment = 0;
    let mut used = 0;
    for node in &graph.nodes {
        let words = node.fields.len() + 1;
        let capacity = chunk_capacity(graph.shape, node.group);
        let group_changed = current_group.is_some_and(|group| group != node.group);
        if capacities.is_empty() || group_changed || used + words > capacity {
            if !capacities.is_empty() {
                segment += 1;
            }
            capacities.push(capacity);
            used = 0;
            current_group = Some(node.group);
        }
        placements.push(NodePlacement {
            location: Location::new(segment, used),
            words,
        });
        used += words;
    }
    LayoutPlan {
        placements,
        capacities,
    }
}

fn encode_header(arity: usize) -> u64 {
    ((arity as u64) << VALUE_SHIFT) | TAG_HEADER
}

fn header_arity(word: u64) -> Option<usize> {
    (word & TAG_MASK == TAG_HEADER).then_some((word >> VALUE_SHIFT) as usize)
}

fn encode_small(value: i64) -> u64 {
    ((value as u64) << VALUE_SHIFT) | TAG_SMALL
}

fn decode_small(word: u64) -> i64 {
    (word as i64) >> VALUE_SHIFT
}

fn encode_atom(atom: u32) -> u64 {
    (u64::from(atom) << VALUE_SHIFT) | TAG_ATOM
}

fn encode_external(index: usize) -> u64 {
    ((index as u64) << VALUE_SHIFT) | TAG_EXTERNAL
}

fn decode_external(word: u64) -> usize {
    (word >> VALUE_SHIFT) as usize
}

fn encode_ref(location: Location) -> u64 {
    (u64::from(location.segment) << REF_SEGMENT_SHIFT)
        | ((u64::from(location.offset) & REF_OFFSET_MASK) << REF_OFFSET_SHIFT)
        | TAG_REF
}

fn decode_ref(word: u64) -> Location {
    Location::new(
        ((word >> REF_SEGMENT_SHIFT) & 0xffff) as usize,
        ((word >> REF_OFFSET_SHIFT) & REF_OFFSET_MASK) as usize,
    )
}

fn encode_temp_ref(node: usize) -> u64 {
    ((node as u64) << VALUE_SHIFT) | TAG_TEMP_REF
}

fn decode_temp_ref(word: u64) -> usize {
    (word >> VALUE_SHIFT) as usize
}

#[derive(Debug)]
struct Segment {
    capacity_words: usize,
    words: Vec<u64>,
    manifest: Vec<ManifestEntry>,
}

#[derive(Debug)]
struct FragmentStorage {
    owner_vm: VmId,
    segments: Vec<Segment>,
    root: Location,
    escape_root: Location,
}

impl FragmentStorage {
    fn live_words(&self) -> usize {
        self.segments
            .iter()
            .map(|segment| segment.words.len())
            .sum()
    }

    fn retained_words(&self) -> usize {
        self.segments
            .iter()
            .map(|segment| segment.capacity_words)
            .sum()
    }

    fn manifest_len(&self) -> usize {
        self.segments
            .iter()
            .map(|segment| segment.manifest.len())
            .sum()
    }

    fn words(&self, location: Location) -> Option<&[u64]> {
        let segment = self.segments.get(location.segment as usize)?;
        let header = *segment.words.get(location.offset as usize)?;
        let arity = header_arity(header)?;
        segment
            .words
            .get(location.offset as usize..location.offset as usize + arity + 1)
    }

    fn manifest_entry(&self, index: usize) -> Option<&ManifestEntry> {
        self.segments
            .iter()
            .flat_map(|segment| &segment.manifest)
            .find(|entry| entry.id() == index)
    }

    fn reachable(&self, root: Location) -> Vec<Location> {
        self.reachable_roots(&[root])
    }

    fn reachable_roots(&self, roots: &[Location]) -> Vec<Location> {
        assert!(!roots.is_empty());
        let mut queue = roots.iter().copied().collect::<VecDeque<_>>();
        let mut seen = BTreeSet::new();
        let mut ordered = Vec::new();
        while let Some(location) = queue.pop_front() {
            if !seen.insert(location) {
                continue;
            }
            let words = self.words(location).expect("reachable object is in bounds");
            ordered.push(location);
            for word in &words[1..] {
                if word & TAG_MASK == TAG_REF {
                    queue.push_back(decode_ref(*word));
                }
            }
        }
        ordered
    }

    fn alias_relations(&self, roots: &[Location]) -> u64 {
        let mut incoming = BTreeMap::<Location, u64>::new();
        for location in self.reachable_roots(roots) {
            let words = self.words(location).expect("reachable object extent");
            for word in &words[1..] {
                if word & TAG_MASK == TAG_REF {
                    *incoming.entry(decode_ref(*word)).or_default() += 1;
                }
            }
        }
        incoming.values().map(|count| count.saturating_sub(1)).sum()
    }

    fn validate(&self, root: Location, require_complete_manifest: bool) -> (u64, u64) {
        let reachable = self.reachable(root);
        let mut external = BTreeSet::new();
        let mut fields = 0;
        for location in &reachable {
            let words = self.words(*location).expect("validated object extent");
            fields += words.len() - 1;
            for word in &words[1..] {
                match word & TAG_MASK {
                    TAG_REF => {
                        self.words(decode_ref(*word))
                            .expect("validated directed fragment edge");
                    }
                    TAG_EXTERNAL => {
                        let index = decode_external(*word);
                        self.manifest_entry(index)
                            .expect("external word has a manifest entry");
                        external.insert(index);
                    }
                    TAG_SMALL | TAG_ATOM => {}
                    _ => panic!("invalid field word"),
                }
            }
        }
        if require_complete_manifest {
            assert_eq!(external.len(), self.manifest_len());
        }
        (reachable.len() as u64, fields as u64)
    }

    fn flattened_words(&self) -> Option<Vec<u64>> {
        (self.segments.len() == 1).then(|| self.segments[0].words.clone())
    }

    fn adopt_escape_segment(mut self) -> (Self, usize) {
        let escape_segment = self.escape_root.segment as usize;
        assert_eq!(
            escape_segment, 0,
            "bounded packet keeps escape segment zero"
        );
        for location in self.reachable(self.escape_root) {
            assert_eq!(location.segment as usize, escape_segment);
        }
        let retired = self.segments.len() - 1;
        self.segments.truncate(1);
        self.root = self.escape_root;
        self.validate(self.root, true);
        (self, retired)
    }

    fn copy_reachable_roots_exact(
        mut self,
        roots: &[Location],
        destination_vm: VmId,
    ) -> (Self, Vec<Location>, DeliveryWork) {
        let reachable = self.reachable_roots(roots);
        let mut offsets = BTreeMap::new();
        let mut next = 0;
        for location in &reachable {
            offsets.insert(*location, Location::new(0, next));
            next += self.words(*location).expect("reachable extent").len();
        }
        let mut words = Vec::with_capacity(next);
        let mut manifest_ids = BTreeSet::new();
        let mut swizzles = 0;
        for location in &reachable {
            let source = self.words(*location).expect("reachable extent");
            words.push(source[0]);
            for word in &source[1..] {
                if word & TAG_MASK == TAG_REF {
                    words.push(encode_ref(offsets[&decode_ref(*word)]));
                    swizzles += 1;
                } else {
                    if word & TAG_MASK == TAG_EXTERNAL {
                        manifest_ids.insert(decode_external(*word));
                    }
                    words.push(*word);
                }
            }
        }
        let mut manifest = Vec::new();
        for segment in &mut self.segments {
            for mut entry in core::mem::take(&mut segment.manifest) {
                if manifest_ids.contains(&entry.id()) {
                    entry.metadata.segment = 0;
                    manifest.push(entry);
                }
            }
        }
        let work = DeliveryWork {
            receiver_allocations: 1,
            receiver_words_copied: next as u64,
            receiver_references_swizzled: swizzles,
            words_integrated: next as u64,
            manifest_entries_transferred: manifest.len() as u64,
            ..DeliveryWork::default()
        };
        let copied = Self {
            owner_vm: destination_vm,
            segments: vec![Segment {
                capacity_words: next,
                words,
                manifest,
            }],
            root: offsets[&roots[0]],
            escape_root: offsets[&roots[0]],
        };
        let rewritten_roots = roots.iter().map(|root| offsets[root]).collect::<Vec<_>>();
        for root in &rewritten_roots {
            copied.validate(*root, false);
        }
        assert_eq!(copied.manifest_len(), manifest_ids.len());
        (copied, rewritten_roots, work)
    }
}

fn manifest_segment_map(graph: &LogicalGraph, plan: &LayoutPlan) -> Vec<usize> {
    let mut segments = vec![usize::MAX; graph.manifest.len()];
    for (node, placement) in graph.nodes.iter().zip(&plan.placements) {
        for field in &node.fields {
            if let Field::External(index) = field {
                let slot = &mut segments[*index];
                if *slot == usize::MAX {
                    *slot = placement.location.segment as usize;
                } else {
                    assert_eq!(*slot, placement.location.segment as usize);
                }
            }
        }
    }
    assert!(segments.iter().all(|segment| *segment != usize::MAX));
    segments
}

fn pending_manifest(
    graph: &LogicalGraph,
    segment_map: &[usize],
) -> (Vec<ManifestEntry>, Vec<Arc<ReleaseProbe>>) {
    let mut entries = Vec::with_capacity(graph.manifest.len());
    let mut probes = Vec::with_capacity(graph.manifest.len());
    for (index, spec) in graph.manifest.iter().copied().enumerate() {
        let (entry, probe) = ManifestEntry::new(spec, index, segment_map[index]);
        entries.push(entry);
        probes.push(probe);
    }
    (entries, probes)
}

fn emit_storage(
    graph: &LogicalGraph,
    plan: &LayoutPlan,
    temporary_refs: bool,
    mut entries: Vec<ManifestEntry>,
    owner_vm: VmId,
) -> FragmentStorage {
    let mut segments = plan
        .capacities
        .iter()
        .map(|capacity| Segment {
            capacity_words: *capacity,
            words: Vec::with_capacity(*capacity),
            manifest: Vec::new(),
        })
        .collect::<Vec<_>>();
    for (node, placement) in graph.nodes.iter().zip(&plan.placements) {
        let segment = &mut segments[placement.location.segment as usize];
        assert_eq!(segment.words.len(), placement.location.offset as usize);
        segment.words.push(encode_header(node.fields.len()));
        for field in &node.fields {
            segment.words.push(match *field {
                Field::Small(value) => encode_small(value),
                Field::Atom(atom) => encode_atom(atom),
                Field::Node(target) if temporary_refs => encode_temp_ref(target),
                Field::Node(target) => encode_ref(plan.placements[target].location),
                Field::External(index) => encode_external(index),
            });
        }
        assert_eq!(
            segment.words.len(),
            placement.location.offset as usize + placement.words
        );
    }
    for entry in entries.drain(..) {
        let segment = entry.metadata.segment as usize;
        segments[segment].manifest.push(entry);
    }
    FragmentStorage {
        owner_vm,
        segments,
        root: plan.placements[graph.root].location,
        escape_root: plan.placements[graph.escape_root].location,
    }
}

fn swizzle_storage(
    graph: &LogicalGraph,
    temporary: &FragmentStorage,
    temporary_plan: &LayoutPlan,
    final_plan: &LayoutPlan,
    entries: Vec<ManifestEntry>,
    owner_vm: VmId,
) -> FragmentStorage {
    let mut segments = final_plan
        .capacities
        .iter()
        .map(|capacity| Segment {
            capacity_words: *capacity,
            words: Vec::with_capacity(*capacity),
            manifest: Vec::new(),
        })
        .collect::<Vec<_>>();
    for (node_index, placement) in final_plan.placements.iter().enumerate() {
        let source = temporary
            .words(temporary_plan.placements[node_index].location)
            .expect("temporary object extent");
        let destination = &mut segments[placement.location.segment as usize];
        assert_eq!(destination.words.len(), placement.location.offset as usize);
        destination.words.push(source[0]);
        for word in &source[1..] {
            if word & TAG_MASK == TAG_TEMP_REF {
                destination.words.push(encode_ref(
                    final_plan.placements[decode_temp_ref(*word)].location,
                ));
            } else {
                destination.words.push(*word);
            }
        }
    }
    for entry in entries {
        let segment = entry.metadata.segment as usize;
        segments[segment].manifest.push(entry);
    }
    FragmentStorage {
        owner_vm,
        segments,
        root: final_plan.placements[graph.root].location,
        escape_root: final_plan.placements[graph.escape_root].location,
    }
}

fn build_storage(
    graph: &LogicalGraph,
    candidate: ConstructionCandidate,
    source: SourceAuthority,
    inline_tiny: bool,
) -> (
    FragmentStorage,
    ConstructionWork,
    Vec<Arc<ReleaseProbe>>,
    usize,
) {
    let logical = graph.logical_shape();
    let (final_plan, temporary_plan) = match candidate {
        ConstructionCandidate::ExactOffset => (exact_plan(graph), None),
        ConstructionCandidate::ChunkedOffset => (chunked_plan(graph), None),
        ConstructionCandidate::SealTimeSwizzled => (exact_plan(graph), Some(chunked_plan(graph))),
    };
    let segment_map = manifest_segment_map(graph, &final_plan);
    let (entries, probes) = pending_manifest(graph, &segment_map);
    let sender_retained = source == SourceAuthority::SenderRetained;
    let mut work = ConstructionWork {
        sizing_node_visits: u64::from(candidate == ConstructionCandidate::ExactOffset)
            * logical.nodes,
        sizing_field_visits: u64::from(candidate == ConstructionCandidate::ExactOffset)
            * logical.fields,
        source_node_visits: logical.nodes,
        source_field_visits: logical.fields,
        seal_node_visits: logical.nodes,
        seal_field_visits: logical.fields,
        source_copy_passes: u64::from(sender_retained),
        source_words_copied: u64::from(sender_retained) * logical.words,
        payload_allocations: final_plan.capacities.len() as u64,
        payload_words_written: logical.words,
        temporary_words_retained: 0,
        seal_words_copied: 0,
        temporary_handles_written: 0,
        offset_references_written: logical.internal_references,
        seal_swizzles: 0,
        root_offsets_written: 1,
        manifest_entries_recorded: logical.manifest_entries,
        directed_edges_validated: logical.internal_references + logical.external_references,
    };
    let temporary_retained;
    let mut storage = match candidate {
        ConstructionCandidate::ExactOffset | ConstructionCandidate::ChunkedOffset => {
            temporary_retained = 0;
            emit_storage(graph, &final_plan, false, entries, VM_ONE)
        }
        ConstructionCandidate::SealTimeSwizzled => {
            let temporary_plan = temporary_plan.expect("swizzle has a temporary layout");
            let temporary = emit_storage(graph, &temporary_plan, true, Vec::new(), VM_ONE);
            temporary_retained = temporary_plan.retained_words();
            work.payload_allocations += temporary_plan.capacities.len() as u64;
            work.temporary_words_retained = temporary_retained as u64;
            work.seal_words_copied = logical.words;
            work.temporary_handles_written = logical.internal_references;
            work.seal_swizzles = logical.internal_references;
            let final_storage = swizzle_storage(
                graph,
                &temporary,
                &temporary_plan,
                &final_plan,
                entries,
                VM_ONE,
            );
            drop(temporary);
            final_storage
        }
    };
    if inline_tiny {
        assert_eq!(graph.shape, MessageShape::Tiny);
        storage.segments[0].capacity_words = INLINE_TINY_WORDS;
        work.payload_allocations = 0;
    }
    let (nodes, fields) = storage.validate(storage.root, true);
    assert_eq!(nodes, logical.nodes);
    assert_eq!(fields, logical.fields);
    (storage, work, probes, temporary_retained)
}

#[derive(Debug)]
pub struct MutableBuilder {
    graph: LogicalGraph,
    candidate: ConstructionCandidate,
    source: SourceAuthority,
    inline_tiny: bool,
    guard: AuthorityGuard,
}

type IntegratedBuild = (Integrated, ConstructionWork, Vec<Arc<ReleaseProbe>>, usize);

impl MutableBuilder {
    fn new(
        graph: LogicalGraph,
        candidate: ConstructionCandidate,
        source: SourceAuthority,
        owner_id: u64,
        vm: VmId,
        inline_tiny: bool,
    ) -> Self {
        Self {
            graph,
            candidate,
            source,
            inline_tiny,
            guard: AuthorityGuard::new(owner_id, vm, AuthorityState::MutableBuilder),
        }
    }

    fn ticket(&self) -> OwnerTicket {
        self.guard.ticket(Location::new(0, 0))
    }

    fn seal(
        self,
        work: &mut AuthorityWork,
    ) -> (Unique, ConstructionWork, Vec<Arc<ReleaseProbe>>, usize) {
        let ticket = self.ticket();
        let (mut storage, construction, probes, temporary_retained) =
            build_storage(&self.graph, self.candidate, self.source, self.inline_tiny);
        storage.owner_vm = self.guard.vm();
        self.guard
            .transition(AuthorityState::MutableBuilder, AuthorityState::Unique, work);
        record_stale(&self.guard, ticket, work);
        (
            Unique {
                storage,
                guard: self.guard,
            },
            construction,
            probes,
            temporary_retained,
        )
    }

    fn integrate_direct(
        self,
        destination: VmId,
        work: &mut AuthorityWork,
    ) -> Result<IntegratedBuild, DirectConstructionError> {
        validate_direct_source(self.source, work)?;
        assert_eq!(self.guard.vm(), destination);
        let ticket = self.ticket();
        let (mut storage, construction, probes, temporary_retained) =
            build_storage(&self.graph, self.candidate, self.source, self.inline_tiny);
        storage.owner_vm = destination;
        self.guard.transition(
            AuthorityState::MutableBuilder,
            AuthorityState::Integrated,
            work,
        );
        record_stale(&self.guard, ticket, work);
        Ok((
            Integrated {
                storage,
                guard: self.guard,
            },
            construction,
            probes,
            temporary_retained,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectConstructionError {
    SenderRetained,
    Aliased,
}

fn validate_direct_source(
    source: SourceAuthority,
    work: &mut AuthorityWork,
) -> Result<(), DirectConstructionError> {
    match source {
        SourceAuthority::SenderRetained => {
            work.direct_sender_rejections += 1;
            Err(DirectConstructionError::SenderRetained)
        }
        SourceAuthority::FreshAliased => {
            work.direct_alias_rejections += 1;
            Err(DirectConstructionError::Aliased)
        }
        SourceAuthority::ConsumingBuilder | SourceAuthority::FreshUnpublished => {
            work.direct_construction_accepts += 1;
            Ok(())
        }
    }
}

#[derive(Debug)]
pub struct Unique {
    storage: FragmentStorage,
    guard: AuthorityGuard,
}

impl Unique {
    fn ticket(&self) -> OwnerTicket {
        self.guard.ticket(self.storage.root)
    }

    fn observe(&self, root: Location) -> SemanticObservation {
        observe(&self.storage, root)
    }

    fn attach(
        self,
        destination: VmId,
        work: &mut AuthorityWork,
        delivery: &mut DeliveryWork,
    ) -> Attached {
        assert!(check_vm(&self.guard, destination, work));
        let ticket = self.ticket();
        let attached_bytes = self.storage.retained_words() * WORD_BYTES;
        self.guard
            .transition(AuthorityState::Unique, AuthorityState::Attached, work);
        record_stale(&self.guard, ticket, work);
        delivery.fragments_attached += 1;
        delivery.fragment_bytes_attached += attached_bytes as u64;
        Attached {
            root: self.storage.root,
            payload: AttachedPayload::Unique(self.storage),
            guard: self.guard,
        }
    }

    fn adopt_escape_segment(
        self,
        destination: VmId,
        work: &mut AuthorityWork,
        delivery: &mut DeliveryWork,
    ) -> Attached {
        assert!(check_vm(&self.guard, destination, work));
        let ticket = self.ticket();
        let (storage, retired) = self.storage.adopt_escape_segment();
        self.guard
            .transition(AuthorityState::Unique, AuthorityState::Attached, work);
        record_stale(&self.guard, ticket, work);
        delivery.fragments_attached += 1;
        delivery.fragment_bytes_attached += (storage.retained_words() * WORD_BYTES) as u64;
        delivery.segments_adopted += 1;
        delivery.segments_retired += retired as u64;
        Attached {
            root: storage.root,
            payload: AttachedPayload::Unique(storage),
            guard: self.guard,
        }
    }

    fn share(self, work: &mut AuthorityWork) -> Shared {
        let ticket = self.ticket();
        let root = self.storage.root;
        self.guard
            .transition(AuthorityState::Unique, AuthorityState::Shared, work);
        record_stale(&self.guard, ticket, work);
        work.atomic_refcount_initializations += 1;
        Shared {
            payload: Arc::new(SharedPayload {
                storage: self.storage,
            }),
            root,
            guard: self.guard,
        }
    }

    fn retire(self, work: &mut AuthorityWork) -> Retired {
        let ticket = self.ticket();
        self.guard
            .transition(AuthorityState::Unique, AuthorityState::Retired, work);
        drop(self.storage);
        record_stale(&self.guard, ticket, work);
        Retired { guard: self.guard }
    }
}

#[derive(Debug)]
struct SharedPayload {
    storage: FragmentStorage,
}

#[derive(Debug)]
pub struct Shared {
    payload: Arc<SharedPayload>,
    root: Location,
    guard: AuthorityGuard,
}

impl Shared {
    fn ticket(&self) -> OwnerTicket {
        self.guard.ticket(self.root)
    }

    fn clone_owner(&self, owner_id: u64, work: &mut AuthorityWork) -> Self {
        work.atomic_refcount_increments += 1;
        Self {
            payload: Arc::clone(&self.payload),
            root: self.root,
            guard: AuthorityGuard::new(owner_id, self.guard.vm(), AuthorityState::Shared),
        }
    }

    fn reject_integration(&self, work: &mut AuthorityWork) {
        work.shared_integration_rejections += 1;
    }

    fn attach(
        self,
        destination: VmId,
        work: &mut AuthorityWork,
        delivery: &mut DeliveryWork,
    ) -> Attached {
        assert!(check_vm(&self.guard, destination, work));
        let ticket = self.ticket();
        self.guard
            .transition(AuthorityState::Shared, AuthorityState::Attached, work);
        record_stale(&self.guard, ticket, work);
        delivery.fragments_attached += 1;
        delivery.fragment_bytes_attached +=
            (self.payload.storage.retained_words() * WORD_BYTES) as u64;
        Attached {
            root: self.root,
            payload: AttachedPayload::Shared(self.payload),
            guard: self.guard,
        }
    }
}

#[derive(Debug)]
enum AttachedPayload {
    Unique(FragmentStorage),
    Shared(Arc<SharedPayload>),
}

#[derive(Debug)]
pub struct Attached {
    root: Location,
    payload: AttachedPayload,
    guard: AuthorityGuard,
}

impl Attached {
    fn ticket(&self) -> OwnerTicket {
        self.guard.ticket(self.root)
    }

    fn storage(&self) -> &FragmentStorage {
        match &self.payload {
            AttachedPayload::Unique(storage) => storage,
            AttachedPayload::Shared(payload) => &payload.storage,
        }
    }

    fn escape_root(&mut self, delivery: &mut DeliveryWork) {
        self.root = self.storage().escape_root;
        delivery.mailbox_roots_removed += 1;
        delivery.escaped_subterms_retained += 1;
    }

    fn observe(&self) -> SemanticObservation {
        observe(self.storage(), self.root)
    }

    fn integrate(
        self,
        destination: VmId,
        work: &mut AuthorityWork,
        delivery: &mut DeliveryWork,
    ) -> Integrated {
        let root = self.root;
        let (integrated, roots) = self.integrate_roots(&[root], destination, work, delivery);
        assert_eq!(roots.len(), 1);
        integrated
    }

    fn integrate_roots(
        self,
        roots: &[Location],
        destination: VmId,
        work: &mut AuthorityWork,
        delivery: &mut DeliveryWork,
    ) -> (Integrated, Vec<Location>) {
        assert!(check_vm(&self.guard, destination, work));
        let ticket = self.ticket();
        let storage = match self.payload {
            AttachedPayload::Unique(storage) => storage,
            AttachedPayload::Shared(_) => panic!("shared fragment cannot integrate"),
        };
        let (storage, rewritten_roots, integration) =
            storage.copy_reachable_roots_exact(roots, destination);
        merge_delivery(delivery, integration);
        self.guard
            .transition(AuthorityState::Attached, AuthorityState::Integrated, work);
        record_stale(&self.guard, ticket, work);
        (
            Integrated {
                storage,
                guard: self.guard,
            },
            rewritten_roots,
        )
    }

    fn retire(self, work: &mut AuthorityWork) -> Retired {
        let ticket = self.ticket();
        self.guard
            .transition(AuthorityState::Attached, AuthorityState::Retired, work);
        if matches!(self.payload, AttachedPayload::Shared(_)) {
            work.atomic_refcount_decrements += 1;
        }
        drop(self.payload);
        record_stale(&self.guard, ticket, work);
        Retired { guard: self.guard }
    }
}

#[derive(Debug)]
pub struct Integrated {
    storage: FragmentStorage,
    guard: AuthorityGuard,
}

impl Integrated {
    fn ticket(&self) -> OwnerTicket {
        self.guard.ticket(self.storage.root)
    }

    fn observe(&self) -> SemanticObservation {
        observe(&self.storage, self.storage.root)
    }

    fn observe_at(&self, root: Location) -> SemanticObservation {
        observe(&self.storage, root)
    }

    fn retire(self, work: &mut AuthorityWork) -> Retired {
        let ticket = self.ticket();
        self.guard
            .transition(AuthorityState::Integrated, AuthorityState::Retired, work);
        drop(self.storage);
        record_stale(&self.guard, ticket, work);
        Retired { guard: self.guard }
    }
}

#[derive(Debug)]
pub struct Retired {
    guard: AuthorityGuard,
}

impl Retired {
    fn state(&self) -> AuthorityState {
        self.guard.0.state.get()
    }
}

fn merge_delivery(target: &mut DeliveryWork, source: DeliveryWork) {
    target.message_envelopes_allocated += source.message_envelopes_allocated;
    target.receiver_allocations += source.receiver_allocations;
    target.receiver_words_copied += source.receiver_words_copied;
    target.receiver_references_swizzled += source.receiver_references_swizzled;
    target.fragments_attached += source.fragments_attached;
    target.fragment_bytes_attached += source.fragment_bytes_attached;
    target.segments_adopted += source.segments_adopted;
    target.segments_retired += source.segments_retired;
    target.words_integrated += source.words_integrated;
    target.manifest_entries_transferred += source.manifest_entries_transferred;
    target.boundary_copy_words += source.boundary_copy_words;
    target.boundary_manifest_entries_acquired += source.boundary_manifest_entries_acquired;
    target.mailbox_roots_removed += source.mailbox_roots_removed;
    target.escaped_subterms_retained += source.escaped_subterms_retained;
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Open(usize),
    Close,
    Small(i64),
    Atom(u32),
    External(ManifestKind, u64, VmId, u16),
}

fn event_code(event: Event) -> u64 {
    match event {
        Event::Open(arity) => 0x1000_0000_0000_0000 | arity as u64,
        Event::Close => 0x2000_0000_0000_0000,
        Event::Small(value) => 0x3000_0000_0000_0000 ^ value as u64,
        Event::Atom(atom) => 0x4000_0000_0000_0000 | u64::from(atom),
        Event::External(kind, identity, vm, generation) => {
            0x5000_0000_0000_0000
                ^ identity.rotate_left(7)
                ^ u64::from(vm.0).rotate_left(29)
                ^ u64::from(generation).rotate_left(41)
                ^ u64::from(manifest_kind_code(kind))
        }
    }
}

fn mix(mut state: u64, value: u64, multiplier: u64) -> u64 {
    state ^= value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    state = state.rotate_left(13);
    state.wrapping_mul(multiplier)
}

fn semantic_events(storage: &FragmentStorage, root: Location) -> Vec<Event> {
    enum Pending {
        Value(u64),
        Close,
    }
    let mut events = Vec::new();
    let mut pending = vec![Pending::Value(encode_ref(root))];
    while let Some(item) = pending.pop() {
        match item {
            Pending::Close => events.push(Event::Close),
            Pending::Value(word) => match word & TAG_MASK {
                TAG_REF => {
                    let words = storage.words(decode_ref(word)).expect("semantic object");
                    events.push(Event::Open(words.len() - 1));
                    pending.push(Pending::Close);
                    for field in words[1..].iter().rev() {
                        pending.push(Pending::Value(*field));
                    }
                }
                TAG_SMALL => events.push(Event::Small(decode_small(word))),
                TAG_ATOM => events.push(Event::Atom((word >> VALUE_SHIFT) as u32)),
                TAG_EXTERNAL => {
                    let entry = storage
                        .manifest_entry(decode_external(word))
                        .expect("semantic manifest");
                    events.push(Event::External(
                        entry.probe.spec.kind,
                        entry.probe.spec.identity,
                        entry.probe.spec.origin_vm,
                        entry.probe.spec.generation,
                    ));
                }
                _ => panic!("invalid semantic word"),
            },
        }
    }
    events
}

fn alias_relations(storage: &FragmentStorage, root: Location) -> u64 {
    let reachable = storage.reachable(root);
    let mut incoming = BTreeMap::<Location, u64>::new();
    for location in reachable {
        let words = storage.words(location).expect("alias extent");
        for word in &words[1..] {
            if word & TAG_MASK == TAG_REF {
                *incoming.entry(decode_ref(*word)).or_default() += 1;
            }
        }
    }
    incoming.values().map(|count| count.saturating_sub(1)).sum()
}

fn formatting_digest(events: &[Event]) -> (u64, usize) {
    let mut rendered = String::new();
    let mut first_stack = Vec::<bool>::new();
    for event in events {
        match *event {
            Event::Open(_) => {
                if let Some(first) = first_stack.last_mut() {
                    if !*first {
                        rendered.push(',');
                    }
                    *first = false;
                }
                rendered.push('{');
                first_stack.push(true);
            }
            Event::Close => {
                rendered.push('}');
                first_stack.pop();
            }
            Event::Small(value) => {
                if let Some(first) = first_stack.last_mut() {
                    if !*first {
                        rendered.push(',');
                    }
                    *first = false;
                }
                write!(&mut rendered, "{value}").expect("String writes do not fail");
            }
            Event::Atom(atom) => {
                if let Some(first) = first_stack.last_mut() {
                    if !*first {
                        rendered.push(',');
                    }
                    *first = false;
                }
                write!(&mut rendered, "a{atom}").expect("String writes do not fail");
            }
            Event::External(kind, identity, vm, generation) => {
                if let Some(first) = first_stack.last_mut() {
                    if !*first {
                        rendered.push(',');
                    }
                    *first = false;
                }
                write!(
                    &mut rendered,
                    "e{}:{identity}@{}:{generation}",
                    manifest_kind_code(kind),
                    vm.0
                )
                .expect("String writes do not fail");
            }
        }
    }
    let digest = rendered.bytes().fold(0xcbf2_9ce4_8422_2325, |state, byte| {
        (state ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    (digest, rendered.len())
}

fn observe(storage: &FragmentStorage, root: Location) -> SemanticObservation {
    let events = semantic_events(storage, root);
    let mut observation = SemanticObservation {
        equality_digest: 0x14b5_8a3d_9f01_c772,
        ordering_digest: 0x2f66_5c91_d271_a343,
        hash_digest: 0x8422_2325_cb52_9ce4,
        alias_relations: alias_relations(storage, root),
        ..SemanticObservation::default()
    };
    for event in &events {
        let code = event_code(*event);
        observation.equality_digest = mix(observation.equality_digest, code, 0x100_0000_01b3);
        observation.ordering_digest = mix(
            observation.ordering_digest,
            code.rotate_left(17),
            0x9e37_79b1_85eb_ca87,
        );
        observation.hash_digest = mix(
            observation.hash_digest,
            code.rotate_right(11),
            0xc2b2_ae3d_27d4_eb4f,
        );
        match *event {
            Event::Open(arity) => {
                observation.nodes_visited += 1;
                observation.fields_visited += arity as u64;
            }
            Event::Small(value) => observation.small_sum += value,
            Event::Atom(_) => observation.atoms_seen += 1,
            Event::External(kind, identity, vm, generation) => {
                match kind {
                    ManifestKind::Binary => observation.binaries_seen += 1,
                    ManifestKind::Resource => observation.resources_seen += 1,
                    ManifestKind::Literal => observation.literals_seen += 1,
                }
                observation.provenance_digest = mix(
                    observation.provenance_digest,
                    identity
                        ^ u64::from(vm.0).rotate_left(21)
                        ^ u64::from(generation).rotate_left(39)
                        ^ u64::from(manifest_kind_code(kind)),
                    0x1656_67b1_9e37_79f9,
                );
            }
            Event::Close => {}
        }
    }
    let (formatting_digest, formatted_bytes) = formatting_digest(&events);
    observation.formatting_digest = formatting_digest;
    observation.formatted_bytes = formatted_bytes as u64;
    observation
}

fn fragment_memory(storage: &FragmentStorage, temporary_retained: usize) -> FragmentMemory {
    let live = storage.live_words();
    let retained = storage.retained_words();
    FragmentMemory {
        execution_word_bytes: WORD_BYTES as u64,
        live_payload_bytes: (live * WORD_BYTES) as u64,
        retained_payload_bytes: (retained * WORD_BYTES) as u64,
        retained_slack_bytes: ((retained - live) * WORD_BYTES) as u64,
        peak_payload_bytes: ((retained + temporary_retained) * WORD_BYTES) as u64,
        segment_count: storage.segments.len() as u64,
        segment_metadata_bytes: (storage.segments.len() * size_of::<SegmentMetadata>()) as u64,
        root_offset_bytes: size_of::<Location>() as u64,
        manifest_metadata_bytes: (storage.manifest_len() * size_of::<ManifestMetadata>()) as u64,
        owner_ticket_bytes: size_of::<OwnerTicket>() as u64,
    }
}

fn owner_id(shape: MessageShape, candidate: ConstructionCandidate) -> u64 {
    shape.ordinal() * 100 + candidate.ordinal()
}

#[must_use]
pub fn construction_packet(
    shape: MessageShape,
    candidate: ConstructionCandidate,
) -> ConstructionPacket {
    let graph = logical_graph(shape, VM_ONE);
    let logical = graph.logical_shape();
    let mut authority = AuthorityWork::default();
    let builder = MutableBuilder::new(
        graph.clone(),
        candidate,
        SourceAuthority::SenderRetained,
        owner_id(shape, candidate),
        VM_ONE,
        false,
    );
    let (unique, work, probes, temporary_retained) = builder.seal(&mut authority);
    let value = unique.observe(unique.storage.root);
    let memory = fragment_memory(&unique.storage, temporary_retained);
    let exact_words = {
        let plan = exact_plan(&graph);
        let segment_map = manifest_segment_map(&graph, &plan);
        let (entries, exact_probes) = pending_manifest(&graph, &segment_map);
        let exact = emit_storage(&graph, &plan, false, entries, VM_ONE);
        let words = exact.flattened_words().expect("exact storage is flat");
        drop(exact);
        assert!(
            exact_probes
                .iter()
                .all(|probe| probe.successes.load(Ordering::SeqCst) == 1)
        );
        words
    };
    let flat_word_identity_with_exact = unique
        .storage
        .flattened_words()
        .is_some_and(|words| words == exact_words);
    let representation_independent_identity_words = logical.words - logical.internal_references;
    let retired = unique.retire(&mut authority);
    assert_eq!(retired.state(), AuthorityState::Retired);
    let packet = ConstructionPacket {
        shape,
        candidate,
        logical,
        work,
        authority,
        memory,
        value,
        releases: release_summary(&probes),
        flat_word_identity_with_exact,
        representation_independent_identity_words,
    };
    assert!(packet.conserves());
    packet
}

fn base_delivery_memory(
    initial_live_words: usize,
    initial_retained_words: usize,
    logical: LogicalShape,
    escaped_retained_words: usize,
    final_words: usize,
    final_slack_words: usize,
    peak_words: usize,
) -> DeliveryMemory {
    DeliveryMemory {
        initial_live_bytes: (initial_live_words * WORD_BYTES) as u64,
        initial_retained_bytes: (initial_retained_words * WORD_BYTES) as u64,
        initial_slack_bytes: ((initial_retained_words - initial_live_words) * WORD_BYTES) as u64,
        escaped_live_bytes: (logical.escaped_words as usize * WORD_BYTES) as u64,
        escaped_retained_bytes: (escaped_retained_words * WORD_BYTES) as u64,
        escaped_slack_bytes: ((escaped_retained_words - logical.escaped_words as usize)
            * WORD_BYTES) as u64,
        final_receiver_retained_bytes: (final_words * WORD_BYTES) as u64,
        final_receiver_slack_bytes: (final_slack_words * WORD_BYTES) as u64,
        peak_retained_bytes: (peak_words * WORD_BYTES) as u64,
        message_metadata_bytes: size_of::<MessageMetadata>() as u64,
        process_metadata_bytes: size_of::<ProcessAttachmentMetadata>() as u64,
        root_offset_bytes: size_of::<Location>() as u64,
        manifest_metadata_bytes: (logical.manifest_entries as usize * size_of::<ManifestMetadata>())
            as u64,
    }
}

fn sender_observation(graph: &LogicalGraph) -> SemanticObservation {
    let plan = exact_plan(graph);
    let segment_map = manifest_segment_map(graph, &plan);
    let (entries, probes) = pending_manifest(graph, &segment_map);
    let storage = emit_storage(graph, &plan, false, entries, VM_ONE);
    let observation = observe(&storage, storage.root);
    drop(storage);
    assert!(
        probes
            .iter()
            .all(|probe| probe.successes.load(Ordering::SeqCst) == 1)
    );
    observation
}

fn escaped_sender_observation(graph: &LogicalGraph) -> SemanticObservation {
    let plan = exact_plan(graph);
    let segment_map = manifest_segment_map(graph, &plan);
    let (entries, probes) = pending_manifest(graph, &segment_map);
    let storage = emit_storage(graph, &plan, false, entries, VM_ONE);
    let observation = observe(&storage, storage.escape_root);
    drop(storage);
    assert!(
        probes
            .iter()
            .all(|probe| probe.successes.load(Ordering::SeqCst) == 1)
    );
    observation
}

fn prove_direct_rules(authority: &mut AuthorityWork) {
    for (source, error) in [
        (
            SourceAuthority::SenderRetained,
            DirectConstructionError::SenderRetained,
        ),
        (
            SourceAuthority::FreshAliased,
            DirectConstructionError::Aliased,
        ),
    ] {
        assert_eq!(validate_direct_source(source, authority), Err(error));
    }
    assert_eq!(
        validate_direct_source(SourceAuthority::ConsumingBuilder, authority),
        Ok(())
    );
}

fn cross_vm_copy(
    graph: &LogicalGraph,
    source: &Unique,
    destination: VmId,
    owner_id: u64,
    authority: &mut AuthorityWork,
    delivery: &mut DeliveryWork,
) -> (Unique, ConstructionWork, Vec<Arc<ReleaseProbe>>, usize) {
    assert!(!check_vm(&source.guard, destination, authority));
    let destination_graph = graph.clone();
    let builder = MutableBuilder::new(
        destination_graph,
        ConstructionCandidate::ExactOffset,
        SourceAuthority::SenderRetained,
        owner_id,
        destination,
        false,
    );
    let (unique, construction, probes, temporary) = builder.seal(authority);
    delivery.boundary_copy_words += graph.logical_shape().words;
    delivery.boundary_manifest_entries_acquired += graph.manifest.len() as u64;
    (unique, construction, probes, temporary)
}

#[must_use]
pub fn delivery_packet(candidate: DeliveryCandidate) -> DeliveryPacket {
    let shape = candidate.shape();
    let construction = candidate.construction();
    let graph = logical_graph(shape, VM_ONE);
    let logical = graph.logical_shape();
    let sender_before = sender_observation(&graph);
    let escaped_before = escaped_sender_observation(&graph);
    let mut authority = AuthorityWork::default();
    let mut delivery = DeliveryWork {
        message_envelopes_allocated: 1,
        ..DeliveryWork::default()
    };
    let mut all_probes = Vec::new();
    let construction_work;
    let destination_vm;
    let memory;
    let escaped_after;

    match candidate {
        DeliveryCandidate::NormalDirectReceiver => {
            prove_direct_rules(&mut authority);
            let builder = MutableBuilder::new(
                graph.clone(),
                construction,
                SourceAuthority::FreshUnpublished,
                9_100,
                VM_ONE,
                false,
            );
            let (integrated, work, probes, temporary) = builder
                .integrate_direct(VM_ONE, &mut authority)
                .expect("fresh unpublished graph may construct directly");
            construction_work = work;
            all_probes.extend(probes);
            delivery.receiver_allocations = construction_work.payload_allocations;
            delivery.words_integrated = logical.words;
            let retained = integrated.storage.retained_words();
            escaped_after = integrated.observe();
            memory = base_delivery_memory(
                retained,
                retained,
                logical,
                retained,
                retained,
                retained - logical.escaped_words as usize,
                retained + temporary,
            );
            let retired = integrated.retire(&mut authority);
            assert_eq!(retired.state(), AuthorityState::Retired);
            destination_vm = VM_ONE;
        }
        DeliveryCandidate::NormalCrossVmBoundaryCopy => {
            let builder = MutableBuilder::new(
                graph.clone(),
                construction,
                SourceAuthority::SenderRetained,
                9_200,
                VM_ONE,
                false,
            );
            let (source, source_work, source_probes, _) = builder.seal(&mut authority);
            let (destination, destination_work, destination_probes, temporary) = cross_vm_copy(
                &graph,
                &source,
                VM_TWO,
                9_201,
                &mut authority,
                &mut delivery,
            );
            assert_eq!(destination.storage.owner_vm, VM_TWO);
            assert!(
                destination_probes
                    .iter()
                    .all(|probe| probe.spec.origin_vm == VM_ONE)
            );
            assert!(
                source_probes
                    .iter()
                    .zip(&destination_probes)
                    .all(|(source, destination)| !Arc::ptr_eq(source, destination))
            );
            let mut combined_work = source_work;
            merge_construction(&mut combined_work, destination_work);
            construction_work = combined_work;
            all_probes.extend(source_probes);
            all_probes.extend(destination_probes);
            let source_retired = source.retire(&mut authority);
            assert_eq!(source_retired.state(), AuthorityState::Retired);
            assert!(!check_vm(&destination.guard, VM_ONE, &mut authority));
            let mut attached = destination.attach(VM_TWO, &mut authority, &mut delivery);
            attached.escape_root(&mut delivery);
            escaped_after = attached.observe();
            let retained = attached.storage().retained_words();
            let mut cross_vm_memory = base_delivery_memory(
                logical.words as usize,
                logical.words as usize,
                logical,
                retained,
                retained,
                retained - logical.escaped_words as usize,
                retained * 2 + temporary,
            );
            cross_vm_memory.manifest_metadata_bytes *= 2;
            memory = cross_vm_memory;
            let retired = attached.retire(&mut authority);
            assert_eq!(retired.state(), AuthorityState::Retired);
            destination_vm = VM_TWO;
        }
        _ => {
            let inline = candidate == DeliveryCandidate::TinyInline;
            let builder = MutableBuilder::new(
                graph.clone(),
                construction,
                SourceAuthority::SenderRetained,
                10_000 + candidate as u64,
                VM_ONE,
                inline,
            );
            let (unique, work, probes, temporary) = builder.seal(&mut authority);
            construction_work = work;
            all_probes.extend(probes);
            let initial_live = unique.storage.live_words();
            let initial_retained = unique.storage.retained_words();
            assert!(!check_vm(&unique.guard, VM_TWO, &mut authority));
            match candidate {
                DeliveryCandidate::TinyInline => {
                    let initial_retained = unique.storage.retained_words();
                    let mut attached = unique.attach(VM_ONE, &mut authority, &mut delivery);
                    attached.escape_root(&mut delivery);
                    let integrated = attached.integrate(VM_ONE, &mut authority, &mut delivery);
                    escaped_after = integrated.observe();
                    let final_retained = integrated.storage.retained_words();
                    memory = base_delivery_memory(
                        initial_live,
                        initial_retained,
                        logical,
                        initial_retained,
                        final_retained,
                        0,
                        initial_retained + final_retained + temporary,
                    );
                    let retired = integrated.retire(&mut authority);
                    assert_eq!(retired.state(), AuthorityState::Retired);
                }
                DeliveryCandidate::TinyAttached
                | DeliveryCandidate::NormalAttachedUnique
                | DeliveryCandidate::SlackAttachedRetain => {
                    let mut attached = unique.attach(VM_ONE, &mut authority, &mut delivery);
                    attached.escape_root(&mut delivery);
                    escaped_after = attached.observe();
                    let retained = attached.storage().retained_words();
                    memory = base_delivery_memory(
                        initial_live,
                        initial_retained,
                        logical,
                        retained,
                        retained,
                        retained - logical.escaped_words as usize,
                        retained + temporary,
                    );
                    let retired = attached.retire(&mut authority);
                    assert_eq!(retired.state(), AuthorityState::Retired);
                }
                DeliveryCandidate::NormalAttachedShared => {
                    let shared = unique.share(&mut authority);
                    shared.reject_integration(&mut authority);
                    let second = shared.clone_owner(10_100, &mut authority);
                    let mut first_attached = shared.attach(VM_ONE, &mut authority, &mut delivery);
                    let mut second_attached = second.attach(VM_ONE, &mut authority, &mut delivery);
                    first_attached.escape_root(&mut delivery);
                    second_attached.escape_root(&mut delivery);
                    assert_eq!(first_attached.observe(), second_attached.observe());
                    escaped_after = first_attached.observe();
                    let retained = first_attached.storage().retained_words();
                    memory = base_delivery_memory(
                        initial_live,
                        initial_retained,
                        logical,
                        retained,
                        retained,
                        retained - logical.escaped_words as usize,
                        retained + temporary,
                    );
                    let first_retired = first_attached.retire(&mut authority);
                    assert_eq!(first_retired.state(), AuthorityState::Retired);
                    assert_eq!(release_summary(&all_probes).release_successes, 0);
                    let second_retired = second_attached.retire(&mut authority);
                    assert_eq!(second_retired.state(), AuthorityState::Retired);
                }
                DeliveryCandidate::SlackSegmentAdoption => {
                    let mut attached =
                        unique.adopt_escape_segment(VM_ONE, &mut authority, &mut delivery);
                    attached.escape_root(&mut delivery);
                    escaped_after = attached.observe();
                    let retained = attached.storage().retained_words();
                    assert_eq!(retained, 16);
                    assert_eq!(logical.escaped_words, 9);
                    memory = base_delivery_memory(
                        initial_live,
                        initial_retained,
                        logical,
                        retained,
                        retained,
                        retained - logical.escaped_words as usize,
                        initial_retained + temporary,
                    );
                    let retired = attached.retire(&mut authority);
                    assert_eq!(retired.state(), AuthorityState::Retired);
                }
                DeliveryCandidate::SlackCollectorIntegration => {
                    let initial_retained = unique.storage.retained_words();
                    let mut attached = unique.attach(VM_ONE, &mut authority, &mut delivery);
                    attached.escape_root(&mut delivery);
                    let integrated = attached.integrate(VM_ONE, &mut authority, &mut delivery);
                    escaped_after = integrated.observe();
                    let retained = integrated.storage.retained_words();
                    assert_eq!(retained, 9);
                    memory = base_delivery_memory(
                        initial_live,
                        initial_retained,
                        logical,
                        initial_retained,
                        retained,
                        0,
                        initial_retained + retained + temporary,
                    );
                    let retired = integrated.retire(&mut authority);
                    assert_eq!(retired.state(), AuthorityState::Retired);
                }
                DeliveryCandidate::NormalDirectReceiver
                | DeliveryCandidate::NormalCrossVmBoundaryCopy => unreachable!(),
            }
            destination_vm = VM_ONE;
        }
    }

    let sender_after = sender_observation(&graph);
    let releases = release_summary(&all_probes);
    let packet = DeliveryPacket {
        candidate,
        shape,
        construction,
        logical,
        construction_work,
        authority,
        delivery,
        memory,
        sender_before,
        sender_after,
        escaped_before,
        escaped_after,
        releases,
        sender_observation_preserved: sender_before == sender_after,
        destination_vm,
    };
    assert!(packet.conserves(), "{}", candidate.name());
    packet
}

fn merge_construction(target: &mut ConstructionWork, source: ConstructionWork) {
    target.sizing_node_visits += source.sizing_node_visits;
    target.sizing_field_visits += source.sizing_field_visits;
    target.source_node_visits += source.source_node_visits;
    target.source_field_visits += source.source_field_visits;
    target.seal_node_visits += source.seal_node_visits;
    target.seal_field_visits += source.seal_field_visits;
    target.source_copy_passes += source.source_copy_passes;
    target.source_words_copied += source.source_words_copied;
    target.payload_allocations += source.payload_allocations;
    target.payload_words_written += source.payload_words_written;
    target.temporary_words_retained += source.temporary_words_retained;
    target.seal_words_copied += source.seal_words_copied;
    target.temporary_handles_written += source.temporary_handles_written;
    target.offset_references_written += source.offset_references_written;
    target.seal_swizzles += source.seal_swizzles;
    target.root_offsets_written += source.root_offsets_written;
    target.manifest_entries_recorded += source.manifest_entries_recorded;
    target.directed_edges_validated += source.directed_edges_validated;
}

#[must_use]
pub(super) fn collector_call_fragment_packet() -> CollectorCallFragmentPacket {
    let graph = collector_call_graph(VM_ONE);
    let plan = exact_plan(&graph);
    let roots = [
        plan.placements[1].location,
        plan.placements[2].location,
        plan.placements[3].location,
    ];
    let mut authority = AuthorityWork::default();
    let mut delivery = DeliveryWork::default();
    let builder = MutableBuilder::new(
        graph,
        ConstructionCandidate::ExactOffset,
        SourceAuthority::ConsumingBuilder,
        45_000,
        VM_ONE,
        false,
    );
    let (unique, construction, probes, temporary_words) = builder.seal(&mut authority);
    assert_eq!(temporary_words, 0);
    let built_words = unique.storage.live_words();
    let values_before = roots.map(|root| unique.observe(root));
    let aliases_before = unique.storage.alias_relations(&roots);
    let attached = unique.attach(VM_ONE, &mut authority, &mut delivery);
    let (integrated, rewritten_roots) =
        attached.integrate_roots(&roots, VM_ONE, &mut authority, &mut delivery);
    let values_after = core::array::from_fn(|index| integrated.observe_at(rewritten_roots[index]));
    let aliases_after = integrated.storage.alias_relations(&rewritten_roots);
    let integrated_words = integrated.storage.live_words();
    let retired = integrated.retire(&mut authority);
    assert_eq!(retired.state(), AuthorityState::Retired);
    assert_eq!(aliases_before, aliases_after);

    let packet = CollectorCallFragmentPacket {
        roots_built: roots.len() as u64,
        roots_integrated: rewritten_roots.len() as u64,
        built_words: built_words as u64,
        integrated_words: integrated_words as u64,
        integrated_references_swizzled: delivery.receiver_references_swizzled,
        root_offsets_rewritten: rewritten_roots.len() as u64,
        manifest_entries_transferred: delivery.manifest_entries_transferred,
        cross_root_alias_relations: aliases_after,
        construction,
        authority,
        delivery,
        values_before,
        values_after,
        releases: release_summary(&probes),
        peak_payload_bytes: ((built_words + integrated_words) * WORD_BYTES) as u64,
        receiver_retained_payload_bytes: (integrated_words * WORD_BYTES) as u64,
        manifest_metadata_bytes: (probes.len() * size_of::<ManifestMetadata>()) as u64,
    };
    assert!(packet.conserves());
    packet
}

#[must_use]
pub fn failed_builder_packet() -> FailurePacket {
    let graph = tiny_graph(VM_ONE);
    let plan = exact_plan(&graph);
    let map = manifest_segment_map(&graph, &plan);
    let (entries, probes) = pending_manifest(&graph, &map);
    let guard = AuthorityGuard::new(50_000, VM_ONE, AuthorityState::MutableBuilder);
    let ticket = guard.ticket(Location::new(0, 0));
    let mut authority = AuthorityWork::default();
    guard.transition(
        AuthorityState::MutableBuilder,
        AuthorityState::Retired,
        &mut authority,
    );
    drop(entries);
    record_stale(&guard, ticket, &mut authority);
    let packet = FailurePacket {
        entries_recorded: probes.len() as u64,
        authority,
        releases: release_summary(&probes),
    };
    assert_eq!(packet.entries_recorded, packet.releases.release_successes);
    assert_eq!(
        packet.releases.release_attempts,
        packet.releases.release_successes
    );
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_workloads_have_exact_sizes_aliases_and_manifests() {
        let tiny = tiny_graph(VM_ONE).logical_shape();
        assert_eq!(tiny.nodes, 2);
        assert_eq!(tiny.fields, 7);
        assert_eq!(tiny.words, 9);
        assert_eq!(tiny.internal_references, 2);
        assert_eq!(tiny.manifest_entries, 3);
        assert_eq!(tiny.alias_relations, 1);
        assert_eq!(tiny.escaped_words, 9);

        let normal = normal_graph(VM_ONE).logical_shape();
        assert_eq!(normal.nodes, 19);
        assert_eq!(normal.fields, 43);
        assert_eq!(normal.words, 62);
        assert_eq!(normal.internal_references, 21);
        assert_eq!(normal.manifest_entries, 3);
        assert_eq!(normal.alias_relations, 3);

        let slack = slack_graph(VM_ONE).logical_shape();
        assert_eq!(slack.nodes, 259);
        assert_eq!(slack.fields, 525);
        assert_eq!(slack.words, 784);
        assert_eq!(slack.internal_references, 260);
        assert_eq!(slack.manifest_entries, 6);
        assert_eq!(slack.live_manifest_entries_after_escape, 3);
        assert_eq!(slack.alias_relations, 2);
        assert_eq!(slack.escaped_words, 9);
        assert_eq!(slack.escaped_alias_relations, 1);
    }

    #[test]
    fn construction_candidates_conserve_semantics_and_exact_release() {
        for shape in MessageShape::ALL {
            let exact = construction_packet(shape, ConstructionCandidate::ExactOffset);
            for candidate in ConstructionCandidate::ALL {
                let packet = construction_packet(shape, candidate);
                assert!(packet.conserves());
                assert_eq!(packet.value, exact.value);
                assert_eq!(
                    packet.releases.release_successes,
                    packet.logical.manifest_entries
                );
                assert_eq!(packet.authority.mutable_to_unique, 1);
                assert_eq!(packet.authority.unique_to_retired, 1);
            }
        }
    }

    #[test]
    fn exact_and_seal_swizzle_share_flat_words_but_chunking_changes_only_refs() {
        for shape in MessageShape::ALL {
            let exact = construction_packet(shape, ConstructionCandidate::ExactOffset);
            let chunked = construction_packet(shape, ConstructionCandidate::ChunkedOffset);
            let swizzled = construction_packet(shape, ConstructionCandidate::SealTimeSwizzled);
            assert!(exact.flat_word_identity_with_exact);
            assert!(swizzled.flat_word_identity_with_exact);
            assert_eq!(swizzled.work.seal_words_copied, swizzled.logical.words);
            assert_eq!(
                swizzled.work.seal_swizzles,
                swizzled.logical.internal_references
            );
            assert_eq!(chunked.value, exact.value);
            assert_eq!(
                chunked.representation_independent_identity_words,
                chunked.logical.words - chunked.logical.internal_references
            );
        }
    }

    #[test]
    fn delivery_candidates_preserve_sender_and_escaped_value_semantics() {
        for candidate in DeliveryCandidate::ALL {
            let packet = delivery_packet(candidate);
            assert!(packet.conserves(), "{}", candidate.name());
            assert_eq!(packet.sender_before, packet.sender_after);
            assert_eq!(packet.escaped_before, packet.escaped_after);
            assert_eq!(
                packet.authority.stale_owner_checks,
                packet.authority.stale_owner_rejections
            );
        }
    }

    #[test]
    fn slack_leaders_bound_or_eliminate_dead_fragment_retention() {
        let retained = delivery_packet(DeliveryCandidate::SlackAttachedRetain);
        let adopted = delivery_packet(DeliveryCandidate::SlackSegmentAdoption);
        let integrated = delivery_packet(DeliveryCandidate::SlackCollectorIntegration);

        assert_eq!(retained.memory.escaped_live_bytes, 72);
        assert_eq!(retained.memory.escaped_retained_bytes, 6_272);
        assert_eq!(retained.memory.escaped_slack_bytes, 6_200);

        assert_eq!(adopted.memory.escaped_live_bytes, 72);
        assert_eq!(adopted.memory.escaped_retained_bytes, 128);
        assert_eq!(adopted.memory.escaped_slack_bytes, 56);
        assert_eq!(adopted.delivery.segments_adopted, 1);
        assert_eq!(adopted.delivery.segments_retired, 4);
        assert_eq!(adopted.releases.live_entry_releases, 3);
        assert_eq!(adopted.releases.dead_entry_releases, 3);

        assert_eq!(integrated.memory.escaped_live_bytes, 72);
        assert_eq!(integrated.memory.escaped_retained_bytes, 6_272);
        assert_eq!(integrated.memory.final_receiver_retained_bytes, 72);
        assert_eq!(integrated.memory.final_receiver_slack_bytes, 0);
        assert_eq!(integrated.delivery.receiver_words_copied, 9);
        assert_eq!(integrated.delivery.manifest_entries_transferred, 3);
        assert_eq!(integrated.releases.live_entry_releases, 3);
        assert_eq!(integrated.releases.dead_entry_releases, 3);
    }

    #[test]
    fn shared_owner_releases_manifest_only_after_final_attachment() {
        let packet = delivery_packet(DeliveryCandidate::NormalAttachedShared);
        assert_eq!(packet.authority.unique_to_shared, 1);
        assert_eq!(packet.authority.shared_to_attached, 2);
        assert_eq!(packet.authority.atomic_refcount_initializations, 1);
        assert_eq!(packet.authority.atomic_refcount_increments, 1);
        assert_eq!(packet.authority.atomic_refcount_decrements, 2);
        assert_eq!(packet.authority.shared_integration_rejections, 1);
        assert_eq!(packet.releases.release_successes, 3);
    }

    #[test]
    fn cross_vm_attach_rejects_and_boundary_copy_mints_destination_owner() {
        let packet = delivery_packet(DeliveryCandidate::NormalCrossVmBoundaryCopy);
        assert_eq!(packet.destination_vm, VM_TWO);
        assert_eq!(packet.delivery.boundary_copy_words, 62);
        assert_eq!(packet.delivery.boundary_manifest_entries_acquired, 3);
        assert!(packet.authority.vm_rejections >= 2);
        assert_eq!(packet.releases.release_successes, 6);
        assert_eq!(packet.releases.binary_releases, 2);
        assert_eq!(packet.releases.resource_releases, 2);
        assert_eq!(packet.releases.literal_releases, 2);
    }

    #[test]
    fn direct_construction_requires_consumed_or_fresh_unaliased_source() {
        let packet = delivery_packet(DeliveryCandidate::NormalDirectReceiver);
        assert_eq!(packet.authority.direct_sender_rejections, 1);
        assert_eq!(packet.authority.direct_alias_rejections, 1);
        assert_eq!(packet.authority.direct_construction_accepts, 2);
        assert_eq!(packet.construction_work.source_copy_passes, 0);
        assert_eq!(packet.construction_work.source_words_copied, 0);
    }

    #[test]
    fn failed_builder_releases_recorded_manifest_once_and_rejects_ticket() {
        let packet = failed_builder_packet();
        assert_eq!(packet.entries_recorded, 3);
        assert_eq!(packet.releases.release_attempts, 3);
        assert_eq!(packet.releases.release_successes, 3);
        assert_eq!(packet.releases.duplicate_release_attempts, 0);
        assert_eq!(packet.authority.mutable_to_retired, 1);
        assert_eq!(packet.authority.stale_owner_rejections, 1);
    }

    #[test]
    fn collector_call_fragment_integrates_nested_roots_through_one_authority() {
        let packet = collector_call_fragment_packet();
        assert!(packet.conserves());
        assert_eq!(packet.built_words, 29);
        assert_eq!(packet.integrated_words, 25);
        assert_eq!(packet.integrated_references_swizzled, 11);
        assert_eq!(packet.root_offsets_rewritten, 3);
        assert_eq!(packet.cross_root_alias_relations, 7);
        assert_eq!(packet.manifest_entries_transferred, 3);
        assert_eq!(packet.releases.release_successes, 3);
        assert_eq!(packet.peak_payload_bytes, 432);
        assert_eq!(packet.receiver_retained_payload_bytes, 200);
        assert_eq!(packet.manifest_metadata_bytes, 48);
    }

    #[test]
    fn metadata_costs_are_exact_rust_layouts() {
        assert_eq!(size_of::<Location>(), 8);
        assert_eq!(size_of::<ManifestMetadata>(), 16);
        assert_eq!(size_of::<SegmentMetadata>(), 16);
        assert_eq!(size_of::<MessageMetadata>(), 16);
        assert_eq!(size_of::<ProcessAttachmentMetadata>(), 16);
        assert_eq!(size_of::<OwnerTicket>(), 32);

        let chunked = construction_packet(
            MessageShape::SlackHeavy,
            ConstructionCandidate::ChunkedOffset,
        );
        assert_eq!(chunked.memory.live_payload_bytes, 6_272);
        assert_eq!(chunked.memory.retained_payload_bytes, 8_320);
        assert_eq!(chunked.memory.retained_slack_bytes, 2_048);
        assert_eq!(chunked.memory.segment_metadata_bytes, 80);
        assert_eq!(chunked.memory.manifest_metadata_bytes, 96);
        assert_eq!(chunked.memory.owner_ticket_bytes, 32);
        assert_eq!(chunked.memory.peak_payload_bytes, 8_320);

        let cross_vm = delivery_packet(DeliveryCandidate::NormalCrossVmBoundaryCopy);
        assert_eq!(cross_vm.memory.peak_retained_bytes, 992);
        assert_eq!(cross_vm.memory.manifest_metadata_bytes, 96);
    }
}
