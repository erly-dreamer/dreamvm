//! Reproducible, nonproduction layout assertions for the C1 RegionSet packet.

use std::mem::{align_of, size_of};
use std::ptr::NonNull;

use dreamvm_gc::ProcessHeap;
use dreamvm_process::Process;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetPlacementCandidate, execution_word_proof};

const WORD_BYTES: usize = 8;
const SEGMENT_INDEX_BITS: u32 = 9;
const LOCAL_WORD_OFFSET_BITS: u32 = 24;
const SEGMENT_STRIDE_WORDS: u64 = 1 << 24;
const MAX_COMPACT_SEGMENTS: u64 = 512;
const COMPACT_BACKING_WORDS: u64 = SEGMENT_STRIDE_WORDS * MAX_COMPACT_SEGMENTS;
const MAX_COMPACT_SEGMENT_INDEX: u64 = MAX_COMPACT_SEGMENTS - 1;
const MAX_LOCAL_WORD_OFFSET: u64 = SEGMENT_STRIDE_WORDS - 1;
const MAX_PACKED_COORDINATE: u64 =
    (MAX_COMPACT_SEGMENT_INDEX << LOCAL_WORD_OFFSET_BITS) | MAX_LOCAL_WORD_OFFSET;
const OTP_MAX_TUPLE_ARITY: u64 = (1 << 24) - 1;

/// Layout-only model of the policy fields already held by `ProcessHeap`.
///
/// The five binary virtual-heap words are part of the policy retained across
/// the future RegionSet replacement. Modelling them here does not claim that
/// the current B5 precursor already implements those laws.
#[repr(C)]
pub struct HeapPolicyModel {
    young_limit: usize,
    old_limit: usize,
    bin_vheap: usize,
    bin_vheap_sz: usize,
    bin_old_vheap: usize,
    bin_old_vheap_sz: usize,
    min_bin_vheap_size: usize,
    minor_gc_count: u16,
    max_minor_gcs: u16,
}

/// Layout-only model of a lazy, move-stable `RegionSetOwner` handle.
#[repr(C)]
pub struct LazyRegionSetOwnerModel {
    owner: Option<NonNull<()>>,
}

/// Layout-only replacement heap using the lazy owner candidate.
#[repr(C)]
pub struct LazyReplacementHeapModel {
    owner: LazyRegionSetOwnerModel,
    policy: HeapPolicyModel,
}

/// Layout-only 48-byte inline owner candidate.
#[repr(C)]
pub struct InlineRegionSetOwner48Model {
    private_words: [usize; 6],
}

/// Layout-only replacement heap using the 48-byte inline candidate.
#[repr(C)]
pub struct InlineReplacementHeap48Model {
    owner: InlineRegionSetOwner48Model,
    policy: HeapPolicyModel,
}

/// Layout-only 64-byte inline owner candidate.
#[repr(C)]
pub struct InlineRegionSetOwner64Model {
    private_words: [usize; 8],
}

/// Layout-only replacement heap using the 64-byte inline candidate.
#[repr(C)]
pub struct InlineReplacementHeap64Model {
    owner: InlineRegionSetOwner64Model,
    policy: HeapPolicyModel,
}

fn replacement_process_bytes(replacement_heap_bytes: usize) -> usize {
    size_of::<Process>() - size_of::<ProcessHeap>() + replacement_heap_bytes
}

fn pack_coordinate(segment_index: u64, local_word_offset: u64) -> u64 {
    assert!(segment_index <= MAX_COMPACT_SEGMENT_INDEX);
    assert!(local_word_offset <= MAX_LOCAL_WORD_OFFSET);
    (segment_index << LOCAL_WORD_OFFSET_BITS) | local_word_offset
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_concrete_owner_placement_candidates() {
    let inline_process_bytes = replacement_process_bytes(size_of::<LazyReplacementHeapModel>());
    assert_eq!(inline_process_bytes, 784);

    for report in execution_word_proof().region_set_placement_candidate_reports() {
        let empty_process_requested_bytes = inline_process_bytes
            .checked_add(report.empty_placement_requested_bytes)
            .unwrap();
        let density_10k = empty_process_requested_bytes.checked_mul(10_000).unwrap();
        let density_100k = empty_process_requested_bytes.checked_mul(100_000).unwrap();

        match report.candidate {
            RegionSetPlacementCandidate::BoxedSemanticPrototype => {
                assert_eq!(empty_process_requested_bytes, 912);
                assert_eq!(density_10k, 9_120_000);
                assert_eq!(density_100k, 91_200_000);
            }
            RegionSetPlacementCandidate::LazySplitSemanticPrototype => {
                assert_eq!(empty_process_requested_bytes, 816);
                assert_eq!(density_10k, 8_160_000);
                assert_eq!(density_100k, 81_600_000);
            }
            RegionSetPlacementCandidate::CompactBoxedComponents
            | RegionSetPlacementCandidate::CompactFixedBacking => {
                assert_eq!(empty_process_requested_bytes, 824);
                assert_eq!(density_10k, 8_240_000);
                assert_eq!(density_100k, 82_400_000);
            }
        }

        assert!(!report.satisfies_slice_5b_bounds());
        println!(
            "term-region-set-placement-v1 candidate={:?} inline_handle={} \
             empty_placement={} empty_process={} density_10k={} density_100k={} \
             empty_direct_backing={} empty_cold_backing={} empty_allocations={} \
             inhabited_allocations={} direct_depth={} cold_slot_depth={} \
             cold_payload_depth={} direct_arc_ops={} numeric={} semantics={:?} selected={}",
            report.candidate,
            report.inline_handle_bytes,
            report.empty_placement_requested_bytes,
            empty_process_requested_bytes,
            density_10k,
            density_100k,
            report.empty_direct_backing_requested_bytes,
            report.empty_cold_backing_requested_bytes,
            report.empty_placement_allocations,
            report.inhabited_placement_allocations,
            report.direct_indirection_depth,
            report.cold_slot_indirection_depth,
            report.cold_payload_indirection_depth,
            report.direct_path_arc_operations,
            report.satisfies_numeric_slice_5b_bounds(),
            report.semantic_status,
            report.satisfies_slice_5b_bounds(),
        );
    }
}

fn main() {
    assert_eq!(WORD_BYTES, size_of::<usize>());
    assert_eq!(align_of::<ProcessHeap>(), WORD_BYTES);
    assert_eq!(align_of::<Process>(), WORD_BYTES);

    let expected_heap_bytes = if cfg!(feature = "unsafe-arena") {
        120
    } else {
        112
    };
    let expected_process_bytes = if cfg!(feature = "unsafe-arena") {
        832
    } else {
        824
    };
    assert_eq!(size_of::<ProcessHeap>(), expected_heap_bytes);
    assert_eq!(size_of::<Process>(), expected_process_bytes);

    assert_eq!(size_of::<HeapPolicyModel>(), 64);
    assert_eq!(size_of::<LazyRegionSetOwnerModel>(), 8);
    assert_eq!(size_of::<LazyReplacementHeapModel>(), 72);
    assert_eq!(size_of::<InlineRegionSetOwner48Model>(), 48);
    assert_eq!(size_of::<InlineReplacementHeap48Model>(), 112);
    assert_eq!(size_of::<InlineRegionSetOwner64Model>(), 64);
    assert_eq!(size_of::<InlineReplacementHeap64Model>(), 128);

    assert_eq!(replacement_process_bytes(72), 784);
    assert_eq!(replacement_process_bytes(112), 824);
    assert_eq!(replacement_process_bytes(128), 840);

    assert_eq!(COMPACT_BACKING_WORDS, 1 << 33);
    assert_eq!(COMPACT_BACKING_WORDS * WORD_BYTES as u64, 64 << 30);
    assert_eq!(OTP_MAX_TUPLE_ARITY + 1, SEGMENT_STRIDE_WORDS);
    assert_eq!(MAX_COMPACT_SEGMENTS, 1 << SEGMENT_INDEX_BITS);
    assert_eq!(MAX_COMPACT_SEGMENT_INDEX, 511);
    assert_eq!(MAX_LOCAL_WORD_OFFSET, (1 << 24) - 1);
    assert_eq!(MAX_PACKED_COORDINATE, (1 << 33) - 1);
    assert_eq!(COMPACT_BACKING_WORDS - 1, MAX_PACKED_COORDINATE);

    for segment_index in 0..=MAX_COMPACT_SEGMENT_INDEX {
        let first = pack_coordinate(segment_index, 0);
        let last = pack_coordinate(segment_index, MAX_LOCAL_WORD_OFFSET);
        assert_eq!(first >> LOCAL_WORD_OFFSET_BITS, segment_index);
        assert_eq!(last >> LOCAL_WORD_OFFSET_BITS, segment_index);
        assert_eq!(last & MAX_LOCAL_WORD_OFFSET, MAX_LOCAL_WORD_OFFSET);

        if segment_index < MAX_COMPACT_SEGMENT_INDEX {
            assert_eq!(last + 1, pack_coordinate(segment_index + 1, 0));
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    assert_concrete_owner_placement_candidates();

    println!(
        "term-region-set-layout-v1 feature={} current_heap={} current_process={} \
         lazy_heap=72 lazy_process=784 inline48_heap=112 inline48_process=824 \
         inline64_heap=128 inline64_process=840 stride_words={} max_segments={} \
         backing_words={} max_segment_index={} max_local_word_offset={} \
         max_packed_coordinate={} otp_max_tuple_arity={}",
        if cfg!(feature = "unsafe-arena") {
            "unsafe-arena"
        } else {
            "default"
        },
        size_of::<ProcessHeap>(),
        size_of::<Process>(),
        SEGMENT_STRIDE_WORDS,
        MAX_COMPACT_SEGMENTS,
        COMPACT_BACKING_WORDS,
        MAX_COMPACT_SEGMENT_INDEX,
        MAX_LOCAL_WORD_OFFSET,
        MAX_PACKED_COORDINATE,
        OTP_MAX_TUPLE_ARITY,
    );
}
