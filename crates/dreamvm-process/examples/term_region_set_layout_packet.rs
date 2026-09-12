//! Reproducible, nonproduction layout assertions for the C1 RegionSet packet.

use std::mem::{align_of, size_of};
use std::ptr::NonNull;

use dreamvm_gc::ProcessHeap;
use dreamvm_process::Process;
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
/// The five binary virtual-heap words are one process-owned policy value in
/// the selected RegionSet heap. This layout model keeps the two generation
/// limits beside that value for replacement-footprint arithmetic.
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
        808
    } else {
        800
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

    assert_eq!(replacement_process_bytes(72), 760);
    assert_eq!(replacement_process_bytes(112), 800);
    assert_eq!(replacement_process_bytes(128), 816);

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

    println!(
        "term-region-set-layout-v1 feature={} current_heap={} current_process={} \
         lazy_heap=72 lazy_process=760 inline48_heap=112 inline48_process=800 \
         inline64_heap=128 inline64_process=816 stride_words={} max_segments={} \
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
