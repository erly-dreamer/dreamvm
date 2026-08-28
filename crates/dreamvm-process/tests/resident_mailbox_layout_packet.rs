//! Inactive safe-Rust layout tournament for the C1 resident mailbox value.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#![allow(
    dead_code,
    reason = "the candidate vocabulary is intentionally layout-only"
)]

use std::collections::VecDeque;
use std::mem::{align_of, needs_drop, size_of};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use dreamvm_process::Signal;
use dreamvm_term::{ExecutionWord, LocalFragmentManifest, RootId};

const TEN_THOUSAND: usize = 10_000;
const ONE_HUNDRED_THOUSAND: usize = 100_000;
const DEEP_BACKLOG: usize = 1_000_000;
const BACKLOG_DEPTHS: [usize; 3] = [TEN_THOUSAND, ONE_HUNDRED_THOUSAND, DEEP_BACKLOG];
const ACCEPTED_ATTACHED_ROOT_BYTES: usize = 16;
const ACCEPTED_RESIDENT_VALUE_BYTES: usize = 16;
const MAX_ACCEPTED_COMMON_ENTRY_BYTES: usize = 32;
const HISTORICAL_CONTROL_ENTRY_BYTES: usize = 32;

/// Test-only model of the retired three-state token carrier measured by this
/// historical layout packet.
///
/// Production selected inboxes use the resident root-bearing token owned by
/// `Inbox`. Keeping this scalar model local preserves the original candidate
/// measurement without reviving a public `MsgToken` compatibility surface.
enum HistoricalMsgToken {
    Undefined,
    Nil,
    Token(Box<HistoricalSeqTraceToken>),
}

struct HistoricalSeqTraceToken;

/// Exact nonwrapping attachment generation needed to reject a stale slot root.
///
/// This is layout vocabulary only. It does not mint, validate, or advance the
/// private generation authority owned by `dreamvm-term`.
#[repr(transparent)]
struct AttachedFragmentGeneration(NonZeroU64);

/// Exact opaque nonowning locator for one resident attached Fragment root.
///
/// The external execution word already packs the one-based attachment slot,
/// exact root word offset, and object kind. The distinct generation prevents
/// an old mailbox root from resolving through a reused slot: resolution first
/// compares this generation with the current slot generation, then interprets
/// the external word. The resident scope supplies the exact `RegionSetOwner`,
/// whose slot retains the Fragment, root group, manifest, and backing. The
/// locator is therefore complete rather than a placeholder for later authority
/// fields. This test-only type has no constructor or projection operation and
/// pulls no attachment authority into production.
struct AttachedFragmentRoot {
    root: ExecutionWord,
    generation: AttachedFragmentGeneration,
}

/// Direct closed value nested under the existing message-or-signal entry.
enum DirectResidentValue {
    Heap(ExecutionWord),
    AttachedFragment(AttachedFragmentRoot),
}

enum DirectNestedInboxEntry {
    Message {
        value: DirectResidentValue,
        token: HistoricalMsgToken,
    },
    Signal(Box<Signal>),
}

/// Fuse the resident-value discriminant with the message-or-signal entry.
///
/// This remains one closed enum. It does not use a Boolean, side table,
/// parallel queue, union, pointer tag, or raw representation.
enum FusedInboxEntry {
    HeapMessage {
        value: ExecutionWord,
        token: HistoricalMsgToken,
    },
    AttachedFragmentMessage {
        value: AttachedFragmentRoot,
        token: HistoricalMsgToken,
    },
    Signal(Box<Signal>),
}

/// Indirect only the cold attached arm while retaining a nested closed value.
enum AttachedBoxedResidentValue {
    Heap(ExecutionWord),
    AttachedFragment(Box<AttachedFragmentRoot>),
}

enum AttachedBoxedInboxEntry {
    Message {
        value: AttachedBoxedResidentValue,
        token: HistoricalMsgToken,
    },
    Signal(Box<Signal>),
}

/// Indirect the complete resident value for every message.
enum WholeBoxedInboxEntry {
    Message {
        value: Box<DirectResidentValue>,
        token: HistoricalMsgToken,
    },
    Signal(Box<Signal>),
}

/// Atomic-sharing control. Resident mailbox entries require no sharing.
enum WholeArcInboxEntry {
    Message {
        value: Arc<DirectResidentValue>,
        token: HistoricalMsgToken,
    },
    Signal(Box<Signal>),
}

/// Safe lower-bound model for the hidden allocation behind `Arc<T>`.
///
/// The public standard-library API exposes the thin handle but not its private
/// allocation layout. Two atomic owner counters plus `T` are unavoidable. The
/// allocator may request additional implementation-specific padding or
/// metadata, so this measured model is deliberately a lower bound rather than
/// an invented exact `ArcInner<T>` claim.
struct ArcBackingLowerBound<T> {
    strong: AtomicUsize,
    weak: AtomicUsize,
    value: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Candidate {
    DirectNested,
    FusedEntry,
    AttachedArmBoxed,
    WholeValueBoxed,
    WholeValueArc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CandidateLayout {
    candidate: Candidate,
    stored_carrier_bytes: usize,
    entry_bytes: usize,
    entry_alignment: usize,
    heap_pointer_indirections: usize,
    attached_pointer_indirections: usize,
    heap_allocations_per_message: usize,
    attached_allocations_per_message: usize,
    heap_backing_requested_bytes_per_message: usize,
    attached_backing_requested_bytes_per_message: usize,
    arc_backing_is_lower_bound: bool,
}

impl CandidateLayout {
    fn queue_layout(self, depth: usize) -> QueueLayout {
        match self.candidate {
            Candidate::DirectNested => queue_layout::<DirectNestedInboxEntry>(self, depth),
            Candidate::FusedEntry => queue_layout::<FusedInboxEntry>(self, depth),
            Candidate::AttachedArmBoxed => queue_layout::<AttachedBoxedInboxEntry>(self, depth),
            Candidate::WholeValueBoxed => queue_layout::<WholeBoxedInboxEntry>(self, depth),
            Candidate::WholeValueArc => queue_layout::<WholeArcInboxEntry>(self, depth),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueueLayout {
    requested_depth: usize,
    actual_capacity: usize,
    queue_backing_requested_bytes: usize,
    heap_total_requested_bytes: usize,
    attached_total_requested_bytes: usize,
}

fn queue_layout<T>(candidate: CandidateLayout, depth: usize) -> QueueLayout {
    let queue = VecDeque::<T>::with_capacity(depth);
    let actual_capacity = queue.capacity();
    let queue_backing_requested_bytes = actual_capacity
        .checked_mul(size_of::<T>())
        .expect("queue backing byte accounting fits usize");
    let heap_total_requested_bytes = queue_backing_requested_bytes
        .checked_add(
            depth
                .checked_mul(candidate.heap_backing_requested_bytes_per_message)
                .expect("heap-arm backing byte accounting fits usize"),
        )
        .expect("heap-arm total byte accounting fits usize");
    let attached_total_requested_bytes = queue_backing_requested_bytes
        .checked_add(
            depth
                .checked_mul(candidate.attached_backing_requested_bytes_per_message)
                .expect("attached-arm backing byte accounting fits usize"),
        )
        .expect("attached-arm total byte accounting fits usize");
    QueueLayout {
        requested_depth: depth,
        actual_capacity,
        queue_backing_requested_bytes,
        heap_total_requested_bytes,
        attached_total_requested_bytes,
    }
}

fn historical_control_queue_layout(depth: usize) -> QueueLayout {
    let queue = VecDeque::<[u8; 1]>::with_capacity(depth);
    let actual_capacity = queue.capacity();
    let queue_backing_requested_bytes = actual_capacity
        .checked_mul(HISTORICAL_CONTROL_ENTRY_BYTES)
        .expect("control queue backing byte accounting fits usize");
    QueueLayout {
        requested_depth: depth,
        actual_capacity,
        queue_backing_requested_bytes,
        heap_total_requested_bytes: queue_backing_requested_bytes,
        attached_total_requested_bytes: queue_backing_requested_bytes,
    }
}

fn candidate_layouts() -> [CandidateLayout; 5] {
    [
        CandidateLayout {
            candidate: Candidate::DirectNested,
            stored_carrier_bytes: size_of::<DirectResidentValue>(),
            entry_bytes: size_of::<DirectNestedInboxEntry>(),
            entry_alignment: align_of::<DirectNestedInboxEntry>(),
            heap_pointer_indirections: 0,
            attached_pointer_indirections: 0,
            heap_allocations_per_message: 0,
            attached_allocations_per_message: 0,
            heap_backing_requested_bytes_per_message: 0,
            attached_backing_requested_bytes_per_message: 0,
            arc_backing_is_lower_bound: false,
        },
        CandidateLayout {
            candidate: Candidate::FusedEntry,
            stored_carrier_bytes: size_of::<AttachedFragmentRoot>(),
            entry_bytes: size_of::<FusedInboxEntry>(),
            entry_alignment: align_of::<FusedInboxEntry>(),
            heap_pointer_indirections: 0,
            attached_pointer_indirections: 0,
            heap_allocations_per_message: 0,
            attached_allocations_per_message: 0,
            heap_backing_requested_bytes_per_message: 0,
            attached_backing_requested_bytes_per_message: 0,
            arc_backing_is_lower_bound: false,
        },
        CandidateLayout {
            candidate: Candidate::AttachedArmBoxed,
            stored_carrier_bytes: size_of::<AttachedBoxedResidentValue>(),
            entry_bytes: size_of::<AttachedBoxedInboxEntry>(),
            entry_alignment: align_of::<AttachedBoxedInboxEntry>(),
            heap_pointer_indirections: 0,
            attached_pointer_indirections: 1,
            heap_allocations_per_message: 0,
            attached_allocations_per_message: 1,
            heap_backing_requested_bytes_per_message: 0,
            attached_backing_requested_bytes_per_message: size_of::<AttachedFragmentRoot>(),
            arc_backing_is_lower_bound: false,
        },
        CandidateLayout {
            candidate: Candidate::WholeValueBoxed,
            stored_carrier_bytes: size_of::<Box<DirectResidentValue>>(),
            entry_bytes: size_of::<WholeBoxedInboxEntry>(),
            entry_alignment: align_of::<WholeBoxedInboxEntry>(),
            heap_pointer_indirections: 1,
            attached_pointer_indirections: 1,
            heap_allocations_per_message: 1,
            attached_allocations_per_message: 1,
            heap_backing_requested_bytes_per_message: size_of::<DirectResidentValue>(),
            attached_backing_requested_bytes_per_message: size_of::<DirectResidentValue>(),
            arc_backing_is_lower_bound: false,
        },
        CandidateLayout {
            candidate: Candidate::WholeValueArc,
            stored_carrier_bytes: size_of::<Arc<DirectResidentValue>>(),
            entry_bytes: size_of::<WholeArcInboxEntry>(),
            entry_alignment: align_of::<WholeArcInboxEntry>(),
            heap_pointer_indirections: 1,
            attached_pointer_indirections: 1,
            heap_allocations_per_message: 1,
            attached_allocations_per_message: 1,
            heap_backing_requested_bytes_per_message: size_of::<
                ArcBackingLowerBound<DirectResidentValue>,
            >(),
            attached_backing_requested_bytes_per_message: size_of::<
                ArcBackingLowerBound<DirectResidentValue>,
            >(),
            arc_backing_is_lower_bound: true,
        },
    ]
}

#[test]
fn pinned_toolchain_resident_mailbox_layout_fails_loudly_on_drift() {
    assert_eq!(size_of::<ExecutionWord>(), 8);
    assert_eq!(align_of::<ExecutionWord>(), 8);
    assert_eq!(size_of::<AttachedFragmentGeneration>(), 8);
    assert_eq!(align_of::<AttachedFragmentGeneration>(), 8);
    assert_eq!(size_of::<Option<AttachedFragmentGeneration>>(), 8);
    assert_eq!(
        size_of::<AttachedFragmentRoot>(),
        ACCEPTED_ATTACHED_ROOT_BYTES,
        "the exact nonowning locator layout drifted on the pinned toolchain"
    );
    assert_eq!(align_of::<AttachedFragmentRoot>(), 8);
    assert!(!needs_drop::<AttachedFragmentRoot>());

    assert_eq!(
        size_of::<DirectResidentValue>(),
        ACCEPTED_RESIDENT_VALUE_BYTES,
        "the selected resident value layout drifted on the pinned toolchain"
    );
    assert_eq!(align_of::<DirectResidentValue>(), 8);
    assert!(!needs_drop::<DirectResidentValue>());
    assert_eq!(size_of::<AttachedBoxedResidentValue>(), 16);
    assert_eq!(align_of::<AttachedBoxedResidentValue>(), 8);

    assert_eq!(size_of::<HistoricalMsgToken>(), 16);
    assert_eq!(align_of::<HistoricalMsgToken>(), 8);
    let historical_entry_bytes = HISTORICAL_CONTROL_ENTRY_BYTES;
    let layouts = candidate_layouts();
    assert!(
        layouts[0].entry_bytes <= MAX_ACCEPTED_COMMON_ENTRY_BYTES,
        "the selected complete common entry exceeded its accepted bound"
    );
    assert_eq!(layouts[0].entry_bytes, historical_entry_bytes);
    assert_eq!(layouts[1].entry_bytes, 32);
    assert_eq!(layouts[2].entry_bytes, 32);
    assert_eq!(layouts[3].entry_bytes, 24);
    assert_eq!(layouts[4].entry_bytes, 24);
    assert!(layouts.iter().all(|layout| layout.entry_alignment == 8));

    assert_eq!(size_of::<LocalFragmentManifest>(), 48);
    assert_eq!(align_of::<LocalFragmentManifest>(), 8);
    assert_eq!(size_of::<RootId>(), 24);
    assert_eq!(align_of::<RootId>(), 8);
    assert_eq!(size_of::<ArcBackingLowerBound<DirectResidentValue>>(), 32);
    assert_eq!(align_of::<ArcBackingLowerBound<DirectResidentValue>>(), 8);

    println!(
        "resident-mailbox-layout-v1 control_entry={} token={} \
         execution_word={} attached_root={} direct_value={} manifest={} \
         existing_root_id={} arc_backing_lower_bound={}",
        historical_entry_bytes,
        size_of::<HistoricalMsgToken>(),
        size_of::<ExecutionWord>(),
        size_of::<AttachedFragmentRoot>(),
        size_of::<DirectResidentValue>(),
        size_of::<LocalFragmentManifest>(),
        size_of::<RootId>(),
        size_of::<ArcBackingLowerBound<DirectResidentValue>>(),
    );
    for layout in layouts {
        println!(
            "resident-mailbox-layout-v1 candidate={:?} carrier={} entry={} align={} \
             heap_depth={} attached_depth={} heap_allocations={} attached_allocations={} \
             heap_backing={} attached_backing={} arc_lower_bound={}",
            layout.candidate,
            layout.stored_carrier_bytes,
            layout.entry_bytes,
            layout.entry_alignment,
            layout.heap_pointer_indirections,
            layout.attached_pointer_indirections,
            layout.heap_allocations_per_message,
            layout.attached_allocations_per_message,
            layout.heap_backing_requested_bytes_per_message,
            layout.attached_backing_requested_bytes_per_message,
            layout.arc_backing_is_lower_bound,
        );
    }
}

#[test]
fn resident_mailbox_backlog_accounting_uses_actual_vecdeque_capacity() {
    let layouts = candidate_layouts();
    for depth in BACKLOG_DEPTHS {
        let control = historical_control_queue_layout(depth);
        assert!(control.actual_capacity >= depth);
        assert_eq!(
            control.actual_capacity, depth,
            "the pinned VecDeque capacity amplification changed"
        );
        assert_eq!(
            control.queue_backing_requested_bytes,
            control.actual_capacity * HISTORICAL_CONTROL_ENTRY_BYTES
        );
        println!(
            "resident-mailbox-backlog-v1 candidate=HistoricalControl depth={} capacity={} \
             queue={} heap_total={} attached_total={}",
            depth,
            control.actual_capacity,
            control.queue_backing_requested_bytes,
            control.heap_total_requested_bytes,
            control.attached_total_requested_bytes,
        );

        for layout in layouts {
            let report = layout.queue_layout(depth);
            assert!(report.actual_capacity >= depth);
            assert_eq!(report.actual_capacity, depth);
            assert_eq!(
                report.queue_backing_requested_bytes,
                report.actual_capacity * layout.entry_bytes
            );
            assert!(report.heap_total_requested_bytes >= report.queue_backing_requested_bytes);
            assert!(report.attached_total_requested_bytes >= report.queue_backing_requested_bytes);
            println!(
                "resident-mailbox-backlog-v1 candidate={:?} depth={} capacity={} queue={} \
                 heap_total={} attached_total={}",
                layout.candidate,
                depth,
                report.actual_capacity,
                report.queue_backing_requested_bytes,
                report.heap_total_requested_bytes,
                report.attached_total_requested_bytes,
            );
        }
    }
}

#[test]
fn direct_closed_enum_is_the_zero_allocation_size_and_depth_leader() {
    let [direct, fused, attached_boxed, whole_boxed, whole_arc] = candidate_layouts();

    assert_eq!(direct.stored_carrier_bytes, 16);
    assert_eq!(direct.entry_bytes, 32);
    assert_eq!(direct.heap_pointer_indirections, 0);
    assert_eq!(direct.attached_pointer_indirections, 0);
    assert_eq!(direct.heap_allocations_per_message, 0);
    assert_eq!(direct.attached_allocations_per_message, 0);

    assert_eq!(direct.entry_bytes, fused.entry_bytes);
    assert_eq!(direct.entry_bytes, attached_boxed.entry_bytes);
    assert!(direct.attached_pointer_indirections < attached_boxed.attached_pointer_indirections);
    assert!(
        direct.attached_allocations_per_message < attached_boxed.attached_allocations_per_message
    );

    for indirect in [whole_boxed, whole_arc] {
        assert!(indirect.entry_bytes < direct.entry_bytes);
        assert!(indirect.heap_pointer_indirections > direct.heap_pointer_indirections);
        assert!(indirect.attached_pointer_indirections > direct.attached_pointer_indirections);
        assert!(indirect.heap_allocations_per_message > direct.heap_allocations_per_message);
        assert!(
            indirect.attached_allocations_per_message > direct.attached_allocations_per_message
        );
        for depth in BACKLOG_DEPTHS {
            let direct_heap = direct.queue_layout(depth).heap_total_requested_bytes;
            let indirect_heap = indirect.queue_layout(depth).heap_total_requested_bytes;
            assert!(direct_heap < indirect_heap);
        }
    }
}
