//! Checked retained-state density for compact code authority candidates.
//!
//! This module aggregates immutable proof snapshots from the compact
//! publication table. It does not implement another table, mutate authority,
//! sample the host, or select a production representation. Population rows
//! scale known retained-state bytes with checked arithmetic. They do not
//! estimate allocator-private metadata, allocation-time peaks, RSS, or time.
//! Phase traces retain the landed state-event ledgers; they do not invent
//! projected lock, allocation, or reference-count operation costs.

use thiserror::Error;

use super::compact_publication::{
    Compact16TokenPolicy, CompactAuthorityMemoryLayout, CompactAuthorityMemorySnapshot,
    CompactAuthorityMemoryUnavailable, CompactCodeBindingTable, CompactHolderLedger,
    CompactSharedMemorySnapshot, CompactStateLedger, CompactTableSnapshot, CompactTokenError,
    CompactTokenPolicy, Heap8TokenPolicy, Wide24TokenPolicy,
};
use super::{BindingQuiescence, BindingTableId, VmLifecycle};

/// Hard cap on caller-supplied density rows in one packet.
pub const MAX_COMPACT_AUTHORITY_ACCOUNTED_RETAINED_STATE_POPULATIONS: usize = 256;

const SCHEMA: &str = "compact_authority_accounted_retained_state_v1";

/// Declaration-order identity for one unselected representation.
///
/// The order is stable for deterministic output. It is not a ranking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactAuthorityAccountedRetainedStateCandidate {
    Compact16,
    Wide24,
    Heap8,
}

impl CompactAuthorityAccountedRetainedStateCandidate {
    pub const ALL: [Self; 3] = [Self::Compact16, Self::Wide24, Self::Heap8];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Compact16 => "compact16",
            Self::Wide24 => "wide24",
            Self::Heap8 => "heap8",
        }
    }

    const fn policy(self) -> &'static str {
        match self {
            Self::Compact16 => Compact16TokenPolicy::NAME,
            Self::Wide24 => Wide24TokenPolicy::NAME,
            Self::Heap8 => Heap8TokenPolicy::NAME,
        }
    }
}

/// Ordered lifecycle checkpoint for one structural trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactAuthorityAccountedRetainedStatePhase {
    Empty,
    Published,
    Reloaded,
    Purging,
    Closing,
    Closed,
}

impl CompactAuthorityAccountedRetainedStatePhase {
    pub const ALL: [Self; 6] = [
        Self::Empty,
        Self::Published,
        Self::Reloaded,
        Self::Purging,
        Self::Closing,
        Self::Closed,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Published => 1,
            Self::Reloaded => 2,
            Self::Purging => 3,
            Self::Closing => 4,
            Self::Closed => 5,
        }
    }
}

/// One immutable pair from the landed state and memory proof APIs.
///
/// Each source snapshot is internally lock-consistent. The aggregate rejects
/// holder drift if concurrent mutation occurs between the two captures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStatePhaseEvidence {
    pub phase: CompactAuthorityAccountedRetainedStatePhase,
    pub state: CompactTableSnapshot,
    pub accounted_retained_state: CompactAuthorityMemorySnapshot,
    pub state_ledger_conserves: bool,
    pub holder_ledger_conserves: bool,
    pub accounted_retained_state_conserves: bool,
}

impl CompactAuthorityAccountedRetainedStatePhaseEvidence {
    /// Capture the landed state and memory proof APIs without changing them.
    pub fn capture<P: CompactTokenPolicy>(
        phase: CompactAuthorityAccountedRetainedStatePhase,
        table: &CompactCodeBindingTable<P>,
    ) -> Result<Self, CompactTokenError> {
        let state = table.snapshot();
        let accounted_retained_state = table.memory_snapshot()?;
        Ok(Self {
            phase,
            state_ledger_conserves: state.state_ledger_conserves(),
            holder_ledger_conserves: state.holder_ledger_conserves(),
            accounted_retained_state_conserves: accounted_retained_state.conserves(),
            state,
            accounted_retained_state,
        })
    }

    #[must_use]
    pub fn conserves(&self) -> bool {
        self.state_ledger_conserves
            && self.holder_ledger_conserves
            && self.accounted_retained_state_conserves
            && self.state.state_ledger_conserves()
            && self.state.holder_ledger_conserves()
            && self.accounted_retained_state.conserves()
            && self.state.quiescence == self.accounted_retained_state.holders
    }
}

/// Fixed phase trace for one candidate and one VM-local table allocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateTrace {
    pub candidate: CompactAuthorityAccountedRetainedStateCandidate,
    pub phases: [CompactAuthorityAccountedRetainedStatePhaseEvidence; 6],
}

/// Caller-owned bounds for the allocation and projection domain.
///
/// VM and holder bounds constrain arithmetic only. The packet allocates rows,
/// not simulated VMs or holders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateBounds {
    pub max_population_rows: usize,
    pub max_vm_population: u64,
    pub max_live_holders_per_vm: u64,
}

/// Explicit homogeneous-VM population projected from one observed phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStatePopulation {
    pub phase: CompactAuthorityAccountedRetainedStatePhase,
    pub vms: u64,
    pub routes_per_vm: u64,
    pub bindings_per_vm: u64,
    pub holders_per_vm: BindingQuiescence,
}

/// Checked total population carried by one candidate row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateCounts {
    pub vms: u64,
    pub routes: u64,
    pub bindings: u64,
    pub active: u64,
    pub suspended: u64,
    pub exit_records: u64,
    pub statepoints: u64,
    pub exact_generation_references: u64,
    pub live_holders: u64,
}

/// Shared table payload and capacity bytes across the explicit VM population.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateSharedBytes {
    pub table_payload_bytes: u64,
    pub segment_owner_initialized_bytes: u64,
    pub segment_owner_capacity_bytes: u64,
    pub slot_initialized_bytes: u64,
    pub slot_capacity_bytes: u64,
    pub free_slot_initialized_bytes: u64,
    pub free_slot_capacity_bytes: u64,
    pub route_initialized_bytes: u64,
    pub route_capacity_bytes: u64,
    /// Subset of slot capacity, not an additional charge.
    pub resident_holder_state_bytes: u64,
    pub current_accounted_bytes: u64,
}

/// Live authority bytes across the explicit VM population.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateHolderBytes {
    pub current_outer_bytes: u64,
    pub current_unique_heap_cell_payload_bytes: u64,
    /// Subset of outer values or Heap8 cells, not an additional charge.
    pub current_retained_table_arc_handle_bytes: u64,
    pub current_accounted_bytes: u64,
}

/// One candidate projection for one explicit population.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateRow {
    pub population_ordinal: u64,
    pub candidate: CompactAuthorityAccountedRetainedStateCandidate,
    pub phase: CompactAuthorityAccountedRetainedStatePhase,
    pub accounted_retained_state_population: CompactAuthorityAccountedRetainedStatePopulation,
    pub population_counts: CompactAuthorityAccountedRetainedStateCounts,
    pub accounted_retained_state_shared_bytes: CompactAuthorityAccountedRetainedStateSharedBytes,
    pub accounted_retained_state_holder_bytes: CompactAuthorityAccountedRetainedStateHolderBytes,
    /// Shared allocation plus holder outer values and unique Heap8 cells.
    pub accounted_retained_state_bytes: u64,
    pub accounted_retained_state_unavailable: [CompactAuthorityMemoryUnavailable; 2],
}

/// Validated proof trace and layout for one unselected candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateCandidatePacket {
    pub candidate: CompactAuthorityAccountedRetainedStateCandidate,
    pub table: BindingTableId,
    pub accounted_retained_state_layout: CompactAuthorityMemoryLayout,
    pub phases: [CompactAuthorityAccountedRetainedStatePhaseEvidence; 6],
}

/// Categories deliberately excluded from retained-state totals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactAuthorityAccountedRetainedStateExcluded {
    AllocatorHeadersAndUsableSizeRounding,
    ArcControlBlockAndAlignment,
    AllocatorTransientPeak,
    CallerOwnedTableHandles,
    PublicationTokensWithoutLiveCensus,
    BindingReferencesWithoutLiveCensus,
    WholeVmOrSystemMemory,
    HostGlobalRssTimingAndThroughput,
}

/// Structural comparison packet with no production selection authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactAuthorityAccountedRetainedStateTournamentPacket {
    pub schema: &'static str,
    pub selected_for_production: bool,
    pub quiet_host_required: bool,
    pub accounted_retained_state_bounds: CompactAuthorityAccountedRetainedStateBounds,
    pub accounted_retained_state_populations: Vec<CompactAuthorityAccountedRetainedStatePopulation>,
    pub candidate_packets: [CompactAuthorityAccountedRetainedStateCandidatePacket; 3],
    pub accounted_retained_state_rows: Vec<CompactAuthorityAccountedRetainedStateRow>,
    pub accounted_retained_state_excluded: [CompactAuthorityAccountedRetainedStateExcluded; 8],
}

/// Typed rejection from structural trace validation or checked projection.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CompactAuthorityAccountedRetainedStateError {
    #[error("compact authority tournament bounds are invalid")]
    InvalidBounds,
    #[error("compact authority packet allocation failed or exceeded its explicit row bound")]
    AllocationFailed,
    #[error("compact authority population arithmetic overflowed")]
    ArithmeticOverflow,
    #[error("compact authority candidate declaration order is invalid")]
    CandidateOrder,
    #[error("compact authority phase declaration order is invalid")]
    PhaseOrder,
    #[error("compact authority phase policy does not match its candidate")]
    PolicyMismatch,
    #[error("compact authority trace changed table identity, limits, or layout")]
    TraceIdentityChanged,
    #[error("compact authority phase proof does not conserve")]
    ProofDoesNotConserve,
    #[error("compact authority trace counters or retained capacities moved backward")]
    TraceRegressed,
    #[error("compact authority candidates did not run the same structural work")]
    CandidateWorkMismatch,
    #[error("compact authority population does not match its shared-capacity phase")]
    PopulationShapeMismatch,
    #[error("compact authority holder population has no resident binding")]
    HolderWithoutBinding,
    #[error("compact authority packet failed its final conservation check")]
    PacketDoesNotConserve,
}

impl CompactAuthorityAccountedRetainedStateTournamentPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        let expected_density_rows = self
            .accounted_retained_state_populations
            .len()
            .checked_mul(CompactAuthorityAccountedRetainedStateCandidate::ALL.len());
        if self.schema != SCHEMA
            || self.selected_for_production
            || self.quiet_host_required
            || self.candidate_packets.len()
                != CompactAuthorityAccountedRetainedStateCandidate::ALL.len()
            || expected_density_rows != Some(self.accounted_retained_state_rows.len())
            || self.accounted_retained_state_excluded != accounted_retained_state_excluded()
            || validate_bounds(
                self.accounted_retained_state_bounds,
                self.accounted_retained_state_populations.len(),
            )
            .is_err()
            || self.candidate_packets.iter().any(|candidate| {
                candidate.table != candidate.phases[0].state.id
                    || candidate.accounted_retained_state_layout
                        != candidate.phases[0].accounted_retained_state.layout
            })
        {
            return false;
        }
        if validate_traces(&self.candidate_packets.clone().map(|candidate| {
            CompactAuthorityAccountedRetainedStateTrace {
                candidate: candidate.candidate,
                phases: candidate.phases,
            }
        }))
        .is_err()
        {
            return false;
        }
        self.accounted_retained_state_populations
            .iter()
            .enumerate()
            .all(|(population_index, population)| {
                CompactAuthorityAccountedRetainedStateCandidate::ALL
                    .into_iter()
                    .enumerate()
                    .all(|(candidate_index, candidate)| {
                        if validate_population(
                            self.accounted_retained_state_bounds,
                            population,
                            &self.candidate_packets[candidate_index],
                        )
                        .is_err()
                        {
                            return false;
                        }
                        let Some(row_index) = population_index
                            .checked_mul(CompactAuthorityAccountedRetainedStateCandidate::ALL.len())
                            .and_then(|base| base.checked_add(candidate_index))
                        else {
                            return false;
                        };
                        let Some(observed) = self.accounted_retained_state_rows.get(row_index)
                        else {
                            return false;
                        };
                        accounted_retained_state_row(
                            u64::try_from(population_index).unwrap_or(u64::MAX),
                            population,
                            &self.candidate_packets[candidate_index],
                        )
                        .is_ok_and(|expected| {
                            expected == *observed && observed.candidate == candidate
                        })
                    })
            })
    }
}

/// Capture a checked comparison from fixed proof traces and explicit rows.
///
/// The function never mutates a table or trace. A bound, reservation, proof,
/// or arithmetic failure discards local work and returns no partial packet.
pub fn capture_compact_authority_accounted_retained_state_tournament(
    bounds: CompactAuthorityAccountedRetainedStateBounds,
    populations: &[CompactAuthorityAccountedRetainedStatePopulation],
    traces: &[CompactAuthorityAccountedRetainedStateTrace; 3],
) -> Result<
    CompactAuthorityAccountedRetainedStateTournamentPacket,
    CompactAuthorityAccountedRetainedStateError,
> {
    validate_bounds(bounds, populations.len())?;
    validate_traces(traces)?;

    let mut owned_populations = Vec::new();
    owned_populations
        .try_reserve_exact(populations.len())
        .map_err(|_| CompactAuthorityAccountedRetainedStateError::AllocationFailed)?;
    owned_populations.extend_from_slice(populations);

    let row_count = populations
        .len()
        .checked_mul(CompactAuthorityAccountedRetainedStateCandidate::ALL.len())
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    let mut accounted_retained_state_rows = Vec::new();
    accounted_retained_state_rows
        .try_reserve_exact(row_count)
        .map_err(|_| CompactAuthorityAccountedRetainedStateError::AllocationFailed)?;

    let candidate_packets =
        std::array::from_fn(
            |index| CompactAuthorityAccountedRetainedStateCandidatePacket {
                candidate: traces[index].candidate,
                table: traces[index].phases[0].state.id,
                accounted_retained_state_layout: traces[index].phases[0]
                    .accounted_retained_state
                    .layout,
                phases: traces[index].phases.clone(),
            },
        );

    for (population_index, population) in populations.iter().enumerate() {
        validate_population(bounds, population, &candidate_packets[0])?;
        let ordinal = u64::try_from(population_index)
            .map_err(|_| CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
        for candidate in &candidate_packets {
            validate_population(bounds, population, candidate)?;
            accounted_retained_state_rows.push(accounted_retained_state_row(
                ordinal, population, candidate,
            )?);
        }
    }

    let packet = CompactAuthorityAccountedRetainedStateTournamentPacket {
        schema: SCHEMA,
        selected_for_production: false,
        quiet_host_required: false,
        accounted_retained_state_bounds: bounds,
        accounted_retained_state_populations: owned_populations,
        candidate_packets,
        accounted_retained_state_rows,
        accounted_retained_state_excluded: accounted_retained_state_excluded(),
    };
    if !packet.conserves() {
        return Err(CompactAuthorityAccountedRetainedStateError::PacketDoesNotConserve);
    }
    Ok(packet)
}

const fn accounted_retained_state_excluded() -> [CompactAuthorityAccountedRetainedStateExcluded; 8]
{
    [
        CompactAuthorityAccountedRetainedStateExcluded::AllocatorHeadersAndUsableSizeRounding,
        CompactAuthorityAccountedRetainedStateExcluded::ArcControlBlockAndAlignment,
        CompactAuthorityAccountedRetainedStateExcluded::AllocatorTransientPeak,
        CompactAuthorityAccountedRetainedStateExcluded::CallerOwnedTableHandles,
        CompactAuthorityAccountedRetainedStateExcluded::PublicationTokensWithoutLiveCensus,
        CompactAuthorityAccountedRetainedStateExcluded::BindingReferencesWithoutLiveCensus,
        CompactAuthorityAccountedRetainedStateExcluded::WholeVmOrSystemMemory,
        CompactAuthorityAccountedRetainedStateExcluded::HostGlobalRssTimingAndThroughput,
    ]
}

fn validate_bounds(
    bounds: CompactAuthorityAccountedRetainedStateBounds,
    populations: usize,
) -> Result<(), CompactAuthorityAccountedRetainedStateError> {
    if bounds.max_population_rows > MAX_COMPACT_AUTHORITY_ACCOUNTED_RETAINED_STATE_POPULATIONS {
        return Err(CompactAuthorityAccountedRetainedStateError::InvalidBounds);
    }
    if populations > bounds.max_population_rows {
        return Err(CompactAuthorityAccountedRetainedStateError::AllocationFailed);
    }
    Ok(())
}

fn validate_traces(
    traces: &[CompactAuthorityAccountedRetainedStateTrace; 3],
) -> Result<(), CompactAuthorityAccountedRetainedStateError> {
    for (index, trace) in traces.iter().enumerate() {
        if trace.candidate != CompactAuthorityAccountedRetainedStateCandidate::ALL[index] {
            return Err(CompactAuthorityAccountedRetainedStateError::CandidateOrder);
        }
        validate_trace(trace)?;
    }
    for phase_index in 0..CompactAuthorityAccountedRetainedStatePhase::ALL.len() {
        let control = &traces[0].phases[phase_index].state;
        for trace in &traces[1..] {
            if !same_structural_work(control, &trace.phases[phase_index].state) {
                return Err(CompactAuthorityAccountedRetainedStateError::CandidateWorkMismatch);
            }
        }
    }
    Ok(())
}

fn validate_trace(
    trace: &CompactAuthorityAccountedRetainedStateTrace,
) -> Result<(), CompactAuthorityAccountedRetainedStateError> {
    let first = &trace.phases[0];
    for (index, evidence) in trace.phases.iter().enumerate() {
        if evidence.phase != CompactAuthorityAccountedRetainedStatePhase::ALL[index] {
            return Err(CompactAuthorityAccountedRetainedStateError::PhaseOrder);
        }
        if evidence.state.policy != trace.candidate.policy()
            || evidence.accounted_retained_state.policy != trace.candidate.policy()
        {
            return Err(CompactAuthorityAccountedRetainedStateError::PolicyMismatch);
        }
        if evidence.state.id != first.state.id
            || evidence.state.limits != first.state.limits
            || evidence.accounted_retained_state.layout != first.accounted_retained_state.layout
        {
            return Err(CompactAuthorityAccountedRetainedStateError::TraceIdentityChanged);
        }
        if !evidence.conserves() {
            return Err(CompactAuthorityAccountedRetainedStateError::ProofDoesNotConserve);
        }
        validate_phase_shape(evidence)?;
        if index > 0 && !trace_non_decreasing(&trace.phases[index - 1], evidence) {
            return Err(CompactAuthorityAccountedRetainedStateError::TraceRegressed);
        }
    }
    Ok(())
}

fn validate_phase_shape(
    evidence: &CompactAuthorityAccountedRetainedStatePhaseEvidence,
) -> Result<(), CompactAuthorityAccountedRetainedStateError> {
    let state = &evidence.state;
    let valid = match evidence.phase {
        CompactAuthorityAccountedRetainedStatePhase::Empty => {
            state.lifecycle == VmLifecycle::Open
                && state.route_count == 0
                && state.logically_resident_bindings == 0
                && state.live_holders == 0
        }
        CompactAuthorityAccountedRetainedStatePhase::Published
        | CompactAuthorityAccountedRetainedStatePhase::Reloaded
        | CompactAuthorityAccountedRetainedStatePhase::Purging => {
            state.lifecycle == VmLifecycle::Open
        }
        CompactAuthorityAccountedRetainedStatePhase::Closing => {
            matches!(state.lifecycle, VmLifecycle::Closing | VmLifecycle::Closed)
                && state.state_ledger.close_begins == 1
        }
        CompactAuthorityAccountedRetainedStatePhase::Closed => {
            state.lifecycle == VmLifecycle::Closed
                && state.logically_resident_bindings == 0
                && state.live_holders == 0
                && state.state_ledger.close_begins == 1
                && state.state_ledger.close_completions == 1
        }
    };
    if valid {
        Ok(())
    } else {
        Err(CompactAuthorityAccountedRetainedStateError::ProofDoesNotConserve)
    }
}

fn trace_non_decreasing(
    before: &CompactAuthorityAccountedRetainedStatePhaseEvidence,
    after: &CompactAuthorityAccountedRetainedStatePhaseEvidence,
) -> bool {
    state_ledger_non_decreasing(&before.state.state_ledger, &after.state.state_ledger)
        && holder_ledger_non_decreasing(&before.state.holder_ledger, &after.state.holder_ledger)
        && before.state.route_count <= after.state.route_count
        && before.state.tombstoned_routes <= after.state.tombstoned_routes
        && before.state.allocated_segments <= after.state.allocated_segments
        && before.state.allocated_slots <= after.state.allocated_slots
        && before.state.tombstoned_slots <= after.state.tombstoned_slots
        && before
            .accounted_retained_state
            .shared
            .segment_owner_capacity_bytes
            <= after
                .accounted_retained_state
                .shared
                .segment_owner_capacity_bytes
        && before.accounted_retained_state.shared.slot_capacity_bytes
            <= after.accounted_retained_state.shared.slot_capacity_bytes
        && before
            .accounted_retained_state
            .shared
            .free_slot_capacity_bytes
            <= after
                .accounted_retained_state
                .shared
                .free_slot_capacity_bytes
        && before.accounted_retained_state.shared.route_capacity_bytes
            <= after.accounted_retained_state.shared.route_capacity_bytes
        && before
            .accounted_retained_state
            .shared
            .current_accounted_bytes
            <= after
                .accounted_retained_state
                .shared
                .current_accounted_bytes
        && before.accounted_retained_state.shared.peak_accounted_bytes
            <= after.accounted_retained_state.shared.peak_accounted_bytes
        && before
            .accounted_retained_state
            .retained_authority
            .peak_outer_bytes
            <= after
                .accounted_retained_state
                .retained_authority
                .peak_outer_bytes
        && before
            .accounted_retained_state
            .retained_authority
            .peak_unique_heap_cell_payload_bytes
            <= after
                .accounted_retained_state
                .retained_authority
                .peak_unique_heap_cell_payload_bytes
        && before
            .accounted_retained_state
            .retained_authority
            .peak_retained_table_arc_handle_bytes
            <= after
                .accounted_retained_state
                .retained_authority
                .peak_retained_table_arc_handle_bytes
        && before
            .accounted_retained_state
            .retained_authority
            .peak_accounted_bytes
            <= after
                .accounted_retained_state
                .retained_authority
                .peak_accounted_bytes
        && before.accounted_retained_state.peak_accounted_bytes
            <= after.accounted_retained_state.peak_accounted_bytes
}

macro_rules! fields_non_decreasing {
    ($before:expr, $after:expr, $($field:ident),+ $(,)?) => {
        true $(&& $before.$field <= $after.$field)+
    };
}

fn state_ledger_non_decreasing(before: &CompactStateLedger, after: &CompactStateLedger) -> bool {
    !before.saturated
        && !after.saturated
        && fields_non_decreasing!(
            before,
            after,
            publication_token_prepare_attempts,
            publication_token_prepare_rejections,
            publication_tokens_prepared,
            publication_tokens_explicitly_abandoned,
            owned_publication_tokens_consumed,
            publication_attempts,
            publication_rejections,
            stale_publication_rejections,
            foreign_publication_rejections,
            publications,
            reloads,
            soft_purge_checks,
            soft_purge_aborts,
            soft_purge_close_supersessions,
            soft_purge_commits,
            hard_purge_commits,
            current_unloads,
            logical_binding_reclaims,
            generation_tombstones,
            prepare_route_headroom_rejections,
            publication_route_headroom_rejections,
            route_tombstones,
            close_begins,
            close_logical_reclaims,
            close_completions,
            peak_occupied_bindings,
        )
}

fn holder_ledger_non_decreasing(before: &CompactHolderLedger, after: &CompactHolderLedger) -> bool {
    !before.saturated
        && !after.saturated
        && fields_non_decreasing!(
            before,
            after,
            holder_acquire_attempts,
            holder_acquire_rejections,
            holder_acquires,
            holder_releases,
            holder_transfer_attempts,
            holder_transfer_rejections,
            holder_transfers,
            active_to_suspended,
            suspended_to_active,
            active_to_exit,
            stopped_owners_created,
            stopped_owners_released,
            statepoint_owners_created,
            statepoint_owners_released,
            exact_generation_owners_created,
            exact_generation_owners_released,
            foreign_token_rejections,
            peak_live_holders,
        )
}

fn same_structural_work(left: &CompactTableSnapshot, right: &CompactTableSnapshot) -> bool {
    left.lifecycle == right.lifecycle
        && left.limits == right.limits
        && left.state_ledger == right.state_ledger
        && left.holder_ledger == right.holder_ledger
        && left.current_bindings == right.current_bindings
        && left.old_bindings == right.old_bindings
        && left.soft_purge_checking_bindings == right.soft_purge_checking_bindings
        && left.purge_bindings == right.purge_bindings
        && left.publication_tokens_not_locally_classified
            == right.publication_tokens_not_locally_classified
        && left.publication_token_adjudication_complete
            == right.publication_token_adjudication_complete
        && left.route_count == right.route_count
        && left.tombstoned_routes == right.tombstoned_routes
        && left.allocated_segments == right.allocated_segments
        && left.allocated_slots == right.allocated_slots
        && left.logically_resident_bindings == right.logically_resident_bindings
        && left.tombstoned_slots == right.tombstoned_slots
        && left.free_list_len == right.free_list_len
        && left.state_accounting_saturated == right.state_accounting_saturated
        && left.occupied_count_matches_scan == right.occupied_count_matches_scan
        && left.quiescence == right.quiescence
        && left.live_holders == right.live_holders
        && left.holder_accounting_saturated == right.holder_accounting_saturated
        && left.holder_phase_counts_match == right.holder_phase_counts_match
}

fn validate_population(
    bounds: CompactAuthorityAccountedRetainedStateBounds,
    population: &CompactAuthorityAccountedRetainedStatePopulation,
    candidate: &CompactAuthorityAccountedRetainedStateCandidatePacket,
) -> Result<(), CompactAuthorityAccountedRetainedStateError> {
    if population.vms > bounds.max_vm_population {
        return Err(CompactAuthorityAccountedRetainedStateError::PopulationShapeMismatch);
    }
    let live_holders = holder_total(population.holders_per_vm)?;
    if live_holders > bounds.max_live_holders_per_vm {
        return Err(CompactAuthorityAccountedRetainedStateError::PopulationShapeMismatch);
    }
    if live_holders > 0 && population.bindings_per_vm == 0 {
        return Err(CompactAuthorityAccountedRetainedStateError::HolderWithoutBinding);
    }
    let phase = &candidate.phases[population.phase.index()];
    if phase.state.route_count != population.routes_per_vm
        || phase.state.logically_resident_bindings != population.bindings_per_vm
    {
        return Err(CompactAuthorityAccountedRetainedStateError::PopulationShapeMismatch);
    }
    Ok(())
}

fn accounted_retained_state_row(
    population_ordinal: u64,
    population: &CompactAuthorityAccountedRetainedStatePopulation,
    candidate: &CompactAuthorityAccountedRetainedStateCandidatePacket,
) -> Result<CompactAuthorityAccountedRetainedStateRow, CompactAuthorityAccountedRetainedStateError>
{
    let evidence = &candidate.phases[population.phase.index()];
    let population_counts = population_counts(population)?;
    let accounted_retained_state_shared_bytes = accounted_retained_state_shared_bytes(
        &evidence.accounted_retained_state.shared,
        population.vms,
    )?;
    let accounted_retained_state_holder_bytes = accounted_retained_state_holder_bytes(
        evidence.accounted_retained_state.layout,
        population.holders_per_vm,
        population.vms,
    )?;
    let accounted_retained_state_bytes = accounted_retained_state_shared_bytes
        .current_accounted_bytes
        .checked_add(accounted_retained_state_holder_bytes.current_accounted_bytes)
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    Ok(CompactAuthorityAccountedRetainedStateRow {
        population_ordinal,
        candidate: candidate.candidate,
        phase: population.phase,
        accounted_retained_state_population: *population,
        population_counts,
        accounted_retained_state_shared_bytes,
        accounted_retained_state_holder_bytes,
        accounted_retained_state_bytes,
        accounted_retained_state_unavailable: evidence.accounted_retained_state.unavailable,
    })
}

fn population_counts(
    population: &CompactAuthorityAccountedRetainedStatePopulation,
) -> Result<CompactAuthorityAccountedRetainedStateCounts, CompactAuthorityAccountedRetainedStateError>
{
    let vms = population.vms;
    let holders = population.holders_per_vm;
    let active = checked_mul(holders.active, vms)?;
    let suspended = checked_mul(holders.suspended, vms)?;
    let exit_records = checked_mul(holders.exit_records, vms)?;
    let statepoints = checked_mul(holders.statepoints, vms)?;
    let exact_generation_references = checked_mul(holders.exact_generation_references, vms)?;
    let live_holders = active
        .checked_add(suspended)
        .and_then(|total| total.checked_add(exit_records))
        .and_then(|total| total.checked_add(statepoints))
        .and_then(|total| total.checked_add(exact_generation_references))
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    Ok(CompactAuthorityAccountedRetainedStateCounts {
        vms,
        routes: checked_mul(population.routes_per_vm, vms)?,
        bindings: checked_mul(population.bindings_per_vm, vms)?,
        active,
        suspended,
        exit_records,
        statepoints,
        exact_generation_references,
        live_holders,
    })
}

fn accounted_retained_state_shared_bytes(
    shared: &CompactSharedMemorySnapshot,
    vms: u64,
) -> Result<
    CompactAuthorityAccountedRetainedStateSharedBytes,
    CompactAuthorityAccountedRetainedStateError,
> {
    Ok(CompactAuthorityAccountedRetainedStateSharedBytes {
        table_payload_bytes: checked_mul(shared.table_payload_bytes, vms)?,
        segment_owner_initialized_bytes: checked_mul(shared.segment_owner_initialized_bytes, vms)?,
        segment_owner_capacity_bytes: checked_mul(shared.segment_owner_capacity_bytes, vms)?,
        slot_initialized_bytes: checked_mul(shared.slot_initialized_bytes, vms)?,
        slot_capacity_bytes: checked_mul(shared.slot_capacity_bytes, vms)?,
        free_slot_initialized_bytes: checked_mul(shared.free_slot_initialized_bytes, vms)?,
        free_slot_capacity_bytes: checked_mul(shared.free_slot_capacity_bytes, vms)?,
        route_initialized_bytes: checked_mul(shared.route_initialized_bytes, vms)?,
        route_capacity_bytes: checked_mul(shared.route_capacity_bytes, vms)?,
        resident_holder_state_bytes: checked_mul(shared.resident_holder_state_bytes, vms)?,
        current_accounted_bytes: checked_mul(shared.current_accounted_bytes, vms)?,
    })
}

fn accounted_retained_state_holder_bytes(
    layout: CompactAuthorityMemoryLayout,
    holders: BindingQuiescence,
    vms: u64,
) -> Result<
    CompactAuthorityAccountedRetainedStateHolderBytes,
    CompactAuthorityAccountedRetainedStateError,
> {
    let stopped = holders
        .suspended
        .checked_add(holders.exit_records)
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    let outer_per_vm = checked_mul(holders.active, layout.active_outer_bytes)?
        .checked_add(checked_mul(
            holders.suspended,
            layout.suspended_outer_bytes,
        )?)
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
        })
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    let heap_cell_per_vm = stopped
        .checked_mul(layout.stopped_unique_heap_cell_payload_bytes)
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    let retained_arc_count = stopped
        .checked_add(holders.statepoints)
        .and_then(|count| count.checked_add(holders.exact_generation_references))
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    let retained_arc_per_vm = retained_arc_count
        .checked_mul(layout.retained_table_arc_handle_bytes)
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    let current_outer_bytes = checked_mul(outer_per_vm, vms)?;
    let current_unique_heap_cell_payload_bytes = checked_mul(heap_cell_per_vm, vms)?;
    let current_retained_table_arc_handle_bytes = checked_mul(retained_arc_per_vm, vms)?;
    let current_accounted_bytes = current_outer_bytes
        .checked_add(current_unique_heap_cell_payload_bytes)
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)?;
    Ok(CompactAuthorityAccountedRetainedStateHolderBytes {
        current_outer_bytes,
        current_unique_heap_cell_payload_bytes,
        current_retained_table_arc_handle_bytes,
        current_accounted_bytes,
    })
}

fn holder_total(
    holders: BindingQuiescence,
) -> Result<u64, CompactAuthorityAccountedRetainedStateError> {
    holders
        .active
        .checked_add(holders.suspended)
        .and_then(|total| total.checked_add(holders.exit_records))
        .and_then(|total| total.checked_add(holders.statepoints))
        .and_then(|total| total.checked_add(holders.exact_generation_references))
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)
}

fn checked_mul(left: u64, right: u64) -> Result<u64, CompactAuthorityAccountedRetainedStateError> {
    left.checked_mul(right)
        .ok_or(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)
}
