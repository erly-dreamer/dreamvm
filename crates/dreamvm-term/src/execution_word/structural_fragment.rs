//! Consuming proof of one immutable Fragment-local tuple and cons DAG.
//!
//! This module deliberately stops below production Fragment ownership. The
//! candidate owns unpublished structural storage and is thread-bound. A
//! successful proof owns only immutable sealed segments, their compact start
//! metadata, and packed typed roots. The completed report returns separately.
//! It grants no projection, mutation, VM, generation, manifest, lifecycle,
//! carrier, transfer, attachment, integration, or collector authority.

use core::fmt;
use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::num::NonZeroU32;
use std::rc::Rc;

#[cfg(test)]
use std::sync::Arc;

use super::{
    DecodedFragmentStorageWord, ExecutionWordProof, FragmentReferenceKind, FragmentStorageWord,
    ObjectKind, SegmentId, WordCount, WordOffset,
};

const ROOT_SHAPE_BITS: u32 = 1;
const ROOT_SEGMENT_SHIFT: u32 = ROOT_SHAPE_BITS;
const ROOT_OFFSET_SHIFT: u32 = ROOT_SEGMENT_SHIFT + 28;
const SEGMENT_ID_BITS: u32 = 28;
const EMPTY_INDEX: usize = usize::MAX;
const TWO_COLOR_BITS: u64 = 2;
const START_KIND_BITS: u64 = 2;
const START_KINDS_PER_BYTE: usize = 4;
const START_KIND_MASK: u8 = 0b11;
const COMPACT_SEGMENT_LIMIT: usize = 512;
const COMPACT_SEGMENT_WORDS: u64 = 1_u64 << 24;
const COMPACT_COORDINATE_MAX: u64 = (1_u64 << 33) - 1;

/// Shape carried by one packed Fragment root location.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FragmentRootShape {
    /// Exact header word of a tuple.
    Boxed = 0,
    /// First word of a two-word cons cell.
    Cons = 1,
}

impl FragmentRootShape {
    const fn object_shape(self) -> FragmentObjectShape {
        match self {
            Self::Boxed => FragmentObjectShape::Tuple,
            Self::Cons => FragmentObjectShape::Cons,
        }
    }
}

/// One private packed Fragment root location.
///
/// The type has no raw constructor, bit projection, coordinate projection, or
/// conversion to a Fragment storage word. The proof facade is its only
/// constructor.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct FragmentRootLocation(u64);

const _: () = {
    assert!(size_of::<FragmentRootLocation>() == 8);
    assert!(align_of::<FragmentRootLocation>() == 8);
    assert!(ROOT_OFFSET_SHIFT + 33 <= 64);
};

impl FragmentRootLocation {
    const fn new(shape: FragmentRootShape, segment: SegmentId, offset: WordOffset) -> Self {
        Self(
            (offset.get() << ROOT_OFFSET_SHIFT)
                | ((segment.get() as u64) << ROOT_SEGMENT_SHIFT)
                | shape as u64,
        )
    }

    const fn shape(self) -> FragmentRootShape {
        if self.0 & 1 == 0 {
            FragmentRootShape::Boxed
        } else {
            FragmentRootShape::Cons
        }
    }

    const fn segment(self) -> u32 {
        ((self.0 >> ROOT_SEGMENT_SHIFT) & ((1_u64 << 28) - 1)) as u32
    }

    const fn offset(self) -> u64 {
        self.0 >> ROOT_OFFSET_SHIFT
    }
}

impl fmt::Debug for FragmentRootLocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FragmentRootLocation(..)")
    }
}

/// Admitted object shape in an unpublished structural ledger.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FragmentObjectShape {
    /// Canonical tuple header followed by term-bearing fields.
    Tuple,
    /// Two headerless term-bearing words.
    Cons,
}

impl FragmentObjectShape {
    const fn root_shape(self) -> FragmentRootShape {
        match self {
            Self::Tuple => FragmentRootShape::Boxed,
            Self::Cons => FragmentRootShape::Cons,
        }
    }
}

/// One exact object start in an unpublished segment ledger.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FragmentObjectStart {
    offset: WordOffset,
    shape: FragmentObjectShape,
}

impl FragmentObjectStart {
    const fn new(offset: WordOffset, shape: FragmentObjectShape) -> Self {
        Self { offset, shape }
    }
}

/// One unpublished structural segment input.
///
/// `words.len()` is the initialized allocation length. `published_words` is
/// the claimed dense extent. Seal requires them to be equal while preserving
/// any unused `words.capacity()` after that extent.
#[doc(hidden)]
pub struct StructuralFragmentSegment {
    id: SegmentId,
    published_words: WordCount,
    words: Vec<FragmentStorageWord>,
    object_starts: Vec<FragmentObjectStart>,
}

/// Thread-bound unpublished input to the structural Fragment seal.
///
/// Sealing consumes this value. Rejection never returns its storage.
#[doc(hidden)]
pub struct FragmentStorageSealCandidate {
    segments: Vec<StructuralFragmentSegment>,
    roots: Box<[FragmentRootLocation]>,
    _thread_bound: PhantomData<Rc<()>>,
    #[cfg(test)]
    drop_probe: Option<Arc<()>>,
}

/// One fixed structural rejection class.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructuralFragmentSealRejection {
    /// The packed root table was empty.
    ZeroRoots,
    /// Segment identity, extent, or initialized-length validation failed.
    SegmentOrExtent,
    /// The object ledger overlapped, left a gap, or exceeded an extent.
    ObjectCoverage,
    /// A header kind had no admitted immutable scanner.
    UnsupportedObjectKind,
    /// A header or term-bearing field was not canonical Fragment storage.
    MalformedWord,
    /// A root did not resolve to an exact object start and shape.
    RootTarget,
    /// A local field did not resolve to an exact object start and shape.
    EdgeTarget,
    /// Iterative traversal observed an edge to a gray object.
    Cycle,
    /// At least one initialized object was outside the root union.
    UnreachableObject,
    /// A temporary or final immutable metadata allocation failed.
    TemporaryAllocation,
    /// Checked observer arithmetic overflowed.
    CounterOverflow,
}

impl StructuralFragmentSealRejection {
    const COUNT: usize = 11;

    const fn index(self) -> usize {
        match self {
            Self::ZeroRoots => 0,
            Self::SegmentOrExtent => 1,
            Self::ObjectCoverage => 2,
            Self::UnsupportedObjectKind => 3,
            Self::MalformedWord => 4,
            Self::RootTarget => 5,
            Self::EdgeTarget => 6,
            Self::Cycle => 7,
            Self::UnreachableObject => 8,
            Self::TemporaryAllocation => 9,
            Self::CounterOverflow => 10,
        }
    }
}

/// Exact work, storage, and consuming-cleanup observation for one attempt.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralFragmentSealReport {
    /// Seal attempts represented by this report.
    pub seal_attempts: u64,
    /// Successful attempts represented by this report.
    pub seal_successes: u64,
    /// Rejected attempts represented by this report.
    pub seal_rejections: u64,
    rejection_buckets: [u64; StructuralFragmentSealRejection::COUNT],
    /// Segment records checked.
    pub segments_checked: u64,
    /// Packed roots checked.
    pub roots_checked: u64,
    /// Published words structurally scanned.
    pub published_words_scanned: u64,
    /// Objects admitted to the exact-start index.
    pub objects_indexed: u64,
    /// Admitted cons cells.
    pub cons_objects: u64,
    /// Admitted tuples.
    pub tuple_objects: u64,
    /// Objects rejected for an unsupported header kind.
    pub unsupported_objects: u64,
    /// Term-bearing fields decoded during layout validation.
    pub fields_decoded: u64,
    /// Local edges encountered during layout validation.
    pub layout_edges_examined: u64,
    /// Local edges resolved to an exact target and shape.
    pub local_edges_validated: u64,
    /// White objects entered by iterative traversal.
    pub traversal_objects_entered: u64,
    /// Local edges examined by iterative traversal.
    pub traversal_edges_examined: u64,
    /// Traversal edges that reached an already black object.
    pub shared_black_edges: u64,
    /// Traversal edges that reached a gray object.
    pub gray_cycle_edges: u64,
    /// White objects remaining after root traversal.
    pub unreachable_objects: u64,
    /// Words spanned by white objects after root traversal.
    pub unreachable_words: u64,
    /// Iterative traversal frame pushes.
    pub worklist_pushes: u64,
    /// Iterative traversal frame pops.
    pub worklist_pops: u64,
    /// Maximum simultaneous traversal frames.
    pub worklist_peak_len: u64,
    /// Initialized words in the candidate segment buffers.
    pub segment_live_words: u64,
    /// Allocated word capacity in candidate segment buffers.
    pub segment_capacity_words: u64,
    /// Allocated word capacity after the published extents.
    pub segment_slack_words: u64,
    /// Requested bytes occupied by initialized segment words.
    pub segment_live_requested_bytes: u64,
    /// Requested bytes reserved by segment word allocations.
    pub segment_capacity_requested_bytes: u64,
    /// Requested bytes reserved after initialized segment words.
    pub segment_slack_requested_bytes: u64,
    /// Packed root entries supplied by the candidate.
    pub root_count: u64,
    /// Requested bytes occupied by the candidate root table.
    pub root_requested_bytes: u64,
    /// Root bytes retained by a successful structural proof.
    pub retained_root_requested_bytes: u64,
    /// Object-ledger entries supplied by the builder.
    pub object_ledger_len: u64,
    /// Object-ledger entry capacity supplied by the builder.
    pub object_ledger_capacity: u64,
    /// Bytes in one builder object-ledger entry.
    pub object_ledger_element_bytes: u64,
    /// Requested bytes in all builder object ledgers.
    pub object_ledger_requested_bytes: u64,
    /// Published word positions represented by retained start metadata.
    pub start_index_word_len: u64,
    /// Word positions representable by the retained packed allocation.
    pub start_index_capacity_words: u64,
    /// Logical start-kind bits represented by the retained packed allocation.
    pub start_index_logical_bits: u64,
    /// Requested bytes retained by the packed exact-start allocation.
    pub start_index_requested_bytes: u64,
    /// Logical tri-color bits.
    pub color_state_logical_bits: u64,
    /// Physical tri-color byte entries.
    pub color_state_len: u64,
    /// Physical tri-color byte capacity.
    pub color_state_capacity: u64,
    /// Requested bytes in the physical tri-color allocation.
    pub color_state_requested_bytes: u64,
    /// Traversal frames remaining after the attempt.
    pub worklist_len: u64,
    /// Traversal frame capacity.
    pub worklist_capacity: u64,
    /// Bytes in one traversal frame.
    pub worklist_element_bytes: u64,
    /// Requested bytes in the traversal worklist allocation.
    pub worklist_requested_bytes: u64,
    /// Resolved local edge entries.
    pub adjacency_len: u64,
    /// Resolved local edge capacity.
    pub adjacency_capacity: u64,
    /// Bytes in one resolved local edge entry.
    pub adjacency_element_bytes: u64,
    /// Requested bytes in the resolved local edge allocation.
    pub adjacency_requested_bytes: u64,
    /// Requested bytes in object metadata, the segment directory, and roots.
    pub auxiliary_temporary_requested_bytes: u64,
    /// Maximum aggregate requested bytes in temporary heap allocations.
    pub temporary_requested_bytes_peak: u64,
    /// Temporary requested bytes retained after success.
    pub retained_temporary_requested_bytes: u64,
    /// Payload words copied during seal.
    pub payload_words_copied: u64,
    /// Local references rewritten during seal.
    pub references_swizzled: u64,
    /// Candidates consumed into structural success.
    pub candidates_consumed_into_success: u64,
    /// Candidates consumed by structural rejection.
    pub candidates_consumed_by_rejection: u64,
    /// Segment word allocations released after rejection.
    pub segment_allocations_released_after_rejection: u64,
    /// Packed root allocations released after rejection.
    pub root_allocations_released_after_rejection: u64,
    /// Structural cleanup attempts.
    pub structural_cleanup_attempts: u64,
    /// Successful structural cleanup attempts.
    pub structural_cleanup_successes: u64,
    /// Duplicate structural cleanup attempts.
    pub duplicate_structural_cleanup: u64,
}

impl StructuralFragmentSealReport {
    fn new() -> Self {
        Self {
            seal_attempts: 1,
            seal_successes: 0,
            seal_rejections: 0,
            rejection_buckets: [0; StructuralFragmentSealRejection::COUNT],
            segments_checked: 0,
            roots_checked: 0,
            published_words_scanned: 0,
            objects_indexed: 0,
            cons_objects: 0,
            tuple_objects: 0,
            unsupported_objects: 0,
            fields_decoded: 0,
            layout_edges_examined: 0,
            local_edges_validated: 0,
            traversal_objects_entered: 0,
            traversal_edges_examined: 0,
            shared_black_edges: 0,
            gray_cycle_edges: 0,
            unreachable_objects: 0,
            unreachable_words: 0,
            worklist_pushes: 0,
            worklist_pops: 0,
            worklist_peak_len: 0,
            segment_live_words: 0,
            segment_capacity_words: 0,
            segment_slack_words: 0,
            segment_live_requested_bytes: 0,
            segment_capacity_requested_bytes: 0,
            segment_slack_requested_bytes: 0,
            root_count: 0,
            root_requested_bytes: 0,
            retained_root_requested_bytes: 0,
            object_ledger_len: 0,
            object_ledger_capacity: 0,
            object_ledger_element_bytes: size_of::<FragmentObjectStart>() as u64,
            object_ledger_requested_bytes: 0,
            start_index_word_len: 0,
            start_index_capacity_words: 0,
            start_index_logical_bits: 0,
            start_index_requested_bytes: 0,
            color_state_logical_bits: 0,
            color_state_len: 0,
            color_state_capacity: 0,
            color_state_requested_bytes: 0,
            worklist_len: 0,
            worklist_capacity: 0,
            worklist_element_bytes: size_of::<WalkFrame>() as u64,
            worklist_requested_bytes: 0,
            adjacency_len: 0,
            adjacency_capacity: 0,
            adjacency_element_bytes: size_of::<usize>() as u64,
            adjacency_requested_bytes: 0,
            auxiliary_temporary_requested_bytes: 0,
            temporary_requested_bytes_peak: 0,
            retained_temporary_requested_bytes: 0,
            payload_words_copied: 0,
            references_swizzled: 0,
            candidates_consumed_into_success: 0,
            candidates_consumed_by_rejection: 0,
            segment_allocations_released_after_rejection: 0,
            root_allocations_released_after_rejection: 0,
            structural_cleanup_attempts: 0,
            structural_cleanup_successes: 0,
            duplicate_structural_cleanup: 0,
        }
    }

    /// Return the fixed rejection-bucket count for `reason`.
    #[must_use]
    pub const fn rejection_count(&self, reason: StructuralFragmentSealRejection) -> u64 {
        self.rejection_buckets[reason.index()]
    }
}

/// Consuming structural-seal failure without returned candidate storage.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralFragmentSealError {
    reason: StructuralFragmentSealRejection,
    report: StructuralFragmentSealReport,
}

impl StructuralFragmentSealError {
    /// Exact fixed rejection class.
    #[must_use]
    pub const fn reason(&self) -> StructuralFragmentSealRejection {
        self.reason
    }

    /// Exact completed observation for the rejected attempt.
    #[must_use]
    pub const fn report(&self) -> &StructuralFragmentSealReport {
        &self.report
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(
    dead_code,
    reason = "all two-bit states are part of the retained fail-closed index"
)]
enum PackedFragmentStartKind {
    None = 0,
    Tuple = 1,
    Cons = 2,
    Reserved = 3,
}

impl PackedFragmentStartKind {
    const fn from_shape(shape: FragmentObjectShape) -> Self {
        match shape {
            FragmentObjectShape::Tuple => Self::Tuple,
            FragmentObjectShape::Cons => Self::Cons,
        }
    }

    #[allow(
        dead_code,
        reason = "C1 retains the index before its production projection consumer"
    )]
    const fn decode(bits: u8) -> Self {
        match bits & START_KIND_MASK {
            0 => Self::None,
            1 => Self::Tuple,
            2 => Self::Cons,
            _ => Self::Reserved,
        }
    }
}

struct PackedFragmentStartIndex {
    bytes: Box<[u8]>,
}

#[cfg(test)]
std::thread_local! {
    static TRACK_PACKED_START_INDEX_DROPS: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    static PACKED_START_INDEX_DROPS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(test)]
impl Drop for PackedFragmentStartIndex {
    fn drop(&mut self) {
        TRACK_PACKED_START_INDEX_DROPS.with(|tracking| {
            if tracking.get() {
                PACKED_START_INDEX_DROPS.with(|drops| {
                    drops.set(drops.get().checked_add(1).expect("test drop count fits"));
                });
            }
        });
    }
}

impl PackedFragmentStartIndex {
    fn new(word_len: usize) -> Result<Self, StructuralFragmentSealRejection> {
        let byte_len = word_len
            .checked_add(START_KINDS_PER_BYTE - 1)
            .ok_or(StructuralFragmentSealRejection::CounterOverflow)?
            / START_KINDS_PER_BYTE;
        let mut bytes = Vec::new();
        reserve_exact(&mut bytes, byte_len)?;
        bytes.resize(byte_len, 0);
        Ok(Self {
            bytes: bytes.into_boxed_slice(),
        })
    }

    fn record(
        &mut self,
        word_len: usize,
        offset: usize,
        shape: FragmentObjectShape,
    ) -> Result<(), StructuralFragmentSealRejection> {
        if offset >= word_len {
            return Err(StructuralFragmentSealRejection::ObjectCoverage);
        }
        let byte_index = offset / START_KINDS_PER_BYTE;
        let shift = (offset % START_KINDS_PER_BYTE) * START_KIND_BITS as usize;
        let byte = self
            .bytes
            .get_mut(byte_index)
            .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
        let mask = START_KIND_MASK << shift;
        if *byte & mask != 0 {
            return Err(StructuralFragmentSealRejection::ObjectCoverage);
        }
        *byte |= (PackedFragmentStartKind::from_shape(shape) as u8) << shift;
        Ok(())
    }

    #[allow(
        dead_code,
        reason = "C1 retains the index before its production projection consumer"
    )]
    fn kind(&self, word_len: usize, offset: usize) -> PackedFragmentStartKind {
        if offset >= word_len {
            return PackedFragmentStartKind::None;
        }
        let byte_index = offset / START_KINDS_PER_BYTE;
        let shift = (offset % START_KINDS_PER_BYTE) * START_KIND_BITS as usize;
        self.bytes
            .get(byte_index)
            .map_or(PackedFragmentStartKind::None, |byte| {
                PackedFragmentStartKind::decode(*byte >> shift)
            })
    }

    const fn requested_bytes(&self) -> usize {
        self.bytes.len()
    }
}

/// One immutable tuple-and-cons segment with dense identity and exact starts.
struct SealedFragmentSegment {
    _id: SegmentId,
    _extent: WordCount,
    words: Vec<FragmentStorageWord>,
    start_index: PackedFragmentStartIndex,
}

impl SealedFragmentSegment {
    #[allow(
        dead_code,
        reason = "C1 retains exact-start validation before RegionSet projection"
    )]
    fn exact_start_shape(&self, offset: WordOffset) -> Option<FragmentObjectShape> {
        let extent = usize::try_from(self._extent.get()).ok()?;
        let offset = usize::try_from(offset.get()).ok()?;
        match self.start_index.kind(extent, offset) {
            PackedFragmentStartKind::None | PackedFragmentStartKind::Reserved => None,
            PackedFragmentStartKind::Tuple => {
                let header = match self.words.get(offset)?.decode().ok()? {
                    DecodedFragmentStorageWord::Header(header)
                        if header.kind() == ObjectKind::Tuple =>
                    {
                        header
                    }
                    _ => return None,
                };
                let payload_words = usize::try_from(header.payload_words()).ok()?;
                let end = offset.checked_add(1)?.checked_add(payload_words)?;
                (end <= extent && end <= self.words.len()).then_some(FragmentObjectShape::Tuple)
            }
            PackedFragmentStartKind::Cons => offset
                .checked_add(2)
                .filter(|end| *end <= extent && *end <= self.words.len())
                .map(|_| FragmentObjectShape::Cons),
        }
    }
}

/// Why a structurally valid tuple-and-cons proof cannot enter compact backing V1.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactTupleConsBackingRejection {
    /// The dense segment directory is empty or exceeds 512 entries.
    SegmentCount,
    /// A segment lost dense identity or exceeds the `2^24`-word stride.
    SegmentDirectory,
    /// The nonempty root table cannot use compact one-based ordinals.
    RootCount,
    /// A retained root no longer resolves to its exact start and shape.
    RootTarget,
}

impl fmt::Display for CompactTupleConsBackingRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::SegmentCount => "compact tuple/cons segment count is outside 1..=512",
            Self::SegmentDirectory => {
                "compact tuple/cons segment identity or extent exceeds its directory"
            }
            Self::RootCount => "compact tuple/cons root count is outside 1..=u32::MAX",
            Self::RootTarget => "compact tuple/cons root target is no longer exact",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for CompactTupleConsBackingRejection {}

/// Immutable first-version tuple-and-cons backing with a compact directory.
///
/// Its fields, segment directory, words, start indexes, coordinate resolution,
/// and mutation remain private. The lifecycle consumes a structural proof to
/// construct this owner without copying or rewriting payload words.
#[doc(hidden)]
pub struct CompactTupleConsBackingV1 {
    segments: Box<[SealedFragmentSegment]>,
    #[cfg(test)]
    _drop_probe: Option<Arc<()>>,
}

impl fmt::Debug for CompactTupleConsBackingV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompactTupleConsBackingV1")
            .finish_non_exhaustive()
    }
}

impl CompactTupleConsBackingV1 {
    pub(super) fn retained_requested_allocations(&self) -> u64 {
        segment_backing_allocation_count(&self.segments)
    }
}

#[cfg(test)]
pub(super) fn cyclic_compact_tuple_test_projection(
    drop_probe: Arc<()>,
) -> (CompactTupleConsBackingV1, ResolvedCompactTupleConsRoot) {
    let proof = super::execution_word_proof();
    let segment_id = SegmentId::new(1).expect("one is a valid test segment");
    let offset = WordOffset::new(0).expect("zero is a valid test offset");
    let words = vec![
        proof
            .fragment_header(ObjectKind::Tuple, 1)
            .expect("one-field tuple header is canonical"),
        proof.fragment_local(FragmentReferenceKind::Boxed, segment_id, offset),
    ];
    let mut start_index = PackedFragmentStartIndex::new(words.len())
        .expect("two-word test start index is representable");
    start_index
        .record(words.len(), 0, FragmentObjectShape::Tuple)
        .expect("zero is the sole test object start");
    let segment = SealedFragmentSegment {
        _id: segment_id,
        _extent: WordCount::new(2).expect("two is a valid test extent"),
        words,
        start_index,
    };
    (
        CompactTupleConsBackingV1 {
            segments: vec![segment].into_boxed_slice(),
            _drop_probe: Some(drop_probe),
        },
        ResolvedCompactTupleConsRoot {
            packed_coordinate: 0,
            shape: FragmentObjectShape::Tuple,
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ResolvedCompactTupleConsRoot {
    packed_coordinate: u64,
    shape: FragmentObjectShape,
}

impl ResolvedCompactTupleConsRoot {
    #[allow(
        dead_code,
        reason = "slice 2 proves resolution before RegionSet projection consumes it"
    )]
    pub(super) const fn packed_coordinate(self) -> u64 {
        self.packed_coordinate
    }

    #[allow(
        dead_code,
        reason = "slice 2 proves resolution before RegionSet projection consumes it"
    )]
    pub(super) const fn shape(self) -> FragmentObjectShape {
        self.shape
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompactTupleConsProjectionRejection {
    CoordinateOutsideBacking,
    NotObjectStart,
    ShapeMismatch,
    MalformedObject,
}

impl CompactTupleConsBackingV1 {
    pub(super) fn resolve_location(
        &self,
        location: FragmentRootLocation,
    ) -> Option<ResolvedCompactTupleConsRoot> {
        let segment_index = location.segment().checked_sub(1)?;
        let segment_index = usize::try_from(segment_index).ok()?;
        if segment_index >= COMPACT_SEGMENT_LIMIT {
            return None;
        }
        let local_word_offset = location.offset();
        if local_word_offset >= COMPACT_SEGMENT_WORDS {
            return None;
        }

        let segment = self.segments.get(segment_index)?;
        let expected_segment = u32::try_from(segment_index.checked_add(1)?).ok()?;
        if segment._id.get() != expected_segment {
            return None;
        }
        let offset = WordOffset::new(local_word_offset).ok()?;
        let shape = location.shape().object_shape();
        if segment.exact_start_shape(offset) != Some(shape) {
            return None;
        }
        let packed_coordinate = (u64::try_from(segment_index).ok()? << 24) | local_word_offset;
        if packed_coordinate > COMPACT_COORDINATE_MAX {
            return None;
        }
        Some(ResolvedCompactTupleConsRoot {
            packed_coordinate,
            shape,
        })
    }

    pub(super) fn resolve_packed_coordinate(
        &self,
        packed_coordinate: u64,
        shape: FragmentObjectShape,
    ) -> Result<ResolvedCompactTupleConsRoot, CompactTupleConsProjectionRejection> {
        if packed_coordinate > COMPACT_COORDINATE_MAX {
            return Err(CompactTupleConsProjectionRejection::CoordinateOutsideBacking);
        }
        let segment_index = usize::try_from(packed_coordinate >> 24)
            .map_err(|_| CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        let local_word_offset = packed_coordinate & (COMPACT_SEGMENT_WORDS - 1);
        let segment = self
            .segments
            .get(segment_index)
            .ok_or(CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        let expected_segment = u32::try_from(
            segment_index
                .checked_add(1)
                .ok_or(CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?,
        )
        .map_err(|_| CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        if segment._id.get() != expected_segment
            || local_word_offset >= segment._extent.get()
            || local_word_offset >= u64::try_from(segment.words.len()).unwrap_or(u64::MAX)
        {
            return Err(CompactTupleConsProjectionRejection::CoordinateOutsideBacking);
        }
        let offset = usize::try_from(local_word_offset)
            .map_err(|_| CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        let indexed_shape = match segment.start_index.kind(segment.words.len(), offset) {
            PackedFragmentStartKind::None | PackedFragmentStartKind::Reserved => {
                return Err(CompactTupleConsProjectionRejection::NotObjectStart);
            }
            PackedFragmentStartKind::Tuple => FragmentObjectShape::Tuple,
            PackedFragmentStartKind::Cons => FragmentObjectShape::Cons,
        };
        if indexed_shape != shape {
            return Err(CompactTupleConsProjectionRejection::ShapeMismatch);
        }
        let offset = WordOffset::new(local_word_offset)
            .map_err(|_| CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        if segment.exact_start_shape(offset) != Some(shape) {
            return Err(CompactTupleConsProjectionRejection::MalformedObject);
        }
        Ok(ResolvedCompactTupleConsRoot {
            packed_coordinate,
            shape,
        })
    }

    pub(super) fn resolve_reference(
        &self,
        reference: super::FragmentReference,
    ) -> Result<ResolvedCompactTupleConsRoot, CompactTupleConsProjectionRejection> {
        let segment_index = reference
            .segment()
            .get()
            .checked_sub(1)
            .ok_or(CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        if usize::try_from(segment_index)
            .ok()
            .is_none_or(|index| index >= COMPACT_SEGMENT_LIMIT)
            || reference.word_offset().get() >= COMPACT_SEGMENT_WORDS
        {
            return Err(CompactTupleConsProjectionRejection::CoordinateOutsideBacking);
        }
        let packed_coordinate = (u64::from(segment_index) << 24) | reference.word_offset().get();
        let shape = match reference.kind() {
            super::FragmentReferenceKind::Boxed => FragmentObjectShape::Tuple,
            super::FragmentReferenceKind::Cons => FragmentObjectShape::Cons,
        };
        self.resolve_packed_coordinate(packed_coordinate, shape)
    }

    pub(super) fn object_fields(
        &self,
        resolved: ResolvedCompactTupleConsRoot,
    ) -> Result<&[FragmentStorageWord], CompactTupleConsProjectionRejection> {
        let resolved =
            self.resolve_packed_coordinate(resolved.packed_coordinate, resolved.shape)?;
        let segment_index = usize::try_from(resolved.packed_coordinate >> 24)
            .map_err(|_| CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        let offset = usize::try_from(resolved.packed_coordinate & (COMPACT_SEGMENT_WORDS - 1))
            .map_err(|_| CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        let segment = self
            .segments
            .get(segment_index)
            .ok_or(CompactTupleConsProjectionRejection::CoordinateOutsideBacking)?;
        match resolved.shape {
            FragmentObjectShape::Tuple => {
                let header = match segment.words.get(offset).copied().and_then(|word| {
                    match word.decode().ok()? {
                        DecodedFragmentStorageWord::Header(header)
                            if header.kind() == ObjectKind::Tuple =>
                        {
                            Some(header)
                        }
                        _ => None,
                    }
                }) {
                    Some(header) => header,
                    None => return Err(CompactTupleConsProjectionRejection::MalformedObject),
                };
                let first = offset
                    .checked_add(1)
                    .ok_or(CompactTupleConsProjectionRejection::MalformedObject)?;
                let end = first
                    .checked_add(
                        usize::try_from(header.payload_words())
                            .map_err(|_| CompactTupleConsProjectionRejection::MalformedObject)?,
                    )
                    .ok_or(CompactTupleConsProjectionRejection::MalformedObject)?;
                segment
                    .words
                    .get(first..end)
                    .ok_or(CompactTupleConsProjectionRejection::MalformedObject)
            }
            FragmentObjectShape::Cons => segment
                .words
                .get(
                    offset
                        ..offset
                            .checked_add(2)
                            .ok_or(CompactTupleConsProjectionRejection::MalformedObject)?,
                )
                .ok_or(CompactTupleConsProjectionRejection::MalformedObject),
        }
    }
}

pub(super) struct ValidatedCompactRootTable {
    roots: Box<[FragmentRootLocation]>,
    count: NonZeroU32,
}

impl ValidatedCompactRootTable {
    pub(super) const fn count(&self) -> NonZeroU32 {
        self.count
    }

    pub(super) fn location(&self, ordinal: NonZeroU32) -> Option<FragmentRootLocation> {
        let index = usize::try_from(ordinal.get().checked_sub(1)?).ok()?;
        self.roots.get(index).copied()
    }

    pub(super) fn retained_requested_allocations(&self) -> u64 {
        root_table_allocation_count(&self.roots)
    }

    #[cfg(test)]
    pub(super) fn replace_location(
        &mut self,
        ordinal: NonZeroU32,
        location: FragmentRootLocation,
    ) -> Option<FragmentRootLocation> {
        let index = usize::try_from(ordinal.get().checked_sub(1)?).ok()?;
        let root = self.roots.get_mut(index)?;
        Some(core::mem::replace(root, location))
    }
}

pub(super) struct CompactTupleConsProofParts {
    backing: CompactTupleConsBackingV1,
    roots: ValidatedCompactRootTable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RetainedFragmentBackingReport {
    requested_bytes: u64,
    requested_allocations: u64,
}

impl RetainedFragmentBackingReport {
    pub(super) const fn requested_bytes(self) -> u64 {
        self.requested_bytes
    }

    pub(super) const fn requested_allocations(self) -> u64 {
        self.requested_allocations
    }
}

impl CompactTupleConsProofParts {
    pub(super) fn retained_backing_report(&self) -> Option<RetainedFragmentBackingReport> {
        retained_backing_report(&self.backing.segments, &self.roots.roots).ok()
    }

    #[cfg(test)]
    pub(super) fn retained_requested_bytes(&self) -> Option<u64> {
        self.retained_backing_report()
            .map(RetainedFragmentBackingReport::requested_bytes)
    }

    #[cfg(test)]
    pub(super) fn retained_requested_allocations(&self) -> Option<u64> {
        self.retained_backing_report()
            .map(RetainedFragmentBackingReport::requested_allocations)
    }

    pub(super) fn into_parts(self) -> (CompactTupleConsBackingV1, ValidatedCompactRootTable) {
        (self.backing, self.roots)
    }
}

/// Immutable proof that retained words and roots form one complete local DAG.
///
/// This type exposes no payload, root, or report projection, mutation, raw
/// reconstruction, owner lookup, lifecycle, or runtime join.
#[doc(hidden)]
pub struct ValidatedFragmentStorageProof {
    _segments: Box<[SealedFragmentSegment]>,
    _roots: Box<[FragmentRootLocation]>,
    #[cfg(test)]
    _drop_probe: Option<Arc<()>>,
}

impl ValidatedFragmentStorageProof {
    #[cfg(test)]
    pub(super) fn retained_requested_bytes(&self) -> Option<u64> {
        retained_backing_report(&self._segments, &self._roots)
            .map(RetainedFragmentBackingReport::requested_bytes)
            .ok()
    }

    #[cfg(test)]
    pub(super) fn retained_requested_allocations(&self) -> Option<u64> {
        retained_backing_report(&self._segments, &self._roots)
            .map(RetainedFragmentBackingReport::requested_allocations)
            .ok()
    }

    pub(super) fn into_compact_tuple_cons_backing(
        self,
    ) -> Result<CompactTupleConsProofParts, CompactTupleConsBackingRejection> {
        let Self {
            _segments: segments,
            _roots: roots,
            #[cfg(test)]
                _drop_probe: drop_probe,
        } = self;

        if segments.is_empty() || segments.len() > COMPACT_SEGMENT_LIMIT {
            return Err(CompactTupleConsBackingRejection::SegmentCount);
        }
        for (index, segment) in segments.iter().enumerate() {
            let expected = u32::try_from(
                index
                    .checked_add(1)
                    .ok_or(CompactTupleConsBackingRejection::SegmentDirectory)?,
            )
            .map_err(|_| CompactTupleConsBackingRejection::SegmentDirectory)?;
            let extent = segment._extent.get();
            let extent_matches_words = usize::try_from(extent)
                .ok()
                .is_some_and(|extent| extent == segment.words.len());
            if segment._id.get() != expected
                || extent == 0
                || extent > COMPACT_SEGMENT_WORDS
                || !extent_matches_words
            {
                return Err(CompactTupleConsBackingRejection::SegmentDirectory);
            }
        }

        let count = u32::try_from(roots.len())
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or(CompactTupleConsBackingRejection::RootCount)?;
        let backing = CompactTupleConsBackingV1 {
            segments,
            #[cfg(test)]
            _drop_probe: drop_probe,
        };
        if roots
            .iter()
            .any(|root| backing.resolve_location(*root).is_none())
        {
            return Err(CompactTupleConsBackingRejection::RootTarget);
        }
        Ok(CompactTupleConsProofParts {
            backing,
            roots: ValidatedCompactRootTable { roots, count },
        })
    }

    #[cfg(test)]
    fn exact_start_shape(
        &self,
        segment: SegmentId,
        offset: WordOffset,
    ) -> Option<FragmentObjectShape> {
        let dense_index = usize::try_from(segment.get().checked_sub(1)?).ok()?;
        let sealed = self._segments.get(dense_index)?;
        (sealed._id == segment)
            .then(|| sealed.exact_start_shape(offset))
            .flatten()
    }
}

impl fmt::Debug for ValidatedFragmentStorageProof {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ValidatedFragmentStorageProof")
            .finish_non_exhaustive()
    }
}

/// Successful structural seal with cold observation separate from backing.
#[doc(hidden)]
pub struct StructuralFragmentSealSuccess {
    proof: ValidatedFragmentStorageProof,
    report: StructuralFragmentSealReport,
}

impl StructuralFragmentSealSuccess {
    /// Exact completed observation for the successful attempt.
    #[must_use]
    pub const fn report(&self) -> &StructuralFragmentSealReport {
        &self.report
    }

    /// Split runtime backing from the cold attempt observation.
    #[must_use]
    pub fn into_parts(self) -> (ValidatedFragmentStorageProof, StructuralFragmentSealReport) {
        (self.proof, self.report)
    }
}

impl fmt::Debug for StructuralFragmentSealSuccess {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StructuralFragmentSealSuccess")
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}

impl ExecutionWordProof {
    /// Pack one proof-only typed Fragment root location.
    #[must_use]
    pub const fn fragment_root_location(
        &self,
        shape: FragmentRootShape,
        segment: SegmentId,
        offset: WordOffset,
    ) -> FragmentRootLocation {
        FragmentRootLocation::new(shape, segment, offset)
    }

    /// Record one exact proof-only object start.
    #[must_use]
    pub const fn fragment_object_start(
        &self,
        offset: WordOffset,
        shape: FragmentObjectShape,
    ) -> FragmentObjectStart {
        FragmentObjectStart::new(offset, shape)
    }

    /// Bind one unpublished word buffer to its claimed extent and ledger.
    #[must_use]
    pub fn structural_fragment_segment(
        &self,
        id: SegmentId,
        published_words: WordCount,
        words: Vec<FragmentStorageWord>,
        object_starts: Vec<FragmentObjectStart>,
    ) -> StructuralFragmentSegment {
        StructuralFragmentSegment {
            id,
            published_words,
            words,
            object_starts,
        }
    }

    /// Bind structural segments and packed roots into one consuming candidate.
    #[must_use]
    pub fn fragment_storage_seal_candidate(
        &self,
        segments: Vec<StructuralFragmentSegment>,
        roots: Vec<FragmentRootLocation>,
    ) -> FragmentStorageSealCandidate {
        FragmentStorageSealCandidate {
            segments,
            roots: roots.into_boxed_slice(),
            _thread_bound: PhantomData,
            #[cfg(test)]
            drop_probe: None,
        }
    }
}

#[derive(Clone, Copy)]
struct ObjectMetadata {
    shape: FragmentObjectShape,
    span_words: u64,
    segment_index: usize,
    field_start: usize,
    field_count: usize,
    adjacency_start: usize,
    adjacency_len: usize,
}

#[derive(Clone, Copy)]
struct IndexedSegment {
    start_lookup_base: usize,
    published_words: usize,
}

#[derive(Clone, Copy)]
struct SegmentDirectoryNode {
    children: [usize; 2],
    segment_index: usize,
}

impl SegmentDirectoryNode {
    const EMPTY: Self = Self {
        children: [EMPTY_INDEX; 2],
        segment_index: EMPTY_INDEX,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ObjectColor {
    White,
    Gray,
    Black,
}

#[derive(Clone, Copy)]
struct WalkFrame {
    object_index: usize,
    next_edge: usize,
}

#[derive(Default)]
struct TemporaryUsage {
    ledger: u64,
    start_lookup: u64,
    object_metadata: u64,
    segment_directory: u64,
    segment_extents: u64,
    adjacency: u64,
    root_targets: u64,
    colors: u64,
    worklist: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SealFault {
    None,
    #[cfg(test)]
    ObjectIndexAllocation,
    #[cfg(test)]
    ColorAllocation,
    #[cfg(test)]
    WorklistAllocation,
    #[cfg(test)]
    SealedStartIndexAllocation,
    #[cfg(test)]
    CounterOverflow,
}

impl TemporaryUsage {
    fn total(&self) -> Result<u64, StructuralFragmentSealRejection> {
        [
            self.ledger,
            self.start_lookup,
            self.object_metadata,
            self.segment_directory,
            self.segment_extents,
            self.adjacency,
            self.root_targets,
            self.colors,
            self.worklist,
        ]
        .into_iter()
        .try_fold(0_u64, |sum, bytes| {
            sum.checked_add(bytes)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)
        })
    }

    fn observe(
        &self,
        report: &mut StructuralFragmentSealReport,
    ) -> Result<(), StructuralFragmentSealRejection> {
        let total = self.total()?;
        report.temporary_requested_bytes_peak = report.temporary_requested_bytes_peak.max(total);
        report.auxiliary_temporary_requested_bytes = [
            self.start_lookup,
            self.object_metadata,
            self.segment_directory,
            self.segment_extents,
            self.root_targets,
        ]
        .into_iter()
        .try_fold(0_u64, |sum, bytes| {
            sum.checked_add(bytes)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)
        })?;
        Ok(())
    }
}

fn usize_u64(value: usize) -> Result<u64, StructuralFragmentSealRejection> {
    u64::try_from(value).map_err(|_| StructuralFragmentSealRejection::CounterOverflow)
}

fn requested_bytes<T>(capacity: usize) -> Result<u64, StructuralFragmentSealRejection> {
    usize_u64(capacity)?
        .checked_mul(size_of::<T>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)
}

fn add(counter: &mut u64, value: u64) -> Result<(), StructuralFragmentSealRejection> {
    *counter = counter
        .checked_add(value)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    Ok(())
}

fn reserve_exact<T>(
    values: &mut Vec<T>,
    additional: usize,
) -> Result<(), StructuralFragmentSealRejection> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)
}

fn reserve_one<T>(values: &mut Vec<T>) -> Result<(), StructuralFragmentSealRejection> {
    if values.len() == values.capacity() {
        values
            .try_reserve(1)
            .map_err(|_| StructuralFragmentSealRejection::TemporaryAllocation)?;
    }
    Ok(())
}

fn insert_segment(
    directory: &mut Vec<SegmentDirectoryNode>,
    segment: SegmentId,
    segment_index: usize,
) -> Result<(), StructuralFragmentSealRejection> {
    let mut node_index = 0_usize;
    for shift in (0..SEGMENT_ID_BITS).rev() {
        let branch = ((segment.get() >> shift) & 1) as usize;
        let child = directory[node_index].children[branch];
        if child == EMPTY_INDEX {
            reserve_one(directory)?;
            let new_child = directory.len();
            directory.push(SegmentDirectoryNode::EMPTY);
            directory[node_index].children[branch] = new_child;
            node_index = new_child;
        } else {
            node_index = child;
        }
    }
    if directory[node_index].segment_index != EMPTY_INDEX {
        return Err(StructuralFragmentSealRejection::SegmentOrExtent);
    }
    directory[node_index].segment_index = segment_index;
    Ok(())
}

fn find_segment(directory: &[SegmentDirectoryNode], segment: u32) -> Option<usize> {
    let mut node_index = 0_usize;
    for shift in (0..SEGMENT_ID_BITS).rev() {
        let branch = ((segment >> shift) & 1) as usize;
        node_index = *directory.get(node_index)?.children.get(branch)?;
        if node_index == EMPTY_INDEX {
            return None;
        }
    }
    let segment_index = directory.get(node_index)?.segment_index;
    (segment_index != EMPTY_INDEX).then_some(segment_index)
}

fn normalize_dense_segments(
    segments: &mut [StructuralFragmentSegment],
) -> Result<(), StructuralFragmentSealRejection> {
    for index in 0..segments.len() {
        let expected = u32::try_from(
            index
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
        )
        .map_err(|_| StructuralFragmentSealRejection::SegmentOrExtent)?;
        loop {
            let id = segments[index].id.get();
            if id == expected {
                break;
            }
            let destination = usize::try_from(
                id.checked_sub(1)
                    .ok_or(StructuralFragmentSealRejection::SegmentOrExtent)?,
            )
            .map_err(|_| StructuralFragmentSealRejection::SegmentOrExtent)?;
            let destination_segment = segments
                .get(destination)
                .ok_or(StructuralFragmentSealRejection::SegmentOrExtent)?;
            if destination_segment.id.get() == id {
                return Err(StructuralFragmentSealRejection::SegmentOrExtent);
            }
            segments.swap(index, destination);
        }
    }
    Ok(())
}

impl FragmentStorageSealCandidate {
    #[cfg(test)]
    pub(super) fn install_drop_probe(&mut self, probe: Arc<()>) {
        self.drop_probe = Some(probe);
    }

    /// Consume and validate the unpublished structural storage.
    ///
    /// # Errors
    ///
    /// Returns one typed structural rejection and its exact attempt report.
    /// Candidate storage is consumed and released rather than returned.
    #[allow(
        clippy::result_large_err,
        reason = "the proof-only rejection returns its complete exact counter packet"
    )]
    pub fn seal(self) -> Result<StructuralFragmentSealSuccess, StructuralFragmentSealError> {
        self.seal_with_fault(SealFault::None)
    }

    #[allow(
        clippy::result_large_err,
        reason = "test faults preserve the same complete rejection observation"
    )]
    fn seal_with_fault(
        self,
        fault: SealFault,
    ) -> Result<StructuralFragmentSealSuccess, StructuralFragmentSealError> {
        let Self {
            mut segments,
            roots,
            _thread_bound: _,
            #[cfg(test)]
            drop_probe,
        } = self;

        let mut report = StructuralFragmentSealReport::new();
        let segment_allocations = segments
            .iter()
            .filter(|segment| segment.words.capacity() != 0)
            .count();
        let root_allocations = usize::from(!roots.is_empty());

        let validation = validate_candidate(&mut segments, &roots, &mut report, fault);
        if let Err(reason) = validation {
            return Err(reject(
                reason,
                report,
                segment_allocations,
                root_allocations,
            ));
        }

        let sealed_segments = match seal_validated_segments(segments, &mut report, fault) {
            Ok(segments) => segments,
            Err(reason) => {
                return Err(reject(
                    reason,
                    report,
                    segment_allocations,
                    root_allocations,
                ));
            }
        };
        match retained_backing_report(&sealed_segments, &roots) {
            Ok(_) => {}
            Err(reason) => {
                return Err(reject(
                    reason,
                    report,
                    segment_allocations,
                    root_allocations,
                ));
            }
        };

        report.seal_successes = 1;
        report.candidates_consumed_into_success = 1;
        report.retained_root_requested_bytes = report.root_requested_bytes;
        report.retained_temporary_requested_bytes = 0;
        debug_assert_eq!(report.payload_words_copied, 0);
        debug_assert_eq!(report.references_swizzled, 0);

        Ok(StructuralFragmentSealSuccess {
            proof: ValidatedFragmentStorageProof {
                _segments: sealed_segments,
                _roots: roots,
                #[cfg(test)]
                _drop_probe: drop_probe,
            },
            report,
        })
    }
}

fn seal_validated_segments(
    segments: Vec<StructuralFragmentSegment>,
    report: &mut StructuralFragmentSealReport,
    fault: SealFault,
) -> Result<Box<[SealedFragmentSegment]>, StructuralFragmentSealRejection> {
    let mut sealed = Vec::new();
    reserve_exact(&mut sealed, segments.len())?;
    for segment in segments {
        #[cfg(not(test))]
        let _ = fault;

        let published_words = usize::try_from(segment.published_words.get())
            .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
        let mut start_index = PackedFragmentStartIndex::new(published_words)?;
        for object in &segment.object_starts {
            let offset = usize::try_from(object.offset.get())
                .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;
            start_index.record(published_words, offset, object.shape)?;
        }
        #[cfg(test)]
        if fault == SealFault::SealedStartIndexAllocation && !sealed.is_empty() {
            return Err(StructuralFragmentSealRejection::TemporaryAllocation);
        }

        add(
            &mut report.start_index_word_len,
            usize_u64(published_words)?,
        )?;
        add(
            &mut report.start_index_logical_bits,
            usize_u64(published_words)?
                .checked_mul(START_KIND_BITS)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
        )?;
        let requested_bytes = usize_u64(start_index.requested_bytes())?;
        add(&mut report.start_index_requested_bytes, requested_bytes)?;
        add(
            &mut report.start_index_capacity_words,
            requested_bytes
                .checked_mul(START_KINDS_PER_BYTE as u64)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
        )?;
        sealed.push(SealedFragmentSegment {
            _id: segment.id,
            _extent: segment.published_words,
            words: segment.words,
            start_index,
        });
    }
    Ok(sealed.into_boxed_slice())
}

fn retained_backing_report(
    segments: &[SealedFragmentSegment],
    roots: &[FragmentRootLocation],
) -> Result<RetainedFragmentBackingReport, StructuralFragmentSealRejection> {
    let mut bytes = requested_bytes::<SealedFragmentSegment>(segments.len())?;
    let allocations = segment_backing_allocation_count(segments)
        .checked_add(root_table_allocation_count(roots))
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    add(
        &mut bytes,
        usize_u64(roots.len())?
            .checked_mul(size_of::<FragmentRootLocation>() as u64)
            .ok_or(StructuralFragmentSealRejection::CounterOverflow)?,
    )?;
    for segment in segments {
        add(
            &mut bytes,
            requested_bytes::<FragmentStorageWord>(segment.words.capacity())?,
        )?;
        add(
            &mut bytes,
            usize_u64(segment.start_index.requested_bytes())?,
        )?;
    }
    Ok(RetainedFragmentBackingReport {
        requested_bytes: bytes,
        requested_allocations: allocations,
    })
}

fn segment_backing_allocation_count(segments: &[SealedFragmentSegment]) -> u64 {
    segments
        .iter()
        .fold(u64::from(!segments.is_empty()), |allocations, segment| {
            allocations
                .saturating_add(u64::from(segment.words.capacity() != 0))
                .saturating_add(u64::from(segment.start_index.requested_bytes() != 0))
        })
}

fn root_table_allocation_count(roots: &[FragmentRootLocation]) -> u64 {
    u64::from(!roots.is_empty())
}

fn reject(
    reason: StructuralFragmentSealRejection,
    mut report: StructuralFragmentSealReport,
    segment_allocations: usize,
    root_allocations: usize,
) -> StructuralFragmentSealError {
    report.seal_rejections = 1;
    report.rejection_buckets[reason.index()] = 1;
    report.candidates_consumed_by_rejection = 1;
    report.segment_allocations_released_after_rejection =
        u64::try_from(segment_allocations).unwrap_or(u64::MAX);
    report.root_allocations_released_after_rejection =
        u64::try_from(root_allocations).unwrap_or(u64::MAX);
    report.structural_cleanup_attempts = 1;
    report.structural_cleanup_successes = 1;
    report.retained_root_requested_bytes = 0;
    report.retained_temporary_requested_bytes = 0;
    report.start_index_word_len = 0;
    report.start_index_capacity_words = 0;
    report.start_index_logical_bits = 0;
    report.start_index_requested_bytes = 0;
    StructuralFragmentSealError { reason, report }
}

fn validate_candidate(
    segments: &mut [StructuralFragmentSegment],
    roots: &[FragmentRootLocation],
    report: &mut StructuralFragmentSealReport,
    fault: SealFault,
) -> Result<(), StructuralFragmentSealRejection> {
    let mut temporary = TemporaryUsage::default();
    initialize_storage_report(segments, roots, report, &mut temporary)?;

    #[cfg(test)]
    if fault == SealFault::CounterOverflow {
        return Err(StructuralFragmentSealRejection::CounterOverflow);
    }

    if roots.is_empty() {
        return Err(StructuralFragmentSealRejection::ZeroRoots);
    }
    if segments.is_empty() {
        return Err(StructuralFragmentSealRejection::SegmentOrExtent);
    }
    normalize_dense_segments(segments)?;

    let object_count = segments.iter().try_fold(0_usize, |count, segment| {
        count
            .checked_add(segment.object_starts.len())
            .ok_or(StructuralFragmentSealRejection::CounterOverflow)
    })?;
    let published_word_count = usize::try_from(report.segment_live_words)
        .map_err(|_| StructuralFragmentSealRejection::CounterOverflow)?;

    #[cfg(test)]
    if fault == SealFault::ObjectIndexAllocation {
        return Err(StructuralFragmentSealRejection::TemporaryAllocation);
    }

    let mut start_lookup = Vec::new();
    reserve_exact(&mut start_lookup, published_word_count)?;
    start_lookup.resize(published_word_count, EMPTY_INDEX);
    temporary.start_lookup = requested_bytes::<usize>(start_lookup.capacity())?;

    let mut objects = Vec::new();
    reserve_exact(&mut objects, object_count)?;
    temporary.object_metadata = requested_bytes::<ObjectMetadata>(objects.capacity())?;

    let mut directory = Vec::new();
    let maximum_directory_nodes = segments
        .len()
        .checked_mul(SEGMENT_ID_BITS as usize)
        .and_then(|nodes| nodes.checked_add(1))
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    reserve_exact(&mut directory, maximum_directory_nodes)?;
    directory.push(SegmentDirectoryNode::EMPTY);
    let mut indexed_segments = Vec::new();
    reserve_exact(&mut indexed_segments, segments.len())?;
    temporary.segment_directory = requested_bytes::<SegmentDirectoryNode>(directory.capacity())?;
    temporary.segment_extents = requested_bytes::<IndexedSegment>(indexed_segments.capacity())?;
    temporary.observe(report)?;

    index_segments(
        segments,
        &mut directory,
        &mut indexed_segments,
        &mut start_lookup,
        &mut objects,
        report,
    )?;

    let mut adjacency = Vec::new();
    scan_all_fields(
        segments,
        &mut objects,
        &directory,
        &indexed_segments,
        &start_lookup,
        &mut adjacency,
        report,
        &mut temporary,
    )?;
    report.adjacency_len = usize_u64(adjacency.len())?;
    report.adjacency_capacity = usize_u64(adjacency.capacity())?;
    report.adjacency_requested_bytes = requested_bytes::<usize>(adjacency.capacity())?;

    let mut root_targets = Vec::new();
    reserve_exact(&mut root_targets, roots.len())?;
    temporary.root_targets = requested_bytes::<usize>(root_targets.capacity())?;
    temporary.observe(report)?;
    for root in roots.iter().copied() {
        let target = resolve_target(
            &directory,
            &indexed_segments,
            &start_lookup,
            &objects,
            root.segment(),
            root.offset(),
            root.shape(),
        )
        .ok_or(StructuralFragmentSealRejection::RootTarget)?;
        root_targets.push(target);
        add(&mut report.roots_checked, 1)?;
    }

    #[cfg(test)]
    if fault == SealFault::ColorAllocation {
        return Err(StructuralFragmentSealRejection::TemporaryAllocation);
    }

    let mut colors = Vec::new();
    reserve_exact(&mut colors, objects.len())?;
    colors.resize(objects.len(), ObjectColor::White);
    report.color_state_logical_bits = usize_u64(objects.len())?
        .checked_mul(TWO_COLOR_BITS)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.color_state_len = usize_u64(colors.len())?;
    report.color_state_capacity = usize_u64(colors.capacity())?;
    report.color_state_requested_bytes = requested_bytes::<ObjectColor>(colors.capacity())?;
    temporary.colors = report.color_state_requested_bytes;
    temporary.observe(report)?;

    let mut worklist = Vec::new();
    traverse_roots(
        &objects,
        &adjacency,
        &root_targets,
        &mut colors,
        &mut worklist,
        report,
        &mut temporary,
        fault,
    )?;

    report.worklist_len = usize_u64(worklist.len())?;
    report.worklist_capacity = usize_u64(worklist.capacity())?;
    report.worklist_requested_bytes = requested_bytes::<WalkFrame>(worklist.capacity())?;
    report.retained_temporary_requested_bytes = 0;
    Ok(())
}

fn initialize_storage_report(
    segments: &[StructuralFragmentSegment],
    roots: &[FragmentRootLocation],
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
) -> Result<(), StructuralFragmentSealRejection> {
    report.root_count = usize_u64(roots.len())?;
    report.root_requested_bytes = usize_u64(roots.len())?
        .checked_mul(size_of::<FragmentRootLocation>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;

    for segment in segments {
        add(
            &mut report.segment_live_words,
            usize_u64(segment.words.len())?,
        )?;
        add(
            &mut report.segment_capacity_words,
            usize_u64(segment.words.capacity())?,
        )?;
        add(
            &mut report.object_ledger_len,
            usize_u64(segment.object_starts.len())?,
        )?;
        add(
            &mut report.object_ledger_capacity,
            usize_u64(segment.object_starts.capacity())?,
        )?;
        add(
            &mut report.object_ledger_requested_bytes,
            requested_bytes::<FragmentObjectStart>(segment.object_starts.capacity())?,
        )?;
    }
    report.segment_slack_words = report
        .segment_capacity_words
        .checked_sub(report.segment_live_words)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.segment_live_requested_bytes = report
        .segment_live_words
        .checked_mul(size_of::<FragmentStorageWord>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.segment_capacity_requested_bytes = report
        .segment_capacity_words
        .checked_mul(size_of::<FragmentStorageWord>() as u64)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    report.segment_slack_requested_bytes = report
        .segment_capacity_requested_bytes
        .checked_sub(report.segment_live_requested_bytes)
        .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    temporary.ledger = report.object_ledger_requested_bytes;
    temporary.observe(report)
}

fn index_segments(
    segments: &[StructuralFragmentSegment],
    directory: &mut Vec<SegmentDirectoryNode>,
    indexed_segments: &mut Vec<IndexedSegment>,
    start_lookup: &mut [usize],
    objects: &mut Vec<ObjectMetadata>,
    report: &mut StructuralFragmentSealReport,
) -> Result<(), StructuralFragmentSealRejection> {
    let mut start_lookup_base = 0_usize;
    for (segment_index, segment) in segments.iter().enumerate() {
        add(&mut report.segments_checked, 1)?;
        let published = usize::try_from(segment.published_words.get())
            .map_err(|_| StructuralFragmentSealRejection::SegmentOrExtent)?;
        if published == 0 || segment.words.len() != published || segment.object_starts.is_empty() {
            return Err(StructuralFragmentSealRejection::SegmentOrExtent);
        }
        insert_segment(directory, segment.id, segment_index)?;
        indexed_segments.push(IndexedSegment {
            start_lookup_base,
            published_words: published,
        });

        let mut expected_start = 0_usize;
        for object in &segment.object_starts {
            let start = usize::try_from(object.offset.get())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            if start != expected_start || start >= published {
                return Err(StructuralFragmentSealRejection::ObjectCoverage);
            }
            let (field_start, field_count, span) =
                scan_object_layout(segment, object, start, published, report)?;
            let end = start
                .checked_add(span)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            if end > published {
                return Err(StructuralFragmentSealRejection::ObjectCoverage);
            }
            let object_index = objects.len();
            let lookup_index = start_lookup_base
                .checked_add(start)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
            let lookup = start_lookup
                .get_mut(lookup_index)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            debug_assert_eq!(*lookup, EMPTY_INDEX);
            *lookup = object_index;
            objects.push(ObjectMetadata {
                shape: object.shape,
                span_words: usize_u64(span)?,
                segment_index,
                field_start,
                field_count,
                adjacency_start: 0,
                adjacency_len: 0,
            });
            add(&mut report.objects_indexed, 1)?;
            expected_start = end;
        }
        if expected_start != published {
            return Err(StructuralFragmentSealRejection::ObjectCoverage);
        }
        start_lookup_base = start_lookup_base
            .checked_add(published)
            .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
    }
    debug_assert_eq!(start_lookup_base, start_lookup.len());
    Ok(())
}

fn scan_object_layout(
    segment: &StructuralFragmentSegment,
    object: &FragmentObjectStart,
    start: usize,
    published: usize,
    report: &mut StructuralFragmentSealReport,
) -> Result<(usize, usize, usize), StructuralFragmentSealRejection> {
    let (field_start, field_count, span) = match object.shape {
        FragmentObjectShape::Cons => {
            add(&mut report.cons_objects, 1)?;
            (start, 2_usize, 2_usize)
        }
        FragmentObjectShape::Tuple => {
            let header_word = segment
                .words
                .get(start)
                .copied()
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            add(&mut report.published_words_scanned, 1)?;
            let header = match header_word.decode() {
                Ok(DecodedFragmentStorageWord::Header(header)) => header,
                _ => return Err(StructuralFragmentSealRejection::MalformedWord),
            };
            if header.kind() != ObjectKind::Tuple {
                add(&mut report.unsupported_objects, 1)?;
                return Err(StructuralFragmentSealRejection::UnsupportedObjectKind);
            }
            add(&mut report.tuple_objects, 1)?;
            let field_count = usize::try_from(header.payload_words())
                .map_err(|_| StructuralFragmentSealRejection::ObjectCoverage)?;
            let span = field_count
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
            (start + 1, field_count, span)
        }
    };

    let field_end = field_start
        .checked_add(field_count)
        .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
    if field_end > published {
        return Err(StructuralFragmentSealRejection::ObjectCoverage);
    }
    Ok((field_start, field_count, span))
}

#[allow(clippy::too_many_arguments)]
fn scan_all_fields(
    segments: &[StructuralFragmentSegment],
    objects: &mut [ObjectMetadata],
    directory: &[SegmentDirectoryNode],
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
    adjacency: &mut Vec<usize>,
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
) -> Result<(), StructuralFragmentSealRejection> {
    for object_index in 0..objects.len() {
        let object = objects[object_index];
        let segment = &segments[object.segment_index];
        let field_end = object
            .field_start
            .checked_add(object.field_count)
            .ok_or(StructuralFragmentSealRejection::ObjectCoverage)?;
        let adjacency_start = adjacency.len();
        for word in &segment.words[object.field_start..field_end] {
            add(&mut report.published_words_scanned, 1)?;
            add(&mut report.fields_decoded, 1)?;
            match word.decode() {
                Ok(
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::Nil,
                ) => {}
                Ok(DecodedFragmentStorageWord::Local(reference)) => {
                    add(&mut report.layout_edges_examined, 1)?;
                    let expected_shape = match reference.kind() {
                        FragmentReferenceKind::Boxed => FragmentRootShape::Boxed,
                        FragmentReferenceKind::Cons => FragmentRootShape::Cons,
                    };
                    let target = resolve_target(
                        directory,
                        indexed_segments,
                        start_lookup,
                        objects,
                        reference.segment().get(),
                        reference.word_offset().get(),
                        expected_shape,
                    )
                    .ok_or(StructuralFragmentSealRejection::EdgeTarget)?;
                    reserve_one(adjacency)?;
                    temporary.adjacency = requested_bytes::<usize>(adjacency.capacity())?;
                    adjacency.push(target);
                    add(&mut report.local_edges_validated, 1)?;
                    temporary.observe(report)?;
                }
                Ok(DecodedFragmentStorageWord::Header(_)) | Err(_) => {
                    return Err(StructuralFragmentSealRejection::MalformedWord);
                }
            }
        }
        objects[object_index].adjacency_start = adjacency_start;
        objects[object_index].adjacency_len = adjacency.len() - adjacency_start;
    }
    Ok(())
}

fn resolve_target(
    directory: &[SegmentDirectoryNode],
    indexed_segments: &[IndexedSegment],
    start_lookup: &[usize],
    objects: &[ObjectMetadata],
    segment: u32,
    offset: u64,
    expected_shape: FragmentRootShape,
) -> Option<usize> {
    let segment_index = find_segment(directory, segment)?;
    let indexed_segment = indexed_segments.get(segment_index)?;
    let offset = usize::try_from(offset).ok()?;
    if offset >= indexed_segment.published_words {
        return None;
    }
    let lookup_index = indexed_segment.start_lookup_base.checked_add(offset)?;
    let object_index = *start_lookup.get(lookup_index)?;
    if object_index == EMPTY_INDEX
        || objects.get(object_index)?.shape.root_shape() != expected_shape
    {
        return None;
    }
    Some(object_index)
}

#[allow(clippy::too_many_arguments)]
fn traverse_roots(
    objects: &[ObjectMetadata],
    adjacency: &[usize],
    roots: &[usize],
    colors: &mut [ObjectColor],
    worklist: &mut Vec<WalkFrame>,
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
    fault: SealFault,
) -> Result<(), StructuralFragmentSealRejection> {
    for &root in roots {
        if colors[root] == ObjectColor::Black {
            continue;
        }
        debug_assert_eq!(colors[root], ObjectColor::White);
        push_frame(root, colors, worklist, report, temporary, fault)?;
        while let Some(frame_index) = worklist.len().checked_sub(1) {
            let frame = worklist[frame_index];
            let object = objects[frame.object_index];
            if frame.next_edge < object.adjacency_len {
                let edge_position = object.adjacency_start + frame.next_edge;
                worklist[frame_index].next_edge += 1;
                let target = adjacency[edge_position];
                add(&mut report.traversal_edges_examined, 1)?;
                match colors[target] {
                    ObjectColor::White => {
                        push_frame(target, colors, worklist, report, temporary, fault)?
                    }
                    ObjectColor::Gray => {
                        add(&mut report.gray_cycle_edges, 1)?;
                        report.worklist_len = usize_u64(worklist.len())?;
                        return Err(StructuralFragmentSealRejection::Cycle);
                    }
                    ObjectColor::Black => add(&mut report.shared_black_edges, 1)?,
                }
            } else {
                colors[frame.object_index] = ObjectColor::Black;
                worklist.pop();
                add(&mut report.worklist_pops, 1)?;
            }
        }
    }

    let mut unreachable_objects = 0_u64;
    let mut unreachable_words = 0_u64;
    for (object, color) in objects.iter().zip(colors.iter()) {
        if *color == ObjectColor::White {
            unreachable_objects = unreachable_objects
                .checked_add(1)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
            unreachable_words = unreachable_words
                .checked_add(object.span_words)
                .ok_or(StructuralFragmentSealRejection::CounterOverflow)?;
        }
    }
    report.unreachable_objects = unreachable_objects;
    report.unreachable_words = unreachable_words;
    report.worklist_len = usize_u64(worklist.len())?;
    if unreachable_objects != 0 {
        return Err(StructuralFragmentSealRejection::UnreachableObject);
    }
    Ok(())
}

fn push_frame(
    object_index: usize,
    colors: &mut [ObjectColor],
    worklist: &mut Vec<WalkFrame>,
    report: &mut StructuralFragmentSealReport,
    temporary: &mut TemporaryUsage,
    fault: SealFault,
) -> Result<(), StructuralFragmentSealRejection> {
    #[cfg(not(test))]
    let _ = fault;
    #[cfg(test)]
    if fault == SealFault::WorklistAllocation && worklist.is_empty() {
        return Err(StructuralFragmentSealRejection::TemporaryAllocation);
    }
    reserve_one(worklist)?;
    temporary.worklist = requested_bytes::<WalkFrame>(worklist.capacity())?;
    temporary.observe(report)?;
    colors[object_index] = ObjectColor::Gray;
    worklist.push(WalkFrame {
        object_index,
        next_edge: 0,
    });
    add(&mut report.traversal_objects_entered, 1)?;
    add(&mut report.worklist_pushes, 1)?;
    report.worklist_peak_len = report.worklist_peak_len.max(usize_u64(worklist.len())?);
    report.worklist_capacity = usize_u64(worklist.capacity())?;
    report.worklist_requested_bytes = requested_bytes::<WalkFrame>(worklist.capacity())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        ExecutionPrimaryTag, ExecutionWord, HEADER_KIND_SHIFT, ObjectStorageWord, TAG_BITS,
    };
    use super::*;

    use proptest::prelude::*;
    use std::sync::{Arc, Weak};

    fn sid(value: u32) -> SegmentId {
        SegmentId::new(value).unwrap()
    }

    fn offset(value: u64) -> WordOffset {
        WordOffset::new(value).unwrap()
    }

    fn count(value: usize) -> WordCount {
        WordCount::new(u64::try_from(value).unwrap()).unwrap()
    }

    fn object(
        proof: &ExecutionWordProof,
        start: usize,
        shape: FragmentObjectShape,
    ) -> FragmentObjectStart {
        proof.fragment_object_start(offset(u64::try_from(start).unwrap()), shape)
    }

    fn root(
        proof: &ExecutionWordProof,
        segment: u32,
        start: usize,
        shape: FragmentRootShape,
    ) -> FragmentRootLocation {
        proof.fragment_root_location(shape, sid(segment), offset(u64::try_from(start).unwrap()))
    }

    fn local(
        proof: &ExecutionWordProof,
        segment: u32,
        start: usize,
        shape: FragmentRootShape,
    ) -> FragmentStorageWord {
        proof.fragment_local(
            match shape {
                FragmentRootShape::Boxed => FragmentReferenceKind::Boxed,
                FragmentRootShape::Cons => FragmentReferenceKind::Cons,
            },
            sid(segment),
            offset(u64::try_from(start).unwrap()),
        )
    }

    fn segment(
        proof: &ExecutionWordProof,
        id: u32,
        words: Vec<FragmentStorageWord>,
        starts: Vec<FragmentObjectStart>,
        extra_capacity_words: usize,
    ) -> StructuralFragmentSegment {
        let mut allocated = Vec::with_capacity(words.len() + extra_capacity_words);
        allocated.extend(words);
        let published = count(allocated.len());
        proof.structural_fragment_segment(sid(id), published, allocated, starts)
    }

    fn candidate(
        proof: &ExecutionWordProof,
        segments: Vec<StructuralFragmentSegment>,
        roots: Vec<FragmentRootLocation>,
    ) -> FragmentStorageSealCandidate {
        proof.fragment_storage_seal_candidate(segments, roots)
    }

    fn empty_tuple_candidate(
        proof: &ExecutionWordProof,
        extra_capacity_words: usize,
    ) -> FragmentStorageSealCandidate {
        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![object(proof, 0, FragmentObjectShape::Tuple)];
        candidate(
            proof,
            vec![segment(proof, 1, words, starts, extra_capacity_words)],
            vec![root(proof, 1, 0, FragmentRootShape::Boxed)],
        )
    }

    fn with_drop_probe(
        mut candidate: FragmentStorageSealCandidate,
    ) -> (FragmentStorageSealCandidate, Weak<()>) {
        let probe = Arc::new(());
        let weak = Arc::downgrade(&probe);
        candidate.drop_probe = Some(probe);
        (candidate, weak)
    }

    fn assert_rejection(
        candidate: FragmentStorageSealCandidate,
        expected: StructuralFragmentSealRejection,
    ) -> StructuralFragmentSealError {
        let (candidate, weak) = with_drop_probe(candidate);
        let error = candidate.seal().unwrap_err();
        assert_eq!(error.reason(), expected);
        assert_eq!(error.report().seal_attempts, 1);
        assert_eq!(error.report().seal_successes, 0);
        assert_eq!(error.report().seal_rejections, 1);
        assert_eq!(
            error.report().seal_attempts,
            error.report().seal_successes + error.report().seal_rejections
        );
        assert_eq!(error.report().rejection_count(expected), 1);
        assert_eq!(error.report().candidates_consumed_by_rejection, 1);
        assert_eq!(error.report().structural_cleanup_attempts, 1);
        assert_eq!(error.report().structural_cleanup_successes, 1);
        assert_eq!(error.report().duplicate_structural_cleanup, 0);
        assert_eq!(error.report().payload_words_copied, 0);
        assert_eq!(error.report().references_swizzled, 0);
        assert!(weak.upgrade().is_none());
        error
    }

    #[test]
    fn packed_roots_and_successful_proofs_have_the_selected_auto_traits() {
        fn assert_inert_root<T: Copy + Send + Sync>() {}
        fn assert_inert_proof<T: Send + Sync>() {}

        assert_inert_root::<FragmentRootLocation>();
        assert_inert_proof::<ValidatedFragmentStorageProof>();
        assert_eq!(size_of::<FragmentRootLocation>(), 8);
        assert_eq!(align_of::<FragmentRootLocation>(), 8);
        assert_eq!(size_of::<PackedFragmentStartIndex>(), 16);
        assert_eq!(size_of::<SealedFragmentSegment>(), 56);
        assert_eq!(size_of::<StructuralFragmentSealReport>(), 592);
        assert!(
            size_of::<ValidatedFragmentStorageProof>() < size_of::<StructuralFragmentSealReport>()
        );
        assert!(!core::mem::needs_drop::<FragmentRootLocation>());
    }

    #[test]
    fn compact_backing_consumes_proof_and_resolves_multiple_exact_roots() {
        fn assert_immutable_backing<T: Send + Sync>() {}

        assert_immutable_backing::<CompactTupleConsBackingV1>();
        assert_eq!(COMPACT_SEGMENT_LIMIT, 512);
        assert_eq!(COMPACT_SEGMENT_WORDS, 1_u64 << 24);
        assert_eq!(COMPACT_COORDINATE_MAX, (1_u64 << 33) - 1);
        assert_eq!(
            511_u64 << 24 | (COMPACT_SEGMENT_WORDS - 1),
            COMPACT_COORDINATE_MAX
        );

        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            proof.fragment_nil(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 1, FragmentObjectShape::Cons),
        ];
        let success = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 1, 1, FragmentRootShape::Cons),
            ],
        )
        .seal()
        .unwrap();
        assert_eq!(success.report().payload_words_copied, 0);
        assert_eq!(success.report().references_swizzled, 0);
        let (storage_proof, _report) = success.into_parts();
        let expected_bytes = storage_proof.retained_requested_bytes().unwrap();
        let expected_allocations = storage_proof.retained_requested_allocations().unwrap();
        assert_eq!(expected_allocations, 4);
        let compact = storage_proof.into_compact_tuple_cons_backing().unwrap();
        assert_eq!(compact.retained_requested_bytes().unwrap(), expected_bytes);
        assert_eq!(
            compact.retained_requested_allocations().unwrap(),
            expected_allocations
        );
        let (backing, roots) = compact.into_parts();
        assert_eq!(roots.count(), NonZeroU32::new(2).unwrap());

        let boxed = backing
            .resolve_location(roots.location(NonZeroU32::new(1).unwrap()).unwrap())
            .unwrap();
        assert_eq!(boxed.packed_coordinate(), 0);
        assert_eq!(boxed.shape(), FragmentObjectShape::Tuple);
        let cons = backing
            .resolve_location(roots.location(NonZeroU32::new(2).unwrap()).unwrap())
            .unwrap();
        assert_eq!(cons.packed_coordinate(), 1);
        assert_eq!(cons.shape(), FragmentObjectShape::Cons);
    }

    #[test]
    fn compact_backing_rejects_oversized_or_forged_proof_parts() {
        fn sealed_segment(
            proof: &ExecutionWordProof,
            id: u32,
            extent: WordCount,
        ) -> SealedFragmentSegment {
            let mut start_index = PackedFragmentStartIndex::new(1).unwrap();
            start_index
                .record(1, 0, FragmentObjectShape::Tuple)
                .unwrap();
            SealedFragmentSegment {
                _id: sid(id),
                _extent: extent,
                words: vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
                start_index,
            }
        }

        let proof = super::super::execution_word_proof();
        let root = root(&proof, 1, 0, FragmentRootShape::Boxed);
        let segments = (1..=513)
            .map(|id| sealed_segment(&proof, id, count(1)))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let storage_proof = ValidatedFragmentStorageProof {
            _segments: segments,
            _roots: vec![root].into_boxed_slice(),
            _drop_probe: None,
        };
        assert_eq!(
            storage_proof.into_compact_tuple_cons_backing().err(),
            Some(CompactTupleConsBackingRejection::SegmentCount)
        );

        let storage_proof = ValidatedFragmentStorageProof {
            _segments: vec![sealed_segment(
                &proof,
                1,
                WordCount::new(COMPACT_SEGMENT_WORDS + 1).unwrap(),
            )]
            .into_boxed_slice(),
            _roots: vec![root].into_boxed_slice(),
            _drop_probe: None,
        };
        assert_eq!(
            storage_proof.into_compact_tuple_cons_backing().err(),
            Some(CompactTupleConsBackingRejection::SegmentDirectory)
        );

        let mut forged = sealed_segment(&proof, 1, count(1));
        forged.words[0] = proof.fragment_nil();
        let storage_proof = ValidatedFragmentStorageProof {
            _segments: vec![forged].into_boxed_slice(),
            _roots: vec![root].into_boxed_slice(),
            _drop_probe: None,
        };
        assert_eq!(
            storage_proof.into_compact_tuple_cons_backing().err(),
            Some(CompactTupleConsBackingRejection::RootTarget)
        );
    }

    #[test]
    fn one_empty_tuple_reports_exact_work_storage_and_zero_rewrite() {
        let proof = super::super::execution_word_proof();
        let sealed = empty_tuple_candidate(&proof, 7).seal().unwrap();
        let report = sealed.report();

        assert_eq!(report.seal_attempts, 1);
        assert_eq!(report.seal_successes, 1);
        assert_eq!(report.seal_rejections, 0);
        assert_eq!(
            report.seal_attempts,
            report.seal_successes + report.seal_rejections
        );
        assert_eq!(report.segments_checked, 1);
        assert_eq!(report.roots_checked, 1);
        assert_eq!(report.published_words_scanned, 1);
        assert_eq!(report.objects_indexed, 1);
        assert_eq!(report.tuple_objects, 1);
        assert_eq!(report.cons_objects, 0);
        assert_eq!(report.fields_decoded, 0);
        assert_eq!(report.layout_edges_examined, 0);
        assert_eq!(report.traversal_objects_entered, 1);
        assert_eq!(report.traversal_edges_examined, 0);
        assert_eq!(report.worklist_pushes, 1);
        assert_eq!(report.worklist_pops, 1);
        assert_eq!(report.worklist_peak_len, 1);
        assert_eq!(report.segment_live_words, 1);
        assert!(report.segment_capacity_words >= 8);
        assert_eq!(
            report.segment_slack_words,
            report.segment_capacity_words - report.segment_live_words
        );
        assert_eq!(report.segment_live_requested_bytes, 8);
        assert_eq!(
            report.segment_capacity_requested_bytes,
            report.segment_capacity_words * 8
        );
        assert_eq!(report.root_count, 1);
        assert_eq!(report.root_requested_bytes, 8);
        assert_eq!(report.retained_root_requested_bytes, 8);
        assert_eq!(report.start_index_word_len, 1);
        assert_eq!(report.start_index_capacity_words, 4);
        assert_eq!(report.start_index_logical_bits, 2);
        assert_eq!(report.start_index_requested_bytes, 1);
        assert_eq!(
            report.temporary_requested_bytes_peak,
            report.object_ledger_requested_bytes
                + report.color_state_requested_bytes
                + report.worklist_requested_bytes
                + report.adjacency_requested_bytes
                + report.auxiliary_temporary_requested_bytes
        );
        assert_eq!(report.retained_temporary_requested_bytes, 0);
        assert_eq!(report.payload_words_copied, 0);
        assert_eq!(report.references_swizzled, 0);
        assert_eq!(report.candidates_consumed_into_success, 1);
        assert_eq!(report.traversal_objects_entered, report.objects_indexed);

        let expected_backing_bytes = report.segment_capacity_requested_bytes
            + report.retained_root_requested_bytes
            + report.start_index_requested_bytes
            + size_of::<SealedFragmentSegment>() as u64;
        let expected_report = report.clone();
        let (storage_proof, returned_report) = sealed.into_parts();
        assert_eq!(returned_report, expected_report);
        assert_eq!(
            storage_proof.retained_requested_bytes().unwrap(),
            expected_backing_bytes
        );
    }

    #[test]
    fn proper_and_improper_lists_use_the_exact_two_field_cons_scanner() {
        let proof = super::super::execution_word_proof();
        let nil = proof.fragment_nil();
        let one = proof.fragment_small(1).unwrap();
        let words = vec![
            one,
            local(&proof, 1, 2, FragmentRootShape::Cons),
            one,
            nil,
            one,
            proof.fragment_small(2).unwrap(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Cons),
            object(&proof, 2, FragmentObjectShape::Cons),
            object(&proof, 4, FragmentObjectShape::Cons),
        ];
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Cons),
                root(&proof, 1, 4, FragmentRootShape::Cons),
            ],
        )
        .seal()
        .unwrap();

        let report = sealed.report();
        assert_eq!(report.cons_objects, 3);
        assert_eq!(report.fields_decoded, 6);
        assert_eq!(report.layout_edges_examined, 1);
        assert_eq!(report.local_edges_validated, 1);
        assert_eq!(report.traversal_objects_entered, 3);
    }

    #[test]
    fn repeated_roots_shared_diamond_and_cross_segment_edges_preserve_dag_sharing() {
        let proof = super::super::execution_word_proof();
        let h2 = proof.fragment_header(ObjectKind::Tuple, 2).unwrap();
        let h1 = proof.fragment_header(ObjectKind::Tuple, 1).unwrap();
        let h0 = proof.fragment_header(ObjectKind::Tuple, 0).unwrap();
        let words = vec![
            h2,
            local(&proof, 1, 3, FragmentRootShape::Boxed),
            local(&proof, 1, 5, FragmentRootShape::Boxed),
            h1,
            local(&proof, 2, 0, FragmentRootShape::Cons),
            h1,
            local(&proof, 2, 0, FragmentRootShape::Cons),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 3, FragmentObjectShape::Tuple),
            object(&proof, 5, FragmentObjectShape::Tuple),
        ];
        let second_words = vec![proof.fragment_nil(), proof.fragment_nil(), h0];
        let second_starts = vec![
            object(&proof, 0, FragmentObjectShape::Cons),
            object(&proof, 2, FragmentObjectShape::Tuple),
        ];
        let roots = vec![
            root(&proof, 1, 0, FragmentRootShape::Boxed),
            root(&proof, 1, 0, FragmentRootShape::Boxed),
            root(&proof, 2, 2, FragmentRootShape::Boxed),
        ];
        let sealed = candidate(
            &proof,
            vec![
                segment(&proof, 1, words, starts, 0),
                segment(&proof, 2, second_words, second_starts, 3),
            ],
            roots,
        )
        .seal()
        .unwrap();

        let report = sealed.report();
        assert_eq!(report.root_count, 3);
        assert_eq!(report.roots_checked, 3);
        assert_eq!(report.objects_indexed, 5);
        assert_eq!(report.traversal_objects_entered, 5);
        assert!(report.shared_black_edges >= 1);
        assert_eq!(report.unreachable_objects, 0);
        assert_eq!(report.retained_root_requested_bytes, 24);
        assert!(report.segment_slack_words >= 3);
    }

    #[test]
    fn zero_roots_always_reject_and_consume_empty_or_initialized_storage() {
        let proof = super::super::execution_word_proof();
        assert_rejection(
            candidate(&proof, Vec::new(), Vec::new()),
            StructuralFragmentSealRejection::ZeroRoots,
        );

        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        assert_rejection(
            candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 4)],
                Vec::new(),
            ),
            StructuralFragmentSealRejection::ZeroRoots,
        );
    }

    #[test]
    fn segment_identity_extent_and_initialized_length_fail_closed() {
        let proof = super::super::execution_word_proof();
        let dangling_root = root(&proof, 1, 0, FragmentRootShape::Boxed);
        assert_rejection(
            candidate(&proof, Vec::new(), vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );

        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        let mismatched =
            proof.structural_fragment_segment(sid(1), WordCount::new(0).unwrap(), words, starts);
        assert_rejection(
            candidate(&proof, vec![mismatched], vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );

        let first = segment(
            &proof,
            1,
            vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![object(&proof, 0, FragmentObjectShape::Tuple)],
            0,
        );
        let duplicate = segment(
            &proof,
            1,
            vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![object(&proof, 0, FragmentObjectShape::Tuple)],
            0,
        );
        assert_rejection(
            candidate(&proof, vec![first, duplicate], vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );

        let gap = segment(
            &proof,
            2,
            vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
            vec![object(&proof, 0, FragmentObjectShape::Tuple)],
            0,
        );
        assert_rejection(
            candidate(&proof, vec![gap], vec![dangling_root]),
            StructuralFragmentSealRejection::SegmentOrExtent,
        );
    }

    #[test]
    fn unsorted_dense_segments_normalize_into_constant_time_identity_lookup() {
        let proof = super::super::execution_word_proof();
        let tuple = || vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = || vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        let success = candidate(
            &proof,
            vec![
                segment(&proof, 3, tuple(), starts(), 0),
                segment(&proof, 1, tuple(), starts(), 0),
                segment(&proof, 2, tuple(), starts(), 0),
            ],
            vec![
                root(&proof, 3, 0, FragmentRootShape::Boxed),
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 2, 0, FragmentRootShape::Boxed),
            ],
        )
        .seal()
        .unwrap();
        let report = success.report();
        assert_eq!(report.start_index_word_len, 3);
        assert_eq!(report.start_index_logical_bits, 6);
        assert_eq!(report.start_index_capacity_words, 12);
        assert_eq!(report.start_index_requested_bytes, 3);

        let (storage_proof, _report) = success.into_parts();
        assert_eq!(storage_proof._segments[0]._id, sid(1));
        assert_eq!(storage_proof._segments[1]._id, sid(2));
        assert_eq!(storage_proof._segments[2]._id, sid(3));
        for segment_id in [sid(1), sid(2), sid(3)] {
            assert_eq!(
                storage_proof.exact_start_shape(segment_id, offset(0)),
                Some(FragmentObjectShape::Tuple)
            );
        }
    }

    #[test]
    fn packed_start_kind_rejects_forged_headers_and_cons_interiors_first() {
        let proof = super::super::execution_word_proof();
        let mut start_index = PackedFragmentStartIndex::new(4).unwrap();
        start_index.record(4, 0, FragmentObjectShape::Cons).unwrap();
        start_index
            .record(4, 2, FragmentObjectShape::Tuple)
            .unwrap();
        let mut storage_proof = ValidatedFragmentStorageProof {
            _segments: vec![SealedFragmentSegment {
                _id: sid(1),
                _extent: count(4),
                words: vec![
                    proof.fragment_nil(),
                    proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_nil(),
                ],
                start_index,
            }]
            .into_boxed_slice(),
            _roots: Vec::new().into_boxed_slice(),
            _drop_probe: None,
        };

        assert_eq!(
            storage_proof.exact_start_shape(sid(1), offset(0)),
            Some(FragmentObjectShape::Cons)
        );
        assert_eq!(storage_proof.exact_start_shape(sid(1), offset(1)), None);
        assert_eq!(
            storage_proof.exact_start_shape(sid(1), offset(2)),
            Some(FragmentObjectShape::Tuple)
        );
        assert_eq!(storage_proof.exact_start_shape(sid(1), offset(3)), None);

        storage_proof._segments[0].words[2] = proof.fragment_header(ObjectKind::Tuple, 8).unwrap();
        assert_eq!(storage_proof.exact_start_shape(sid(1), offset(2)), None);
    }

    #[test]
    fn overlap_gap_truncation_and_unclaimed_words_reject_exact_coverage() {
        let proof = super::super::execution_word_proof();
        let nil = proof.fragment_nil();
        let root = root(&proof, 1, 0, FragmentRootShape::Cons);

        let fixtures = vec![
            segment(
                &proof,
                1,
                vec![nil, nil],
                vec![object(&proof, 1, FragmentObjectShape::Cons)],
                0,
            ),
            segment(
                &proof,
                1,
                vec![nil, nil, nil, nil],
                vec![
                    object(&proof, 0, FragmentObjectShape::Cons),
                    object(&proof, 1, FragmentObjectShape::Cons),
                ],
                0,
            ),
            segment(
                &proof,
                1,
                vec![nil],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            ),
            segment(
                &proof,
                1,
                vec![nil, nil, nil],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            ),
        ];
        for fixture in fixtures {
            assert_rejection(
                candidate(&proof, vec![fixture], vec![root]),
                StructuralFragmentSealRejection::ObjectCoverage,
            );
        }
    }

    #[test]
    fn every_non_tuple_header_kind_remains_unsupported() {
        let proof = super::super::execution_word_proof();
        for kind in ObjectKind::ALL
            .into_iter()
            .filter(|kind| *kind != ObjectKind::Tuple)
        {
            let words = vec![proof.fragment_header(kind, 0).unwrap()];
            let starts = vec![object(&proof, 0, FragmentObjectShape::Tuple)];
            let error = assert_rejection(
                candidate(
                    &proof,
                    vec![segment(&proof, 1, words, starts, 0)],
                    vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
                ),
                StructuralFragmentSealRejection::UnsupportedObjectKind,
            );
            assert_eq!(error.report().unsupported_objects, 1);
        }
    }

    #[test]
    fn malformed_term_and_control_word_classes_fail_closed() {
        let proof = super::super::execution_word_proof();
        let nil = proof.fragment_nil();
        let malformed = [
            FragmentStorageWord::from_test_bits(ExecutionPrimaryTag::DirectBoxed.bits()),
            FragmentStorageWord::from_test_bits(ExecutionWord::non_value().raw()),
            FragmentStorageWord::from_test_bits(ObjectStorageWord::forwarding(0).unwrap().raw()),
            FragmentStorageWord::from_test_bits(ObjectStorageWord::uninitialized().raw()),
            FragmentStorageWord::from_test_bits(ObjectStorageWord::free().raw()),
            FragmentStorageWord::from_test_bits(
                (2 << TAG_BITS) | ExecutionPrimaryTag::Special.bits(),
            ),
            FragmentStorageWord::from_test_bits(
                (0x80 << HEADER_KIND_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
            ),
            FragmentStorageWord::from_test_bits((1_u64 << 40) | ExecutionPrimaryTag::Atom.bits()),
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
        ];

        for word in malformed {
            let words = vec![word, nil];
            let starts = vec![object(&proof, 0, FragmentObjectShape::Cons)];
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(&proof, 1, words, starts, 0)],
                    vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
                ),
                StructuralFragmentSealRejection::MalformedWord,
            );
        }
    }

    #[test]
    fn root_targets_require_exact_starts_bounds_and_shapes() {
        let proof = super::super::execution_word_proof();
        let segment_factory = || {
            segment(
                &proof,
                1,
                vec![proof.fragment_nil(), proof.fragment_nil()],
                vec![object(&proof, 0, FragmentObjectShape::Cons)],
                0,
            )
        };
        for invalid_root in [
            root(&proof, 1, 1, FragmentRootShape::Cons),
            root(&proof, 1, 7, FragmentRootShape::Cons),
            root(&proof, 2, 0, FragmentRootShape::Cons),
            root(&proof, 1, 0, FragmentRootShape::Boxed),
        ] {
            assert_rejection(
                candidate(&proof, vec![segment_factory()], vec![invalid_root]),
                StructuralFragmentSealRejection::RootTarget,
            );
        }
    }

    #[test]
    fn local_edges_require_exact_starts_bounds_and_shapes() {
        let proof = super::super::execution_word_proof();
        for invalid_edge in [
            local(&proof, 1, 1, FragmentRootShape::Cons),
            local(&proof, 1, 7, FragmentRootShape::Cons),
            local(&proof, 2, 0, FragmentRootShape::Cons),
            local(&proof, 1, 2, FragmentRootShape::Boxed),
        ] {
            let words = vec![
                invalid_edge,
                proof.fragment_nil(),
                proof.fragment_nil(),
                proof.fragment_nil(),
            ];
            let starts = vec![
                object(&proof, 0, FragmentObjectShape::Cons),
                object(&proof, 2, FragmentObjectShape::Cons),
            ];
            assert_rejection(
                candidate(
                    &proof,
                    vec![segment(&proof, 1, words, starts, 0)],
                    vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
                ),
                StructuralFragmentSealRejection::EdgeTarget,
            );
        }
    }

    #[test]
    fn orphan_objects_report_exact_object_and_word_totals() {
        let proof = super::super::execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            proof.fragment_nil(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            object(&proof, 0, FragmentObjectShape::Tuple),
            object(&proof, 1, FragmentObjectShape::Cons),
        ];
        let error = assert_rejection(
            candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 0)],
                vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
            ),
            StructuralFragmentSealRejection::UnreachableObject,
        );
        assert_eq!(error.report().unreachable_objects, 1);
        assert_eq!(error.report().unreachable_words, 2);
    }

    #[test]
    fn self_same_segment_and_cross_segment_cycles_are_rejected_iteratively() {
        let proof = super::super::execution_word_proof();
        let self_cycle = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    local(&proof, 1, 0, FragmentRootShape::Boxed),
                ],
                vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );

        let same_segment = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    local(&proof, 1, 2, FragmentRootShape::Boxed),
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    local(&proof, 1, 0, FragmentRootShape::Boxed),
                ],
                vec![
                    object(&proof, 0, FragmentObjectShape::Tuple),
                    object(&proof, 2, FragmentObjectShape::Tuple),
                ],
                0,
            )],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );

        let cross_segment = candidate(
            &proof,
            vec![
                segment(
                    &proof,
                    1,
                    vec![
                        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                        local(&proof, 2, 0, FragmentRootShape::Boxed),
                    ],
                    vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                    0,
                ),
                segment(
                    &proof,
                    2,
                    vec![
                        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                        local(&proof, 1, 0, FragmentRootShape::Boxed),
                    ],
                    vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                    0,
                ),
            ],
            vec![root(&proof, 1, 0, FragmentRootShape::Boxed)],
        );

        for cycle in [self_cycle, same_segment, cross_segment] {
            let error = assert_rejection(cycle, StructuralFragmentSealRejection::Cycle);
            assert_eq!(error.report().gray_cycle_edges, 1);
        }
    }

    #[test]
    fn deep_chain_uses_a_heap_worklist_without_native_recursion() {
        const OBJECTS: usize = 16_384;

        let proof = super::super::execution_word_proof();
        let mut words = Vec::with_capacity(OBJECTS * 2);
        let mut starts = Vec::with_capacity(OBJECTS);
        for index in 0..OBJECTS {
            starts.push(object(&proof, index * 2, FragmentObjectShape::Cons));
            words.push(proof.fragment_small(i64::try_from(index).unwrap()).unwrap());
            if index + 1 == OBJECTS {
                words.push(proof.fragment_nil());
            } else {
                words.push(local(&proof, 1, (index + 1) * 2, FragmentRootShape::Cons));
            }
        }
        let sealed = candidate(
            &proof,
            vec![segment(&proof, 1, words, starts, 0)],
            vec![root(&proof, 1, 0, FragmentRootShape::Cons)],
        )
        .seal()
        .unwrap();
        let report = sealed.report();
        assert_eq!(report.traversal_objects_entered, OBJECTS as u64);
        assert_eq!(report.worklist_peak_len, OBJECTS as u64);
        assert_eq!(report.worklist_pushes, OBJECTS as u64);
        assert_eq!(report.worklist_pops, OBJECTS as u64);
    }

    #[test]
    fn wide_tuple_and_many_roots_scale_only_named_dimensions() {
        const WIDTH: usize = 2_048;
        const ROOTS: usize = 1_024;

        let proof = super::super::execution_word_proof();
        let mut words = Vec::with_capacity(WIDTH + 1);
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, WIDTH as u64)
                .unwrap(),
        );
        words.resize(WIDTH + 1, proof.fragment_nil());
        let roots = (0..ROOTS)
            .map(|_| root(&proof, 1, 0, FragmentRootShape::Boxed))
            .collect();
        let sealed = candidate(
            &proof,
            vec![segment(
                &proof,
                1,
                words,
                vec![object(&proof, 0, FragmentObjectShape::Tuple)],
                0,
            )],
            roots,
        )
        .seal()
        .unwrap();
        let report = sealed.report();
        assert_eq!(report.fields_decoded, WIDTH as u64);
        assert_eq!(report.root_count, ROOTS as u64);
        assert_eq!(report.retained_root_requested_bytes, (ROOTS * 8) as u64);
        assert_eq!(report.traversal_objects_entered, 1);
    }

    #[test]
    fn injected_allocation_and_counter_failures_consume_storage_once() {
        let proof = super::super::execution_word_proof();
        for fault in [
            SealFault::ObjectIndexAllocation,
            SealFault::ColorAllocation,
            SealFault::WorklistAllocation,
            SealFault::CounterOverflow,
        ] {
            let expected = if fault == SealFault::CounterOverflow {
                StructuralFragmentSealRejection::CounterOverflow
            } else {
                StructuralFragmentSealRejection::TemporaryAllocation
            };
            let (candidate, weak) = with_drop_probe(empty_tuple_candidate(&proof, 3));
            let error = candidate.seal_with_fault(fault).unwrap_err();
            assert_eq!(error.reason(), expected);
            assert_eq!(error.report().rejection_count(expected), 1);
            assert_eq!(error.report().structural_cleanup_attempts, 1);
            assert_eq!(error.report().structural_cleanup_successes, 1);
            assert_eq!(error.report().duplicate_structural_cleanup, 0);
            assert!(weak.upgrade().is_none());
        }
    }

    #[test]
    fn later_start_index_failure_releases_all_backing_and_reports_none_retained() {
        let proof = super::super::execution_word_proof();
        let tuple = || vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = || vec![object(&proof, 0, FragmentObjectShape::Tuple)];
        let candidate = candidate(
            &proof,
            vec![
                segment(&proof, 1, tuple(), starts(), 0),
                segment(&proof, 2, tuple(), starts(), 0),
            ],
            vec![
                root(&proof, 1, 0, FragmentRootShape::Boxed),
                root(&proof, 2, 0, FragmentRootShape::Boxed),
            ],
        );
        let (candidate, weak) = with_drop_probe(candidate);
        PACKED_START_INDEX_DROPS.with(|drops| drops.set(0));
        TRACK_PACKED_START_INDEX_DROPS.with(|tracking| tracking.set(true));
        let error = candidate
            .seal_with_fault(SealFault::SealedStartIndexAllocation)
            .unwrap_err();
        TRACK_PACKED_START_INDEX_DROPS.with(|tracking| tracking.set(false));
        let report = error.report();

        assert_eq!(
            error.reason(),
            StructuralFragmentSealRejection::TemporaryAllocation
        );
        assert_eq!(report.start_index_word_len, 0);
        assert_eq!(report.start_index_capacity_words, 0);
        assert_eq!(report.start_index_logical_bits, 0);
        assert_eq!(report.start_index_requested_bytes, 0);
        assert_eq!(report.segment_allocations_released_after_rejection, 2);
        assert_eq!(report.root_allocations_released_after_rejection, 1);
        assert_eq!(report.structural_cleanup_attempts, 1);
        assert_eq!(report.structural_cleanup_successes, 1);
        assert_eq!(report.duplicate_structural_cleanup, 0);
        PACKED_START_INDEX_DROPS.with(|drops| assert_eq!(drops.get(), 2));
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn report_drops_separately_while_the_immutable_proof_retains_storage() {
        let proof = super::super::execution_word_proof();
        let (candidate, weak) = with_drop_probe(empty_tuple_candidate(&proof, 2));
        let sealed = {
            let (sealed, report) = candidate.seal().unwrap().into_parts();
            assert_eq!(std::mem::size_of_val(&report), 592);
            sealed
        };
        assert!(weak.upgrade().is_some());
        assert_eq!(
            sealed.exact_start_shape(sid(1), offset(0)),
            Some(FragmentObjectShape::Tuple)
        );
        drop(sealed);
        assert!(weak.upgrade().is_none());
    }

    fn oracle_accepts(targets: &[Option<usize>], roots: &[usize]) -> bool {
        fn visit(node: usize, targets: &[Option<usize>], colors: &mut [u8]) -> bool {
            match colors[node] {
                1 => return false,
                2 => return true,
                _ => {}
            }
            colors[node] = 1;
            if let Some(target) = targets[node]
                && !visit(target, targets, colors)
            {
                return false;
            }
            colors[node] = 2;
            true
        }

        let mut colors = vec![0_u8; targets.len()];
        for &root in roots {
            if !visit(root, targets, &mut colors) {
                return false;
            }
        }
        colors.into_iter().all(|color| color == 2)
    }

    proptest! {
        #[test]
        fn arbitrary_small_candidates_match_an_independent_graph_oracle(
            raw_targets in prop::collection::vec(prop::option::of(0_usize..32), 1..16),
            raw_roots in prop::collection::vec(0_usize..32, 1..8),
        ) {
            let proof = super::super::execution_word_proof();
            let object_count = raw_targets.len();
            let targets = raw_targets
                .into_iter()
                .map(|target| target.map(|target| target % object_count))
                .collect::<Vec<_>>();
            let roots = raw_roots
                .into_iter()
                .map(|root| root % object_count)
                .collect::<Vec<_>>();

            let mut words = Vec::with_capacity(object_count * 2);
            let mut starts = Vec::with_capacity(object_count);
            for (index, target) in targets.iter().copied().enumerate() {
                starts.push(object(&proof, index * 2, FragmentObjectShape::Tuple));
                words.push(proof.fragment_header(ObjectKind::Tuple, 1).unwrap());
                words.push(match target {
                    Some(target) => local(
                        &proof,
                        1,
                        target * 2,
                        FragmentRootShape::Boxed,
                    ),
                    None => proof.fragment_nil(),
                });
            }
            let packed_roots = roots
                .iter()
                .copied()
                .map(|root_index| root(
                    &proof,
                    1,
                    root_index * 2,
                    FragmentRootShape::Boxed,
                ))
                .collect();
            let result = candidate(
                &proof,
                vec![segment(&proof, 1, words, starts, 0)],
                packed_roots,
            )
            .seal();

            prop_assert_eq!(result.is_ok(), oracle_accepts(&targets, &roots));
            if let Err(error) = result {
                prop_assert!(matches!(
                    error.reason(),
                    StructuralFragmentSealRejection::Cycle
                        | StructuralFragmentSealRejection::UnreachableObject
                ));
            }
        }
    }
}
