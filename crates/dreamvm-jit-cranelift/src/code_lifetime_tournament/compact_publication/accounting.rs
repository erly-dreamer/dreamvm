//! Memory authority for the compact publication and holder tournament.
//!
//! The accounting boundary separates the allocation shared by one table from
//! the owner bytes retained by each live holder. Capacity payload is charged
//! once. Initialized extents, inline holder state, and retained `Arc` handles
//! are reported as subsets and are not added again.

use core::mem::size_of;

use super::holders::{
    CompactActiveLease, CompactExactGenerationLease, CompactExitLease, CompactStatepointLease,
    CompactSuspendedLease, DirectOwned, Heap8ExitLease, Heap8SuspendedLease, HolderPhase,
};
use super::{
    Arc, CompactBindingRef, CompactCodeBindingTable, CompactHolderCounts, CompactPublicationToken,
    CompactRoute, CompactSlot, CompactTableInner, CompactTableShared, CompactTokenError,
    CompactTokenPolicy, Heap8TokenPolicy, lock,
};

/// Memory that safe Rust does not expose precisely enough to count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactAuthorityMemoryUnavailable {
    /// Allocation headers and allocator usable-size rounding are unavailable.
    AllocatorHeadersAndUsableSizeRounding,
    /// The private header and alignment within each `Arc` allocation are unavailable.
    ArcControlBlockAndAlignment,
}

/// Exact owner and payload layout for one compact-token policy.
///
/// Subset fields are descriptive. They are never added to the shared or
/// retained totals a second time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAuthorityMemoryLayout {
    /// Caller-owned table handle. Clones are outside holder accounting.
    pub table_handle_owner_bytes: u64,
    /// Caller-owned publication token, outside live-holder accounting.
    ///
    /// Plain token drop deliberately performs no table mutation, so this
    /// static owner size is not mislabeled as an exact live-token count.
    pub publication_token_owner_bytes: u64,
    /// Caller-owned navigation handle, outside live-holder accounting.
    pub binding_ref_owner_bytes: u64,
    /// Payload retained once by the table's shared `Arc` allocation.
    pub shared_table_payload_bytes: u64,
    /// Inline owner of the segmented-storage vector, already in the shared payload.
    pub segment_vec_owner_bytes: u64,
    /// Inline owner of the free-slot vector, already in the shared payload.
    pub free_slot_vec_owner_bytes: u64,
    /// Inline owner of the route vector, already in the shared payload.
    pub route_vec_owner_bytes: u64,
    /// One owner stored in the segmented-storage vector's allocation.
    pub segment_owner_bytes: u64,
    /// One initialized slot in a segment allocation.
    pub slot_bytes: u64,
    /// Holder counters inside an occupied slot, already included in `slot_bytes`.
    pub holder_state_bytes_per_slot: u64,
    /// One initialized free-slot index.
    pub free_slot_bytes: u64,
    /// One initialized route.
    pub route_bytes: u64,
    /// Run-bound active authority outer value.
    pub active_outer_bytes: u64,
    /// Suspended-authority outer value.
    pub suspended_outer_bytes: u64,
    /// Exit-authority outer value.
    pub exit_outer_bytes: u64,
    /// Statepoint-authority outer value.
    pub statepoint_outer_bytes: u64,
    /// Exact-generation-authority outer value.
    pub exact_generation_outer_bytes: u64,
    /// Unique heap-cell payload for one suspended or exit owner.
    ///
    /// This is nonzero only for Heap8. It contains the retained table `Arc`
    /// handle and route key, so those fields are not added again.
    pub stopped_unique_heap_cell_payload_bytes: u64,
    /// Retained table `Arc` handle inside a stopped or opaque owner.
    ///
    /// This is a subset of an outer owner or Heap8 heap cell.
    pub retained_table_arc_handle_bytes: u64,
    /// Exact route key inside a stopped or opaque owner.
    ///
    /// This is a subset of an outer owner or Heap8 heap cell.
    pub retained_route_key_bytes: u64,
}

/// Capacity-backed allocation owned once by one compact table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactSharedMemorySnapshot {
    pub table_payload_bytes: u64,
    pub segment_owner_initialized_bytes: u64,
    pub segment_owner_capacity_bytes: u64,
    pub slot_initialized_bytes: u64,
    pub slot_capacity_bytes: u64,
    pub free_slot_initialized_bytes: u64,
    pub free_slot_capacity_bytes: u64,
    pub route_initialized_bytes: u64,
    pub route_capacity_bytes: u64,
    /// Holder-state subset of resident slot payload, not an additional charge.
    pub resident_holder_state_bytes: u64,
    /// Current shared payload counted exactly once.
    pub current_accounted_bytes: u64,
    /// Largest simultaneous shared payload retained by this table.
    pub peak_accounted_bytes: u64,
}

/// Live holder authority retained outside shared table storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactRetainedAuthorityMemorySnapshot {
    /// Current outer values for all live holder phases.
    pub current_outer_bytes: u64,
    pub peak_outer_bytes: u64,
    /// Current unique Heap8 cell payload. Zero for direct-owner policies.
    pub current_unique_heap_cell_payload_bytes: u64,
    pub peak_unique_heap_cell_payload_bytes: u64,
    /// `Arc` handle bytes inside live stopped and opaque authorities.
    ///
    /// This is a subset of outer values or Heap8 cells, not an added charge.
    pub current_retained_table_arc_handle_bytes: u64,
    pub peak_retained_table_arc_handle_bytes: u64,
    /// Outer values plus unique heap-cell payload, with no subset double count.
    pub current_accounted_bytes: u64,
    /// Largest simultaneous retained-authority charge.
    pub peak_accounted_bytes: u64,
}

/// Checked memory snapshot for one unselected compact-token policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactAuthorityMemorySnapshot {
    pub policy: &'static str,
    /// Accounting is evidence only and cannot select a tournament candidate.
    pub selected_for_production: bool,
    pub layout: CompactAuthorityMemoryLayout,
    /// Holder phases observed under the same table lock as all memory fields.
    pub holders: super::super::BindingQuiescence,
    pub shared: CompactSharedMemorySnapshot,
    pub retained_authority: CompactRetainedAuthorityMemorySnapshot,
    /// Shared allocation plus per-holder outer and unique-cell ownership.
    pub current_accounted_bytes: u64,
    /// Largest simultaneous aggregate observed under the table mutex.
    pub peak_accounted_bytes: u64,
    pub unavailable: [CompactAuthorityMemoryUnavailable; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CompactMemoryLedger {
    current_shared_bytes: u64,
    peak_shared_bytes: u64,
    current_outer_bytes: u64,
    peak_outer_bytes: u64,
    current_unique_heap_cell_bytes: u64,
    peak_unique_heap_cell_bytes: u64,
    current_retained_arc_handle_bytes: u64,
    peak_retained_arc_handle_bytes: u64,
    peak_retained_authority_bytes: u64,
    peak_accounted_bytes: u64,
}

#[derive(Clone, Copy)]
struct HolderMemoryShape {
    outer_bytes: u64,
    unique_heap_cell_bytes: u64,
    retained_arc_handle_bytes: u64,
}

impl CompactMemoryLedger {
    pub(super) fn with_shared_bytes(shared_bytes: u64) -> Result<Self, CompactTokenError> {
        let mut ledger = Self {
            current_shared_bytes: shared_bytes,
            peak_shared_bytes: shared_bytes,
            ..Self::default()
        };
        ledger.observe_peaks()?;
        Ok(ledger)
    }

    pub(super) fn with_added_shared_bytes(mut self, bytes: u64) -> Result<Self, CompactTokenError> {
        self.current_shared_bytes = self
            .current_shared_bytes
            .checked_add(bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        self.observe_peaks()?;
        Ok(self)
    }

    pub(super) fn with_holder_acquired<P: CompactTokenPolicy>(
        mut self,
        phase: HolderPhase,
    ) -> Result<Self, CompactTokenError> {
        self.add_shape(holder_memory_shape::<P>(phase)?)?;
        self.observe_peaks()?;
        Ok(self)
    }

    pub(super) fn with_holder_transferred<P: CompactTokenPolicy>(
        mut self,
        from: HolderPhase,
        to: HolderPhase,
    ) -> Result<Self, CompactTokenError> {
        self.remove_shape(holder_memory_shape::<P>(from)?)?;
        self.add_shape(holder_memory_shape::<P>(to)?)?;
        self.observe_peaks()?;
        Ok(self)
    }

    pub(super) fn with_holder_released<P: CompactTokenPolicy>(
        mut self,
        phase: HolderPhase,
    ) -> Result<Self, CompactTokenError> {
        self.remove_shape(holder_memory_shape::<P>(phase)?)?;
        self.observe_peaks()?;
        Ok(self)
    }

    fn add_shape(&mut self, shape: HolderMemoryShape) -> Result<(), CompactTokenError> {
        self.current_outer_bytes = self
            .current_outer_bytes
            .checked_add(shape.outer_bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        self.current_unique_heap_cell_bytes = self
            .current_unique_heap_cell_bytes
            .checked_add(shape.unique_heap_cell_bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        self.current_retained_arc_handle_bytes = self
            .current_retained_arc_handle_bytes
            .checked_add(shape.retained_arc_handle_bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        Ok(())
    }

    fn remove_shape(&mut self, shape: HolderMemoryShape) -> Result<(), CompactTokenError> {
        self.current_outer_bytes = self
            .current_outer_bytes
            .checked_sub(shape.outer_bytes)
            .ok_or(CompactTokenError::IllegalTransition)?;
        self.current_unique_heap_cell_bytes = self
            .current_unique_heap_cell_bytes
            .checked_sub(shape.unique_heap_cell_bytes)
            .ok_or(CompactTokenError::IllegalTransition)?;
        self.current_retained_arc_handle_bytes = self
            .current_retained_arc_handle_bytes
            .checked_sub(shape.retained_arc_handle_bytes)
            .ok_or(CompactTokenError::IllegalTransition)?;
        Ok(())
    }

    fn observe_peaks(&mut self) -> Result<(), CompactTokenError> {
        let retained = self
            .current_outer_bytes
            .checked_add(self.current_unique_heap_cell_bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        let accounted = self
            .current_shared_bytes
            .checked_add(retained)
            .ok_or(CompactTokenError::CounterOverflow)?;
        self.peak_shared_bytes = self.peak_shared_bytes.max(self.current_shared_bytes);
        self.peak_outer_bytes = self.peak_outer_bytes.max(self.current_outer_bytes);
        self.peak_unique_heap_cell_bytes = self
            .peak_unique_heap_cell_bytes
            .max(self.current_unique_heap_cell_bytes);
        self.peak_retained_arc_handle_bytes = self
            .peak_retained_arc_handle_bytes
            .max(self.current_retained_arc_handle_bytes);
        self.peak_retained_authority_bytes = self.peak_retained_authority_bytes.max(retained);
        self.peak_accounted_bytes = self.peak_accounted_bytes.max(accounted);
        Ok(())
    }
}

impl<P: CompactTokenPolicy> CompactCodeBindingTable<P> {
    /// Captures checked shared-allocation and live-authority ownership.
    pub fn memory_snapshot(&self) -> Result<CompactAuthorityMemorySnapshot, CompactTokenError> {
        lock(&self.shared.inner).memory_snapshot()
    }
}

impl<P: CompactTokenPolicy> CompactTableInner<P> {
    pub(super) fn memory_snapshot(
        &self,
    ) -> Result<CompactAuthorityMemorySnapshot, CompactTokenError> {
        let layout = memory_layout::<P>()?;
        let holders = self.snapshot().quiescence;
        let shared = self.shared_memory_snapshot(layout)?;
        let retained_authority = self.retained_authority_snapshot()?;
        let current_accounted_bytes = shared
            .current_accounted_bytes
            .checked_add(retained_authority.current_accounted_bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        Ok(CompactAuthorityMemorySnapshot {
            policy: P::NAME,
            selected_for_production: false,
            layout,
            holders,
            shared,
            retained_authority,
            current_accounted_bytes,
            peak_accounted_bytes: self.memory_ledger.peak_accounted_bytes,
            unavailable: [
                CompactAuthorityMemoryUnavailable::AllocatorHeadersAndUsableSizeRounding,
                CompactAuthorityMemoryUnavailable::ArcControlBlockAndAlignment,
            ],
        })
    }

    fn shared_memory_snapshot(
        &self,
        layout: CompactAuthorityMemoryLayout,
    ) -> Result<CompactSharedMemorySnapshot, CompactTokenError> {
        let segment_owner_initialized_bytes =
            capacity_bytes::<Vec<CompactSlot<P>>>(self.segments.len())?;
        let segment_owner_capacity_bytes =
            capacity_bytes::<Vec<CompactSlot<P>>>(self.segments.capacity())?;
        let mut slot_initialized_bytes = 0_u64;
        let mut slot_capacity_bytes = 0_u64;
        for segment in &self.segments {
            slot_initialized_bytes = slot_initialized_bytes
                .checked_add(capacity_bytes::<CompactSlot<P>>(segment.len())?)
                .ok_or(CompactTokenError::CounterOverflow)?;
            slot_capacity_bytes = slot_capacity_bytes
                .checked_add(capacity_bytes::<CompactSlot<P>>(segment.capacity())?)
                .ok_or(CompactTokenError::CounterOverflow)?;
        }
        let free_slot_initialized_bytes = capacity_bytes::<u64>(self.free_slots.len())?;
        let free_slot_capacity_bytes = capacity_bytes::<u64>(self.free_slots.capacity())?;
        let route_initialized_bytes = capacity_bytes::<CompactRoute<P>>(self.routes.len())?;
        let route_capacity_bytes = capacity_bytes::<CompactRoute<P>>(self.routes.capacity())?;
        let resident_holder_state_bytes = self
            .occupied_count
            .checked_mul(layout.holder_state_bytes_per_slot)
            .ok_or(CompactTokenError::CounterOverflow)?;
        let current_accounted_bytes = layout
            .shared_table_payload_bytes
            .checked_add(segment_owner_capacity_bytes)
            .and_then(|bytes| bytes.checked_add(slot_capacity_bytes))
            .and_then(|bytes| bytes.checked_add(free_slot_capacity_bytes))
            .and_then(|bytes| bytes.checked_add(route_capacity_bytes))
            .ok_or(CompactTokenError::CounterOverflow)?;
        if current_accounted_bytes != self.memory_ledger.current_shared_bytes {
            return Err(CompactTokenError::IllegalTransition);
        }
        Ok(CompactSharedMemorySnapshot {
            table_payload_bytes: layout.shared_table_payload_bytes,
            segment_owner_initialized_bytes,
            segment_owner_capacity_bytes,
            slot_initialized_bytes,
            slot_capacity_bytes,
            free_slot_initialized_bytes,
            free_slot_capacity_bytes,
            route_initialized_bytes,
            route_capacity_bytes,
            resident_holder_state_bytes,
            current_accounted_bytes,
            peak_accounted_bytes: self.memory_ledger.peak_shared_bytes,
        })
    }

    fn retained_authority_snapshot(
        &self,
    ) -> Result<CompactRetainedAuthorityMemorySnapshot, CompactTokenError> {
        let current_accounted_bytes = self
            .memory_ledger
            .current_outer_bytes
            .checked_add(self.memory_ledger.current_unique_heap_cell_bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
        Ok(CompactRetainedAuthorityMemorySnapshot {
            current_outer_bytes: self.memory_ledger.current_outer_bytes,
            peak_outer_bytes: self.memory_ledger.peak_outer_bytes,
            current_unique_heap_cell_payload_bytes: self
                .memory_ledger
                .current_unique_heap_cell_bytes,
            peak_unique_heap_cell_payload_bytes: self.memory_ledger.peak_unique_heap_cell_bytes,
            current_retained_table_arc_handle_bytes: self
                .memory_ledger
                .current_retained_arc_handle_bytes,
            peak_retained_table_arc_handle_bytes: self.memory_ledger.peak_retained_arc_handle_bytes,
            current_accounted_bytes,
            peak_accounted_bytes: self.memory_ledger.peak_retained_authority_bytes,
        })
    }
}

impl CompactAuthorityMemorySnapshot {
    /// Verifies capacity, subset, holder-phase, and peak equations.
    pub fn conserves(&self) -> bool {
        let shared = &self.shared;
        let retained = &self.retained_authority;
        let layout = &self.layout;
        let holders = self.holders;
        let expected_shared = layout
            .shared_table_payload_bytes
            .checked_add(shared.segment_owner_capacity_bytes)
            .and_then(|bytes| bytes.checked_add(shared.slot_capacity_bytes))
            .and_then(|bytes| bytes.checked_add(shared.free_slot_capacity_bytes))
            .and_then(|bytes| bytes.checked_add(shared.route_capacity_bytes));
        let stopped = holders.suspended.checked_add(holders.exit_records);
        let expected_outer = holders
            .active
            .checked_mul(layout.active_outer_bytes)
            .and_then(|bytes| {
                bytes.checked_add(
                    holders
                        .suspended
                        .checked_mul(layout.suspended_outer_bytes)?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(holders.exit_records.checked_mul(layout.exit_outer_bytes)?)
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    holders
                        .statepoints
                        .checked_mul(layout.statepoint_outer_bytes)?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    holders
                        .exact_generation_references
                        .checked_mul(layout.exact_generation_outer_bytes)?,
                )
            });
        let expected_heap_cells = stopped
            .and_then(|count| count.checked_mul(layout.stopped_unique_heap_cell_payload_bytes));
        let expected_retained_arcs = stopped
            .and_then(|count| count.checked_add(holders.statepoints))
            .and_then(|count| count.checked_add(holders.exact_generation_references))
            .and_then(|count| count.checked_mul(layout.retained_table_arc_handle_bytes));
        let expected_retained =
            expected_outer.and_then(|outer| expected_heap_cells?.checked_add(outer));
        let expected_total =
            expected_shared.and_then(|shared_bytes| expected_retained?.checked_add(shared_bytes));
        let peak_component_bound = shared
            .peak_accounted_bytes
            .checked_add(retained.peak_outer_bytes)
            .and_then(|bytes| bytes.checked_add(retained.peak_unique_heap_cell_payload_bytes));
        let shared_vec_owners = layout
            .segment_vec_owner_bytes
            .checked_add(layout.free_slot_vec_owner_bytes)
            .and_then(|bytes| bytes.checked_add(layout.route_vec_owner_bytes));
        let stopped_inner_owner_bytes = if layout.stopped_unique_heap_cell_payload_bytes == 0 {
            layout.suspended_outer_bytes
        } else {
            layout.stopped_unique_heap_cell_payload_bytes
        };
        let stopped_inner_fields = layout
            .retained_table_arc_handle_bytes
            .checked_add(layout.retained_route_key_bytes);

        !self.selected_for_production
            && self.unavailable
                == [
                    CompactAuthorityMemoryUnavailable::AllocatorHeadersAndUsableSizeRounding,
                    CompactAuthorityMemoryUnavailable::ArcControlBlockAndAlignment,
                ]
            && shared.segment_owner_initialized_bytes <= shared.segment_owner_capacity_bytes
            && shared.slot_initialized_bytes <= shared.slot_capacity_bytes
            && shared.free_slot_initialized_bytes <= shared.free_slot_capacity_bytes
            && shared.route_initialized_bytes <= shared.route_capacity_bytes
            && shared.resident_holder_state_bytes <= shared.slot_initialized_bytes
            && layout.holder_state_bytes_per_slot <= layout.slot_bytes
            && shared_vec_owners.is_some_and(|bytes| bytes <= layout.shared_table_payload_bytes)
            && stopped_inner_fields.is_some_and(|bytes| bytes <= stopped_inner_owner_bytes)
            && expected_shared == Some(shared.current_accounted_bytes)
            && shared.peak_accounted_bytes >= shared.current_accounted_bytes
            && expected_outer == Some(retained.current_outer_bytes)
            && expected_heap_cells == Some(retained.current_unique_heap_cell_payload_bytes)
            && expected_retained_arcs == Some(retained.current_retained_table_arc_handle_bytes)
            && expected_retained == Some(retained.current_accounted_bytes)
            && retained.peak_outer_bytes >= retained.current_outer_bytes
            && retained.peak_unique_heap_cell_payload_bytes
                >= retained.current_unique_heap_cell_payload_bytes
            && retained.peak_retained_table_arc_handle_bytes
                >= retained.current_retained_table_arc_handle_bytes
            && retained.peak_accounted_bytes >= retained.current_accounted_bytes
            && expected_total == Some(self.current_accounted_bytes)
            && self.peak_accounted_bytes >= self.current_accounted_bytes
            && peak_component_bound.is_some_and(|bound| self.peak_accounted_bytes <= bound)
    }
}

pub(super) fn initial_shared_bytes<P: CompactTokenPolicy>(
    segment_owner_capacity: usize,
    free_slot_capacity: usize,
    route_capacity: usize,
) -> Result<u64, CompactTokenError> {
    let mut total = bytes_of::<CompactTableShared<P>>()?;
    for bytes in [
        capacity_bytes::<Vec<CompactSlot<P>>>(segment_owner_capacity)?,
        capacity_bytes::<u64>(free_slot_capacity)?,
        capacity_bytes::<CompactRoute<P>>(route_capacity)?,
    ] {
        total = total
            .checked_add(bytes)
            .ok_or(CompactTokenError::CounterOverflow)?;
    }
    Ok(total)
}

pub(super) fn segment_capacity_bytes<P: CompactTokenPolicy>(
    capacity: usize,
) -> Result<u64, CompactTokenError> {
    capacity_bytes::<CompactSlot<P>>(capacity)
}

fn memory_layout<P: CompactTokenPolicy>() -> Result<CompactAuthorityMemoryLayout, CompactTokenError>
{
    let (suspended_outer_bytes, exit_outer_bytes, stopped_unique_heap_cell_payload_bytes) =
        if P::HEAP_BACKED_STOPPED_OWNER {
            (
                bytes_of::<Heap8SuspendedLease>()?,
                bytes_of::<Heap8ExitLease>()?,
                bytes_of::<DirectOwned<Heap8TokenPolicy>>()?,
            )
        } else {
            (
                bytes_of::<CompactSuspendedLease<P>>()?,
                bytes_of::<CompactExitLease<P>>()?,
                0,
            )
        };
    Ok(CompactAuthorityMemoryLayout {
        table_handle_owner_bytes: bytes_of::<CompactCodeBindingTable<P>>()?,
        publication_token_owner_bytes: bytes_of::<CompactPublicationToken<P>>()?,
        binding_ref_owner_bytes: bytes_of::<CompactBindingRef<P>>()?,
        shared_table_payload_bytes: bytes_of::<CompactTableShared<P>>()?,
        segment_vec_owner_bytes: bytes_of::<Vec<Vec<CompactSlot<P>>>>()?,
        free_slot_vec_owner_bytes: bytes_of::<Vec<u64>>()?,
        route_vec_owner_bytes: bytes_of::<Vec<CompactRoute<P>>>()?,
        segment_owner_bytes: bytes_of::<Vec<CompactSlot<P>>>()?,
        slot_bytes: bytes_of::<CompactSlot<P>>()?,
        holder_state_bytes_per_slot: bytes_of::<CompactHolderCounts>()?,
        free_slot_bytes: bytes_of::<u64>()?,
        route_bytes: bytes_of::<CompactRoute<P>>()?,
        active_outer_bytes: bytes_of::<CompactActiveLease<'static, P>>()?,
        suspended_outer_bytes,
        exit_outer_bytes,
        statepoint_outer_bytes: bytes_of::<CompactStatepointLease<P>>()?,
        exact_generation_outer_bytes: bytes_of::<CompactExactGenerationLease<P>>()?,
        stopped_unique_heap_cell_payload_bytes,
        retained_table_arc_handle_bytes: bytes_of::<Arc<CompactTableShared<P>>>()?,
        retained_route_key_bytes: bytes_of::<P::Key>()?,
    })
}

fn holder_memory_shape<P: CompactTokenPolicy>(
    phase: HolderPhase,
) -> Result<HolderMemoryShape, CompactTokenError> {
    let layout = memory_layout::<P>()?;
    let retained = layout.retained_table_arc_handle_bytes;
    Ok(match phase {
        HolderPhase::Active => HolderMemoryShape {
            outer_bytes: layout.active_outer_bytes,
            unique_heap_cell_bytes: 0,
            retained_arc_handle_bytes: 0,
        },
        HolderPhase::Suspended => HolderMemoryShape {
            outer_bytes: layout.suspended_outer_bytes,
            unique_heap_cell_bytes: layout.stopped_unique_heap_cell_payload_bytes,
            retained_arc_handle_bytes: retained,
        },
        HolderPhase::Exit => HolderMemoryShape {
            outer_bytes: layout.exit_outer_bytes,
            unique_heap_cell_bytes: layout.stopped_unique_heap_cell_payload_bytes,
            retained_arc_handle_bytes: retained,
        },
        HolderPhase::Statepoint => HolderMemoryShape {
            outer_bytes: layout.statepoint_outer_bytes,
            unique_heap_cell_bytes: 0,
            retained_arc_handle_bytes: retained,
        },
        HolderPhase::ExactGeneration => HolderMemoryShape {
            outer_bytes: layout.exact_generation_outer_bytes,
            unique_heap_cell_bytes: 0,
            retained_arc_handle_bytes: retained,
        },
    })
}

fn bytes_of<T>() -> Result<u64, CompactTokenError> {
    u64::try_from(size_of::<T>()).map_err(|_| CompactTokenError::CounterOverflow)
}

fn capacity_bytes<T>(capacity: usize) -> Result<u64, CompactTokenError> {
    let capacity = u64::try_from(capacity).map_err(|_| CompactTokenError::CounterOverflow)?;
    capacity
        .checked_mul(bytes_of::<T>()?)
        .ok_or(CompactTokenError::CounterOverflow)
}
