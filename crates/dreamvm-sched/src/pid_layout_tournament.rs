//! Shadow-only PID-directory and resident-layout tournament.
//!
//! The kernel mirrors the authority transitions needed by RA-4 without
//! mutating a production scheduler, process table, PID generator, inbox
//! directory, migration override, or run queue. Counts describe only the
//! explicit operations declared here. Opaque hash-table probes, allocator
//! metadata, and `Arc` control blocks are reported as excluded rather than
//! guessed.

#![allow(missing_docs)]

use core::mem::{align_of, size_of};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, RwLock};

use dreamvm_process::Process;
use dreamvm_process::inbox::InboxProducer;
use dreamvm_resources::cross_sched::MigrationOverride;

use crate::{LatencyPolicy, Task};

pub const SEGMENT_SLOT_BITS: u32 = 10;
pub const SEGMENT_SLOTS: usize = 1 << SEGMENT_SLOT_BITS;
pub const DIRECTORY_SHARDS: usize = 64;
pub const PID_ID_BITS: u32 = 28;
pub const MAX_PID_ID: u32 = (1 << PID_ID_BITS) - 1;
pub const MEMORY_BUDGET_BYTES: usize = 1 << 30;
pub const DENSE_POPULATIONS: [usize; 2] = [10_000, 100_000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutCandidate {
    CurrentMaps,
    SegmentedIngressBoxedResident,
    StableLeasedCell,
    SplitIndexedHot,
}

impl LayoutCandidate {
    pub const ALL: [Self; 4] = [
        Self::CurrentMaps,
        Self::SegmentedIngressBoxedResident,
        Self::StableLeasedCell,
        Self::SplitIndexedHot,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CurrentMaps => "current_maps",
            Self::SegmentedIngressBoxedResident => "segmented_ingress_boxed_resident",
            Self::StableLeasedCell => "stable_leased_cell",
            Self::SplitIndexedHot => "split_indexed_hot",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutWorkload {
    SameOwnerSend,
    RemoteSend,
    ReceiveRunTurn,
    Migration,
    CloseExit,
    PidReuse,
    StaleRoute,
    SparseHighIdAdmission,
}

impl LayoutWorkload {
    pub const ALL: [Self; 8] = [
        Self::SameOwnerSend,
        Self::RemoteSend,
        Self::ReceiveRunTurn,
        Self::Migration,
        Self::CloseExit,
        Self::PidReuse,
        Self::StaleRoute,
        Self::SparseHighIdAdmission,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SameOwnerSend => "same_owner_send",
            Self::RemoteSend => "remote_send",
            Self::ReceiveRunTurn => "receive_run_turn",
            Self::Migration => "migration",
            Self::CloseExit => "close_exit",
            Self::PidReuse => "pid_reuse",
            Self::StaleRoute => "stale_route",
            Self::SparseHighIdAdmission => "sparse_high_id_admission",
        }
    }

    #[must_use]
    pub const fn units(self) -> u64 {
        match self {
            Self::SameOwnerSend | Self::RemoteSend | Self::ReceiveRunTurn => 64,
            Self::Migration | Self::CloseExit | Self::PidReuse => 8,
            Self::StaleRoute => 16,
            Self::SparseHighIdAdmission => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthorityWork {
    pub directory_lookups: u64,
    pub directory_shard_lookups: u64,
    pub resident_lookups: u64,
    pub generation_checks: u64,
    pub route_generation_checks: u64,
    pub shared_atomics: u64,
    pub shared_locks: u64,
    pub local_cache_line_touches: u64,
    pub remote_cache_line_touches: u64,
    pub pointer_hops: u64,
    pub record_pointer_moves: u64,
    pub record_bytes_copied: u64,
    pub stable_owner_accesses: u64,
    pub queue_operations: u64,
    pub wake_operations: u64,
    pub allocations: u64,
    pub deallocations: u64,
    pub post_migration_body_touches: u64,
    pub post_migration_queue_touches: u64,
    pub post_migration_heap_touches: u64,
    pub stale_route_repairs: u64,
    pub stale_route_rejections: u64,
    pub stale_pid_rejections: u64,
    pub admissions: u64,
    pub reclamations: u64,
}

impl AuthorityWork {
    pub fn merge_from(&mut self, other: Self) {
        macro_rules! merge {
            ($($field:ident),+ $(,)?) => {
                $(self.$field = self.$field.saturating_add(other.$field);)+
            };
        }
        merge! {
            directory_lookups,
            directory_shard_lookups,
            resident_lookups,
            generation_checks,
            route_generation_checks,
            shared_atomics,
            shared_locks,
            local_cache_line_touches,
            remote_cache_line_touches,
            pointer_hops,
            record_pointer_moves,
            record_bytes_copied,
            stable_owner_accesses,
            queue_operations,
            wake_operations,
            allocations,
            deallocations,
            post_migration_body_touches,
            post_migration_queue_touches,
            post_migration_heap_touches,
            stale_route_repairs,
            stale_route_rejections,
            stale_pid_rejections,
            admissions,
            reclamations,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidCoordinates {
    pub id: u32,
    pub serial: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteTicket {
    pub pid: PidCoordinates,
    pub directory_generation: u64,
    pub route_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryState {
    Vacant {
        directory_generation: u64,
    },
    Active {
        pid: PidCoordinates,
        directory_generation: u64,
        owner: u16,
        route_generation: u64,
    },
    Moving {
        pid: PidCoordinates,
        directory_generation: u64,
        source: u16,
        destination: u16,
        route_generation: u64,
    },
    Closing {
        pid: PidCoordinates,
        directory_generation: u64,
        terminal_owner: u16,
        route_generation: u64,
    },
    Dead {
        pid: PidCoordinates,
        directory_generation: u64,
    },
    Exhausted,
}

impl DirectoryState {
    fn ticket(self) -> Option<RouteTicket> {
        match self {
            Self::Active {
                pid,
                directory_generation,
                route_generation,
                ..
            }
            | Self::Moving {
                pid,
                directory_generation,
                route_generation,
                ..
            }
            | Self::Closing {
                pid,
                directory_generation,
                route_generation,
                ..
            } => Some(RouteTicket {
                pid,
                directory_generation,
                route_generation,
            }),
            Self::Vacant { .. } | Self::Dead { .. } | Self::Exhausted => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutPacket {
    pub candidate: LayoutCandidate,
    pub workload: LayoutWorkload,
    pub logical_units: u64,
    pub completed_units: u64,
    pub final_state: DirectoryState,
    pub admitted_attempts: u64,
    pub rejected_attempts: u64,
    pub work: AuthorityWork,
}

impl LayoutPacket {
    #[must_use]
    pub const fn conserves(self) -> bool {
        self.logical_units == self.completed_units
            && self
                .admitted_attempts
                .saturating_add(self.rejected_attempts)
                <= self.logical_units
            && !matches!(self.final_state, DirectoryState::Moving { .. })
    }
}

#[repr(C)]
struct ResidentBodyLayout {
    process: Process,
    task: Task<LatencyPolicy>,
}

#[repr(C)]
struct CurrentLifecycleEntryLayout {
    key: u64,
    process: Process,
}

#[repr(C)]
struct CurrentTaskEntryLayout {
    key: u64,
    task: Task<LatencyPolicy>,
}

#[repr(C)]
struct CurrentDirectoryEntryLayout {
    key: u64,
    home: usize,
    producer: Arc<InboxProducer>,
}

#[repr(C)]
struct CurrentMapHandlesLayout {
    lifecycle: HashMap<u64, ()>,
    tasks: HashMap<u64, ()>,
    directory_shards: [RwLock<()>; 16],
    override_directory: MigrationOverride,
}

#[repr(C)]
struct SegmentTableEntryLayout {
    segment_id: u32,
    segment: usize,
}

#[repr(C)]
struct SegmentShardLayout {
    segments: RwLock<Vec<SegmentTableEntryLayout>>,
}

#[repr(C)]
struct SegmentedTableLayout {
    shards: [SegmentShardLayout; DIRECTORY_SHARDS],
}

#[repr(C)]
struct DirectorySlotLayout {
    arrival: Option<Arc<ArrivalCellLayout>>,
    directory_generation: u64,
    route_generation: u64,
    packed_state: u64,
}

#[repr(C)]
struct DirectorySegmentLayout {
    slots: RwLock<[DirectorySlotLayout; SEGMENT_SLOTS]>,
}

#[repr(C, align(64))]
struct ArrivalCellLayout {
    producer: InboxProducer,
    published_wake: AtomicU64,
    observed_wake: AtomicU64,
    pinned_handles: AtomicUsize,
    reservations: AtomicUsize,
}

#[repr(C)]
struct BoxedResidentEntryLayout {
    key: u64,
    directory_generation: u64,
    route_generation: u64,
    body: Box<ResidentBodyLayout>,
}

#[repr(C, align(64))]
struct StableLeasedCellLayout {
    lease: AtomicU64,
    directory_generation: AtomicU64,
    route_generation: AtomicU64,
    published_wake: AtomicU64,
    observed_wake: AtomicU64,
    body: ResidentBodyLayout,
}

#[repr(C)]
struct StableCellCacheEntryLayout {
    key: u64,
    directory_generation: u64,
    route_generation: u64,
    cell: Arc<StableLeasedCellLayout>,
}

#[repr(C)]
struct SplitHotSlotLayout {
    arrival: Option<Arc<ArrivalCellLayout>>,
    lifecycle_owner: Option<Arc<Process>>,
    execution_owner: Option<Arc<Task<LatencyPolicy>>>,
    directory_generation: AtomicU64,
    route_generation: AtomicU64,
    lease_and_state: AtomicU64,
    published_wake: AtomicU64,
    observed_wake: AtomicU64,
}

#[repr(C)]
struct SplitHotSegmentLayout {
    slots: RwLock<[SplitHotSlotLayout; SEGMENT_SLOTS]>,
}

#[repr(C)]
struct SplitResidentIndexLayout {
    key: u64,
    slot: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutSizes {
    pub process: usize,
    pub task: usize,
    pub resident_body: usize,
    pub inbox_producer: usize,
    pub current_lifecycle_entry: usize,
    pub current_task_entry: usize,
    pub current_directory_entry: usize,
    pub current_table_handles: usize,
    pub segmented_table: usize,
    pub segment_table_entry: usize,
    pub directory_slot: usize,
    pub directory_segment: usize,
    pub arrival_cell: usize,
    pub boxed_resident_entry: usize,
    pub stable_leased_cell: usize,
    pub stable_cell_cache_entry: usize,
    pub split_hot_slot: usize,
    pub split_hot_segment: usize,
    pub split_resident_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryPacket {
    pub candidate: LayoutCandidate,
    pub active_processes: usize,
    pub highest_pid_id: u32,
    pub allocated_segments: usize,
    pub segment_slots: usize,
    pub segment_slack_slots: usize,
    pub table_inline_bytes: usize,
    pub segment_index_bytes: usize,
    pub segment_bytes: usize,
    pub arrival_cell_bytes: usize,
    pub resident_index_bytes: usize,
    pub resident_body_bytes: usize,
    pub known_total_bytes: usize,
    pub known_bytes_per_active_ceil: usize,
    pub declared_object_allocations: usize,
    pub allocator_metadata_excluded: bool,
    pub arc_control_blocks_excluded: bool,
    pub hash_table_buckets_excluded: bool,
    pub known_layout_capacity_under_one_gib: Option<usize>,
}

fn checked_mul(a: usize, b: usize) -> usize {
    a.checked_mul(b)
        .expect("shadow memory multiplication overflow")
}

fn checked_add(a: usize, b: usize) -> usize {
    a.checked_add(b).expect("shadow memory addition overflow")
}

fn segments_for_dense(active: usize) -> usize {
    active.div_ceil(SEGMENT_SLOTS)
}

fn memory_without_capacity(
    candidate: LayoutCandidate,
    active: usize,
    highest_pid_id: u32,
    sparse: bool,
) -> MemoryPacket {
    assert!(active > 0, "memory packets require a positive population");
    assert!(
        highest_pid_id <= MAX_PID_ID,
        "pid id exceeds the 28-bit domain"
    );
    let sizes = PidLayoutTournament::new().sizes();
    let allocated_segments = if candidate == LayoutCandidate::CurrentMaps {
        0
    } else if sparse {
        1
    } else {
        segments_for_dense(active)
    };
    let segment_slots = checked_mul(allocated_segments, SEGMENT_SLOTS);
    let segment_slack_slots = segment_slots.saturating_sub(active);

    let (
        table_inline_bytes,
        segment_index_bytes,
        segment_bytes,
        arrival_cell_bytes,
        resident_index_bytes,
        resident_body_bytes,
        declared_object_allocations,
        hash_table_buckets_excluded,
    ) = match candidate {
        LayoutCandidate::CurrentMaps => (
            sizes.current_table_handles,
            0,
            0,
            checked_mul(active, sizes.inbox_producer),
            checked_mul(
                active,
                checked_add(
                    checked_add(sizes.current_lifecycle_entry, sizes.current_task_entry),
                    sizes.current_directory_entry,
                ),
            ),
            0,
            active,
            true,
        ),
        LayoutCandidate::SegmentedIngressBoxedResident => (
            sizes.segmented_table,
            checked_mul(allocated_segments, sizes.segment_table_entry),
            checked_mul(allocated_segments, sizes.directory_segment),
            checked_mul(active, sizes.arrival_cell),
            checked_mul(active, sizes.boxed_resident_entry),
            checked_mul(active, sizes.resident_body),
            checked_add(checked_mul(active, 2), allocated_segments),
            true,
        ),
        LayoutCandidate::StableLeasedCell => (
            sizes.segmented_table,
            checked_mul(allocated_segments, sizes.segment_table_entry),
            checked_mul(allocated_segments, sizes.directory_segment),
            0,
            checked_mul(active, sizes.stable_cell_cache_entry),
            checked_mul(active, sizes.stable_leased_cell),
            checked_add(active, allocated_segments),
            true,
        ),
        LayoutCandidate::SplitIndexedHot => (
            sizes.segmented_table,
            checked_mul(allocated_segments, sizes.segment_table_entry),
            checked_mul(allocated_segments, sizes.split_hot_segment),
            checked_mul(active, sizes.arrival_cell),
            checked_mul(active, sizes.split_resident_index),
            checked_mul(active, sizes.resident_body),
            checked_add(checked_mul(active, 3), allocated_segments),
            true,
        ),
    };

    let known_total_bytes = [
        table_inline_bytes,
        segment_index_bytes,
        segment_bytes,
        arrival_cell_bytes,
        resident_index_bytes,
        resident_body_bytes,
    ]
    .into_iter()
    .fold(0usize, checked_add);

    MemoryPacket {
        candidate,
        active_processes: active,
        highest_pid_id,
        allocated_segments,
        segment_slots,
        segment_slack_slots,
        table_inline_bytes,
        segment_index_bytes,
        segment_bytes,
        arrival_cell_bytes,
        resident_index_bytes,
        resident_body_bytes,
        known_total_bytes,
        known_bytes_per_active_ceil: known_total_bytes.div_ceil(active),
        declared_object_allocations,
        allocator_metadata_excluded: true,
        arc_control_blocks_excluded: true,
        hash_table_buckets_excluded,
        known_layout_capacity_under_one_gib: None,
    }
}

fn known_layout_capacity(candidate: LayoutCandidate) -> Option<usize> {
    if candidate == LayoutCandidate::CurrentMaps {
        return None;
    }
    let mut low = 0usize;
    let mut high = usize::try_from(MAX_PID_ID).expect("u32 fits usize");
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let highest = u32::try_from(mid).expect("bounded by MAX_PID_ID");
        let bytes = memory_without_capacity(candidate, mid, highest, false).known_total_bytes;
        if bytes <= MEMORY_BUDGET_BYTES {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    Some(low)
}

#[derive(Debug)]
struct Simulation {
    candidate: LayoutCandidate,
    workload: LayoutWorkload,
    state: DirectoryState,
    pinned_handles: u64,
    reservations: u64,
    admitted_attempts: u64,
    rejected_attempts: u64,
    work: AuthorityWork,
}

impl Simulation {
    fn new(candidate: LayoutCandidate, workload: LayoutWorkload) -> Self {
        let id = if workload == LayoutWorkload::SparseHighIdAdmission {
            MAX_PID_ID
        } else {
            17
        };
        Self {
            candidate,
            workload,
            state: DirectoryState::Active {
                pid: PidCoordinates { id, serial: 0 },
                directory_generation: 1,
                owner: 0,
                route_generation: 1,
            },
            pinned_handles: 0,
            reservations: 0,
            admitted_attempts: 0,
            rejected_attempts: 0,
            work: AuthorityWork {
                allocations: if workload == LayoutWorkload::SparseHighIdAdmission {
                    Self::spawn_allocations(candidate).saturating_add(1)
                } else {
                    Self::spawn_allocations(candidate)
                },
                admissions: 1,
                ..AuthorityWork::default()
            },
        }
    }

    const fn spawn_allocations(candidate: LayoutCandidate) -> u64 {
        match candidate {
            LayoutCandidate::CurrentMaps => 1,
            LayoutCandidate::SegmentedIngressBoxedResident => 2,
            LayoutCandidate::StableLeasedCell => 1,
            LayoutCandidate::SplitIndexedHot => 3,
        }
    }

    fn run(mut self) -> LayoutPacket {
        match self.workload {
            LayoutWorkload::SameOwnerSend => self.same_owner_send(),
            LayoutWorkload::RemoteSend => self.remote_send(),
            LayoutWorkload::ReceiveRunTurn => self.receive_run_turn(),
            LayoutWorkload::Migration => self.migration(),
            LayoutWorkload::CloseExit => self.close_exit(),
            LayoutWorkload::PidReuse => self.pid_reuse(),
            LayoutWorkload::StaleRoute => self.stale_route(),
            LayoutWorkload::SparseHighIdAdmission => self.sparse_admission(),
        }
        debug_assert_eq!(self.pinned_handles, 0, "every lookup pin must drain");
        debug_assert_eq!(self.reservations, 0, "every admission must drain");
        let packet = LayoutPacket {
            candidate: self.candidate,
            workload: self.workload,
            logical_units: self.workload.units(),
            completed_units: self.workload.units(),
            final_state: self.state,
            admitted_attempts: self.admitted_attempts,
            rejected_attempts: self.rejected_attempts,
            work: self.work,
        };
        debug_assert!(packet.conserves());
        packet
    }

    fn same_owner_send(&mut self) {
        let units = self.workload.units();
        self.work.resident_lookups += units;
        self.work.generation_checks += units;
        self.work.local_cache_line_touches += units.saturating_mul(2);
        self.work.queue_operations += units;
        self.admitted_attempts += units;

        match self.candidate {
            LayoutCandidate::CurrentMaps => {
                // N > 1 folds the stable producer before direct append. The
                // empty path reads `staged_len`, a shared per-process line.
                self.work.resident_lookups += units.saturating_mul(3);
                self.work.shared_atomics += units;
                self.work.remote_cache_line_touches += units;
            }
            LayoutCandidate::SegmentedIngressBoxedResident => {
                // The scheduler-local entry and exclusive owner are enough.
                // Ordered source-to-destination migration control drains prior
                // remote sends before the migrated sender may execute locally.
                self.work.pointer_hops += units;
            }
            LayoutCandidate::StableLeasedCell => {
                self.work.shared_atomics += units;
                self.work.remote_cache_line_touches += units;
                self.work.pointer_hops += units;
                self.work.stable_owner_accesses += units;
            }
            LayoutCandidate::SplitIndexedHot => {
                self.work.shared_atomics += units;
                self.work.remote_cache_line_touches += units;
                self.work.pointer_hops += units.saturating_mul(2);
                self.work.stable_owner_accesses += units;
            }
        }
    }

    fn remote_send(&mut self) {
        let units = self.workload.units();
        self.work.directory_lookups += units;
        self.work.directory_shard_lookups += units;
        self.work.generation_checks += units.saturating_mul(2);
        self.work.route_generation_checks += units.saturating_mul(2);
        self.work.shared_locks += units.saturating_mul(2);
        self.work.shared_atomics += units.saturating_mul(4);
        self.work.remote_cache_line_touches += units.saturating_mul(3);
        self.work.pointer_hops += units.saturating_mul(2);
        self.work.queue_operations += units.saturating_mul(2);
        self.work.wake_operations += units;
        self.work.admissions += units;
        self.admitted_attempts += units;

        if self.candidate == LayoutCandidate::CurrentMaps {
            // Current routing may consult the override before the producer
            // directory and clones a producer handle from a second map.
            self.work.directory_lookups += units;
            self.work.directory_shard_lookups += units;
            self.work.shared_atomics += units;
            self.work.shared_locks += units;
            self.work.pointer_hops += units;
            self.work.generation_checks -= units.saturating_mul(2);
            self.work.route_generation_checks -= units.saturating_mul(2);
        }
    }

    fn receive_run_turn(&mut self) {
        let units = self.workload.units();
        self.work.resident_lookups += units;
        self.work.local_cache_line_touches += units.saturating_mul(3);
        self.work.queue_operations += units.saturating_mul(2);

        match self.candidate {
            LayoutCandidate::CurrentMaps => {
                self.work.resident_lookups += units;
            }
            LayoutCandidate::SegmentedIngressBoxedResident => {
                self.work.pointer_hops += units;
            }
            LayoutCandidate::StableLeasedCell => {
                self.work.shared_atomics += units.saturating_mul(2);
                self.work.remote_cache_line_touches += units;
                self.work.pointer_hops += units;
                self.work.stable_owner_accesses += units;
            }
            LayoutCandidate::SplitIndexedHot => {
                self.work.shared_atomics += units;
                self.work.remote_cache_line_touches += units;
                self.work.pointer_hops += units.saturating_mul(2);
                self.work.stable_owner_accesses += units.saturating_mul(2);
            }
        }
    }

    fn migration(&mut self) {
        for _ in 0..self.workload.units() {
            let destination = match self.state {
                DirectoryState::Active { owner: 0, .. } => 1,
                DirectoryState::Active { .. } => 0,
                _ => unreachable!("migration starts active"),
            };
            self.begin_move(destination);
            self.finish_move();
        }
    }

    fn begin_move(&mut self, destination: u16) {
        let DirectoryState::Active {
            pid,
            directory_generation,
            owner,
            route_generation,
        } = self.state
        else {
            unreachable!("only an active entry may move");
        };
        let next_route = route_generation
            .checked_add(1)
            .expect("route generation must terminalize before wrap");
        self.state = DirectoryState::Moving {
            pid,
            directory_generation,
            source: owner,
            destination,
            route_generation: next_route,
        };
        self.work.directory_lookups += 1;
        self.work.directory_shard_lookups += 1;
        self.work.generation_checks += 1;
        if self.candidate != LayoutCandidate::CurrentMaps {
            self.work.route_generation_checks += 1;
        }
        self.work.shared_locks += 1;
        self.work.shared_atomics += 1;
        self.work.remote_cache_line_touches += 1;
        self.work.queue_operations += 1;
        self.work.wake_operations += 1;

        match self.candidate {
            LayoutCandidate::CurrentMaps => {
                self.work.resident_lookups += 4;
                self.work.shared_locks += 3;
                self.work.shared_atomics += 4;
                self.work.record_bytes_copied = self
                    .work
                    .record_bytes_copied
                    .saturating_add(u64::try_from(size_of::<ResidentBodyLayout>()).unwrap());
            }
            LayoutCandidate::SegmentedIngressBoxedResident => {
                self.work.resident_lookups += 1;
                self.work.record_pointer_moves += 1;
                self.work.pointer_hops += 1;
            }
            LayoutCandidate::StableLeasedCell => {
                self.work.shared_atomics += 2;
                self.work.record_pointer_moves += 1;
                self.work.stable_owner_accesses += 1;
            }
            LayoutCandidate::SplitIndexedHot => {
                self.work.shared_atomics += 2;
                self.work.record_pointer_moves += 1;
                self.work.stable_owner_accesses += 2;
            }
        }
    }

    fn finish_move(&mut self) {
        let DirectoryState::Moving {
            pid,
            directory_generation,
            destination,
            route_generation,
            ..
        } = self.state
        else {
            unreachable!("move completion requires Moving");
        };
        self.state = DirectoryState::Active {
            pid,
            directory_generation,
            owner: destination,
            route_generation,
        };
        self.work.directory_shard_lookups += 1;
        self.work.generation_checks += 1;
        if self.candidate != LayoutCandidate::CurrentMaps {
            self.work.route_generation_checks += 1;
        }
        self.work.shared_locks += 1;
        self.work.shared_atomics += 1;
        self.work.local_cache_line_touches += 1;
        self.work.queue_operations += 1;
        self.work.post_migration_body_touches += 1;
        self.work.post_migration_queue_touches += 1;
        self.work.post_migration_heap_touches += 1;
        if self.candidate != LayoutCandidate::CurrentMaps {
            self.work.remote_cache_line_touches += 3;
        }
    }

    fn close_exit(&mut self) {
        for index in 0..self.workload.units() {
            self.close_to_dead();
            if index + 1 != self.workload.units() {
                self.reclaim_and_reactivate();
            }
        }
    }

    fn close_to_dead(&mut self) {
        let DirectoryState::Active {
            pid,
            directory_generation,
            owner,
            route_generation,
        } = self.state
        else {
            unreachable!("close starts active");
        };
        self.state = DirectoryState::Closing {
            pid,
            directory_generation,
            terminal_owner: owner,
            route_generation,
        };
        self.work.directory_lookups += 1;
        self.work.directory_shard_lookups += 1;
        self.work.generation_checks += 1;
        if self.candidate != LayoutCandidate::CurrentMaps {
            self.work.route_generation_checks += 1;
        }
        self.work.shared_locks += 2;
        self.work.shared_atomics += 2;
        self.work.remote_cache_line_touches += 1;
        self.work.queue_operations += 1;
        debug_assert_eq!(self.pinned_handles, 0);
        debug_assert_eq!(self.reservations, 0);
        self.state = DirectoryState::Dead {
            pid,
            directory_generation,
        };
        self.work.deallocations += Self::spawn_allocations(self.candidate);
    }

    fn reclaim_and_reactivate(&mut self) {
        let DirectoryState::Dead {
            pid,
            directory_generation,
        } = self.state
        else {
            unreachable!("reclamation starts dead");
        };
        assert_eq!(self.pinned_handles, 0);
        assert_eq!(self.reservations, 0);
        let next_generation = directory_generation
            .checked_add(1)
            .expect("directory generation must terminalize before wrap");
        self.state = DirectoryState::Vacant {
            directory_generation: next_generation,
        };
        self.work.reclamations += 1;
        let next_serial = pid
            .serial
            .checked_add(1)
            .expect("public PID serial must terminalize before exact reuse");
        self.state = DirectoryState::Active {
            pid: PidCoordinates {
                id: pid.id,
                serial: next_serial,
            },
            directory_generation: next_generation,
            owner: 0,
            route_generation: 1,
        };
        self.work.allocations += Self::spawn_allocations(self.candidate);
        self.work.admissions += 1;
    }

    fn pid_reuse(&mut self) {
        for _ in 0..self.workload.units() {
            let stale = self.state.ticket().expect("active route");
            self.close_to_dead();
            self.reclaim_and_reactivate();
            self.work.generation_checks += 1;
            self.work.stale_pid_rejections += 1;
            self.rejected_attempts += 1;
            assert_ne!(self.state.ticket(), Some(stale));
        }
    }

    fn stale_route(&mut self) {
        let stale = self.state.ticket().expect("active route");
        self.begin_move(1);
        self.finish_move();
        for _ in 0..self.workload.units() {
            self.pin_route();
            let current = self.state.ticket().expect("active route");
            self.work.generation_checks += 1;
            if self.candidate != LayoutCandidate::CurrentMaps {
                self.work.route_generation_checks += 1;
            }
            if stale.directory_generation == current.directory_generation
                && stale.route_generation != current.route_generation
            {
                if self.candidate == LayoutCandidate::CurrentMaps {
                    // Current production has no route ticket. It recognizes a
                    // stale home through the unversioned override and repairs
                    // the route instead of rejecting a generation.
                    self.work.stale_route_repairs += 1;
                } else {
                    self.work.stale_route_rejections += 1;
                    self.rejected_attempts += 1;
                }
            } else {
                panic!("migration must stale the prior route only");
            }
            self.unpin_route();
        }
    }

    fn pin_route(&mut self) {
        self.work.directory_lookups += 1;
        self.work.directory_shard_lookups += 1;
        self.work.shared_locks += 1;
        self.work.shared_atomics += 1;
        self.work.remote_cache_line_touches += 1;
        self.pinned_handles += 1;
    }

    fn unpin_route(&mut self) {
        self.work.shared_atomics += 1;
        self.pinned_handles -= 1;
    }

    fn sparse_admission(&mut self) {
        self.work.directory_lookups += 1;
        self.work.directory_shard_lookups += 1;
        self.work.generation_checks += 1;
        self.work.shared_locks += 1;
        self.work.shared_atomics += 1;
        self.work.local_cache_line_touches += 1;
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PidLayoutTournament;

impl PidLayoutTournament {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[must_use]
    pub fn run(self, candidate: LayoutCandidate, workload: LayoutWorkload) -> LayoutPacket {
        Simulation::new(candidate, workload).run()
    }

    #[must_use]
    pub const fn sizes(self) -> LayoutSizes {
        LayoutSizes {
            process: size_of::<Process>(),
            task: size_of::<Task<LatencyPolicy>>(),
            resident_body: size_of::<ResidentBodyLayout>(),
            inbox_producer: size_of::<InboxProducer>(),
            current_lifecycle_entry: size_of::<CurrentLifecycleEntryLayout>(),
            current_task_entry: size_of::<CurrentTaskEntryLayout>(),
            current_directory_entry: size_of::<CurrentDirectoryEntryLayout>(),
            current_table_handles: size_of::<CurrentMapHandlesLayout>(),
            segmented_table: size_of::<SegmentedTableLayout>(),
            segment_table_entry: size_of::<SegmentTableEntryLayout>(),
            directory_slot: size_of::<DirectorySlotLayout>(),
            directory_segment: size_of::<DirectorySegmentLayout>(),
            arrival_cell: size_of::<ArrivalCellLayout>(),
            boxed_resident_entry: size_of::<BoxedResidentEntryLayout>(),
            stable_leased_cell: size_of::<StableLeasedCellLayout>(),
            stable_cell_cache_entry: size_of::<StableCellCacheEntryLayout>(),
            split_hot_slot: size_of::<SplitHotSlotLayout>(),
            split_hot_segment: size_of::<SplitHotSegmentLayout>(),
            split_resident_index: size_of::<SplitResidentIndexLayout>(),
        }
    }

    #[must_use]
    pub fn alignments(self) -> [(&'static str, usize); 6] {
        [
            ("resident_body", align_of::<ResidentBodyLayout>()),
            ("directory_slot", align_of::<DirectorySlotLayout>()),
            ("arrival_cell", align_of::<ArrivalCellLayout>()),
            (
                "boxed_resident_entry",
                align_of::<BoxedResidentEntryLayout>(),
            ),
            ("stable_leased_cell", align_of::<StableLeasedCellLayout>()),
            ("split_hot_slot", align_of::<SplitHotSlotLayout>()),
        ]
    }

    /// Calculate the declared layout bytes for a dense live-PID prefix.
    ///
    /// # Panics
    ///
    /// Panics when `active` is zero, exceeds the 28-bit PID-id domain, or the
    /// declared layout arithmetic cannot fit in `usize`.
    #[must_use]
    pub fn dense_memory(self, candidate: LayoutCandidate, active: usize) -> MemoryPacket {
        assert!(active <= usize::try_from(MAX_PID_ID).expect("u32 fits usize"));
        let highest = u32::try_from(active).expect("bounded population");
        let mut packet = memory_without_capacity(candidate, active, highest, false);
        packet.known_layout_capacity_under_one_gib = known_layout_capacity(candidate);
        packet
    }

    #[must_use]
    pub fn sparse_high_id_memory(self, candidate: LayoutCandidate) -> MemoryPacket {
        let mut packet = memory_without_capacity(candidate, 1, MAX_PID_ID, true);
        packet.known_layout_capacity_under_one_gib = known_layout_capacity(candidate);
        packet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fixed_packet_conserves_work_and_leaves_no_moving_entry() {
        let tournament = PidLayoutTournament::new();
        for candidate in LayoutCandidate::ALL {
            for workload in LayoutWorkload::ALL {
                let packet = tournament.run(candidate, workload);
                assert!(
                    packet.conserves(),
                    "{candidate:?} {workload:?}: {packet:#?}"
                );
            }
        }
    }

    #[test]
    fn proof_leader_keeps_same_owner_send_local_and_moves_only_a_pointer() {
        let tournament = PidLayoutTournament::new();
        let send = tournament.run(
            LayoutCandidate::SegmentedIngressBoxedResident,
            LayoutWorkload::SameOwnerSend,
        );
        assert_eq!(send.work.directory_lookups, 0);
        assert_eq!(send.work.shared_atomics, 0);
        assert_eq!(send.work.remote_cache_line_touches, 0);

        let migration = tournament.run(
            LayoutCandidate::SegmentedIngressBoxedResident,
            LayoutWorkload::Migration,
        );
        assert_eq!(
            migration.work.record_pointer_moves,
            LayoutWorkload::Migration.units()
        );
        assert_eq!(migration.work.record_bytes_copied, 0);
        assert_eq!(
            migration.work.post_migration_body_touches,
            LayoutWorkload::Migration.units()
        );
        assert_eq!(
            migration.work.post_migration_queue_touches,
            LayoutWorkload::Migration.units()
        );
        assert_eq!(
            migration.work.post_migration_heap_touches,
            LayoutWorkload::Migration.units()
        );
    }

    #[test]
    fn stale_route_and_pid_reuse_never_admit_old_authority() {
        let tournament = PidLayoutTournament::new();
        for candidate in LayoutCandidate::ALL {
            let stale = tournament.run(candidate, LayoutWorkload::StaleRoute);
            assert_eq!(stale.admitted_attempts, 0);
            if candidate == LayoutCandidate::CurrentMaps {
                assert_eq!(stale.rejected_attempts, 0);
                assert_eq!(
                    stale.work.stale_route_repairs,
                    LayoutWorkload::StaleRoute.units()
                );
                assert_eq!(stale.work.stale_route_rejections, 0);
            } else {
                assert_eq!(stale.rejected_attempts, LayoutWorkload::StaleRoute.units());
                assert_eq!(
                    stale.work.stale_route_rejections,
                    LayoutWorkload::StaleRoute.units()
                );
                assert_eq!(stale.work.stale_route_repairs, 0);
            }

            let reuse = tournament.run(candidate, LayoutWorkload::PidReuse);
            assert_eq!(reuse.admitted_attempts, 0);
            assert_eq!(reuse.rejected_attempts, LayoutWorkload::PidReuse.units());
            assert_eq!(
                reuse.work.stale_pid_rejections,
                LayoutWorkload::PidReuse.units()
            );
        }
    }

    #[test]
    fn current_control_never_claims_a_route_generation_check() {
        let tournament = PidLayoutTournament::new();
        for workload in LayoutWorkload::ALL {
            assert_eq!(
                tournament
                    .run(LayoutCandidate::CurrentMaps, workload)
                    .work
                    .route_generation_checks,
                0,
                "current production has no route generation in {workload:?}"
            );
        }
    }

    #[test]
    fn segmented_memory_charges_slack_and_sparse_high_id_once() {
        let tournament = PidLayoutTournament::new();
        for candidate in [
            LayoutCandidate::SegmentedIngressBoxedResident,
            LayoutCandidate::StableLeasedCell,
            LayoutCandidate::SplitIndexedHot,
        ] {
            let ten_k = tournament.dense_memory(candidate, 10_000);
            assert_eq!(ten_k.allocated_segments, 10);
            assert_eq!(ten_k.segment_slots, 10_240);
            assert_eq!(ten_k.segment_slack_slots, 240);
            assert!(ten_k.known_layout_capacity_under_one_gib.is_some());

            let hundred_k = tournament.dense_memory(candidate, 100_000);
            assert_eq!(hundred_k.allocated_segments, 98);
            assert_eq!(hundred_k.segment_slots, 100_352);
            assert_eq!(hundred_k.segment_slack_slots, 352);

            let sparse = tournament.sparse_high_id_memory(candidate);
            assert_eq!(sparse.highest_pid_id, MAX_PID_ID);
            assert_eq!(sparse.allocated_segments, 1);
            assert_eq!(sparse.segment_slack_slots, SEGMENT_SLOTS - 1);
        }
    }

    #[test]
    fn memory_arithmetic_names_every_excluded_control_byte() {
        let tournament = PidLayoutTournament::new();
        for candidate in LayoutCandidate::ALL {
            let packet = tournament.dense_memory(candidate, 10_000);
            assert!(packet.known_total_bytes >= packet.resident_body_bytes);
            assert!(packet.allocator_metadata_excluded);
            assert!(packet.arc_control_blocks_excluded);
            assert!(packet.hash_table_buckets_excluded);
        }
        assert_eq!(
            tournament
                .dense_memory(LayoutCandidate::CurrentMaps, 10_000)
                .known_layout_capacity_under_one_gib,
            None,
            "opaque current HashMap allocation prevents a known-byte capacity"
        );
    }
}
