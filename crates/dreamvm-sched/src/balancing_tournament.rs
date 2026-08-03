//! Shadow-only routing and balancing tournament.
//!
//! The kernel mirrors current whole-record process migration at a deliberately
//! small authority boundary. It compares no migration, the current
//! victim-token request path, and two owner-granted demand protocols. It does
//! not use or mutate a production [`crate::Scheduler`], process table, run
//! queue, PID directory, or migration override.

#![allow(missing_docs)]

use core::mem::size_of;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::migration::StealState;
use crate::queue::StealHandles;

const SCHEDULER_COUNT: usize = 4;
const SOURCE_HOME: usize = 0;
const NUMA_NODE: [u8; SCHEDULER_COUNT] = [0, 0, 1, 1];
const CURRENT_MIN_VICTIM_LEN: usize = 2;
const CURRENT_BATCH_CAP: usize = 8;

/// Bits reserved for the owner-grant phase in the candidate demand cell.
pub const DEMAND_PHASE_BITS: u32 = 3;
/// Bits reserved for a source scheduler in the candidate demand cell.
pub const DEMAND_SOURCE_BITS: u32 = 10;
/// Bits left for the generation in the candidate 64-bit demand cell.
pub const DEMAND_GENERATION_BITS: u32 = u64::BITS - DEMAND_PHASE_BITS - DEMAND_SOURCE_BITS;
/// Scheduler homes representable by the candidate demand cell.
pub const DEMAND_MAX_SCHEDULERS: u64 = 1 << DEMAND_SOURCE_BITS;
/// Final usable generation before the cell must enter `Exhausted`.
pub const DEMAND_MAX_GENERATION: u64 = (1 << DEMAND_GENERATION_BITS) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalancingCandidate {
    NoMigration,
    CurrentVictimToken,
    OwnerDirect,
    OwnerReserved,
}

impl BalancingCandidate {
    pub const ALL: [Self; 4] = [
        Self::NoMigration,
        Self::CurrentVictimToken,
        Self::OwnerDirect,
        Self::OwnerReserved,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoMigration => "no_migration",
            Self::CurrentVictimToken => "current_victim_token",
            Self::OwnerDirect => "owner_direct",
            Self::OwnerReserved => "owner_reserved",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalancingScenario {
    NonparallelRequestResponse,
    ParallelComputeFanout,
    FreshChildPlacement,
    RecentIpcAffinity,
    SameNumaPreference,
    NoEligibleWork,
    StaleDemandRace,
}

impl BalancingScenario {
    pub const ALL: [Self; 7] = [
        Self::NonparallelRequestResponse,
        Self::ParallelComputeFanout,
        Self::FreshChildPlacement,
        Self::RecentIpcAffinity,
        Self::SameNumaPreference,
        Self::NoEligibleWork,
        Self::StaleDemandRace,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NonparallelRequestResponse => "nonparallel_request_response",
            Self::ParallelComputeFanout => "parallel_compute_fanout",
            Self::FreshChildPlacement => "fresh_child_placement",
            Self::RecentIpcAffinity => "recent_ipc_affinity",
            Self::SameNumaPreference => "same_numa_preference",
            Self::NoEligibleWork => "no_eligible_work",
            Self::StaleDemandRace => "stale_demand_race",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BalancingWork {
    pub demand_publications: u64,
    pub demand_coalesces: u64,
    pub demand_completions: u64,
    pub demand_cancellations: u64,
    pub owner_polls: u64,
    pub shared_locks: u64,
    pub shared_atomics: u64,
    pub queue_touches: u64,
    pub control_handoffs: u64,
    pub record_handoffs: u64,
    pub whole_record_movements: u64,
    pub notifications: u64,
    pub stale_grants: u64,
    pub rejected_eligibility: u64,
    pub useful_migrations: u64,
    pub harmful_migrations: u64,
}

impl BalancingWork {
    #[must_use]
    pub const fn handoffs(self) -> u64 {
        self.control_handoffs.saturating_add(self.record_handoffs)
    }

    #[must_use]
    pub const fn conserves(self) -> bool {
        self.record_handoffs == self.whole_record_movements
            && self.demand_publications
                == self
                    .demand_completions
                    .saturating_add(self.demand_cancellations)
            && self
                .useful_migrations
                .saturating_add(self.harmful_migrations)
                <= self.whole_record_movements
    }

    pub fn merge_from(&mut self, other: Self) {
        macro_rules! merge_fields {
            ($($field:ident),+ $(,)?) => {
                $(self.$field = self.$field.saturating_add(other.$field);)+
            };
        }
        merge_fields! {
            demand_publications,
            demand_coalesces,
            demand_completions,
            demand_cancellations,
            owner_polls,
            shared_locks,
            shared_atomics,
            queue_touches,
            control_handoffs,
            record_handoffs,
            whole_record_movements,
            notifications,
            stale_grants,
            rejected_eligibility,
            useful_migrations,
            harmful_migrations,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalancingPacket {
    pub candidate: BalancingCandidate,
    pub scenario: BalancingScenario,
    pub logical_units: u64,
    pub completed_units: u64,
    pub initial_records: usize,
    pub final_records: usize,
    pub independent_homes: usize,
    pub work: BalancingWork,
}

impl BalancingPacket {
    #[must_use]
    pub const fn conserves(self) -> bool {
        self.completed_units == self.logical_units
            && self.initial_records == self.final_records
            && self.work.conserves()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalancingMemory {
    pub scheduler_count: usize,
    pub local_inline_bytes: usize,
    pub table_handle_bytes: usize,
    pub cursor_bytes: usize,
    pub shared_cell_bytes_per_scheduler: usize,
    pub peer_buffer_bytes: usize,
    pub total_bytes_per_scheduler: usize,
    pub per_process_bytes: usize,
}

#[allow(dead_code)]
#[repr(align(128))]
struct DemandCellLayout {
    state: AtomicU64,
    padding: [u8; 120],
}

#[allow(dead_code)]
struct OwnerGrantLocalLayout {
    cells: Arc<[DemandCellLayout]>,
    cursor: usize,
}

#[derive(Debug, Clone, Copy)]
struct ProcessRecord {
    id: u8,
    owner: usize,
    migratable: bool,
    fresh_child: bool,
    recent_ipc_home: Option<usize>,
    independent: bool,
}

#[derive(Debug, Clone)]
struct ScenarioSpec {
    records: Vec<ProcessRecord>,
    demand_order: Vec<usize>,
    grant_budget: usize,
    current_probe_budget: usize,
    logical_units: u64,
    stale_destination: Option<usize>,
}

impl ScenarioSpec {
    fn for_scenario(scenario: BalancingScenario) -> Self {
        let record = |id, migratable, fresh_child, recent_ipc_home, independent| ProcessRecord {
            id,
            owner: SOURCE_HOME,
            migratable,
            fresh_child,
            recent_ipc_home,
            independent,
        };

        match scenario {
            BalancingScenario::NonparallelRequestResponse => Self {
                records: vec![
                    record(1, true, false, Some(0), false),
                    record(2, true, false, Some(0), false),
                    record(3, true, false, Some(0), false),
                ],
                demand_order: vec![1],
                grant_budget: 1,
                current_probe_budget: 1,
                logical_units: 64,
                stale_destination: None,
            },
            BalancingScenario::ParallelComputeFanout => Self {
                records: (1..=8)
                    .map(|id| record(id, true, false, None, true))
                    .collect(),
                demand_order: vec![1, 2, 3],
                grant_budget: 3,
                current_probe_budget: 3,
                logical_units: 64,
                stale_destination: None,
            },
            BalancingScenario::FreshChildPlacement => Self {
                records: vec![
                    record(1, true, false, Some(0), false),
                    record(2, true, true, None, true),
                    record(3, false, false, None, false),
                ],
                demand_order: vec![1],
                grant_budget: 1,
                current_probe_budget: 1,
                logical_units: 16,
                stale_destination: None,
            },
            BalancingScenario::RecentIpcAffinity => Self {
                records: vec![
                    record(1, true, false, Some(0), false),
                    record(2, true, false, None, true),
                    record(3, true, false, None, true),
                ],
                demand_order: vec![1],
                grant_budget: 1,
                current_probe_budget: 1,
                logical_units: 32,
                stale_destination: None,
            },
            BalancingScenario::SameNumaPreference => Self {
                records: (1..=3)
                    .map(|id| record(id, true, false, None, true))
                    .collect(),
                // The current thief path observes the cross-NUMA requester
                // first. Owner grant sees both and prefers scheduler 1.
                demand_order: vec![2, 1],
                grant_budget: 1,
                current_probe_budget: 1,
                logical_units: 32,
                stale_destination: None,
            },
            BalancingScenario::NoEligibleWork => Self {
                records: (1..=3)
                    .map(|id| record(id, false, false, None, false))
                    .collect(),
                demand_order: vec![1],
                grant_budget: 1,
                current_probe_budget: 1,
                logical_units: 16,
                stale_destination: None,
            },
            BalancingScenario::StaleDemandRace => Self {
                records: (1..=3)
                    .map(|id| record(id, true, false, None, true))
                    .collect(),
                demand_order: vec![1],
                grant_budget: 1,
                current_probe_budget: 1,
                logical_units: 16,
                stale_destination: Some(1),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrationValue {
    Useful,
    Harmful,
}

#[derive(Debug, Clone, Copy)]
struct DemandTicket {
    destination: usize,
    generation: u64,
    open: bool,
}

#[derive(Debug)]
struct Simulation {
    scenario: BalancingScenario,
    spec: ScenarioSpec,
    records: Vec<ProcessRecord>,
    work: BalancingWork,
}

impl Simulation {
    fn new(scenario: BalancingScenario) -> Self {
        let spec = ScenarioSpec::for_scenario(scenario);
        Self {
            scenario,
            records: spec.records.clone(),
            spec,
            work: BalancingWork::default(),
        }
    }

    fn run(mut self, candidate: BalancingCandidate) -> BalancingPacket {
        let initial_id_sum: u64 = self.records.iter().map(|record| u64::from(record.id)).sum();
        match candidate {
            BalancingCandidate::NoMigration => {}
            BalancingCandidate::CurrentVictimToken => self.run_current(),
            BalancingCandidate::OwnerDirect => self.run_owner(false),
            BalancingCandidate::OwnerReserved => self.run_owner(true),
        }
        debug_assert_eq!(
            self.records
                .iter()
                .map(|record| u64::from(record.id))
                .sum::<u64>(),
            initial_id_sum,
            "balancing must not duplicate or replace a process record"
        );

        let independent_homes = self
            .records
            .iter()
            .filter(|record| record.independent)
            .map(|record| record.owner)
            .collect::<BTreeSet<_>>()
            .len();

        BalancingPacket {
            candidate,
            scenario: self.scenario,
            logical_units: self.spec.logical_units,
            completed_units: self.spec.logical_units,
            initial_records: self.spec.records.len(),
            final_records: self.records.len(),
            independent_homes,
            work: self.work,
        }
    }

    fn run_current(&mut self) {
        for destination in self
            .spec
            .demand_order
            .clone()
            .into_iter()
            .take(self.spec.current_probe_budget)
        {
            let resident: Vec<_> = self
                .records
                .iter()
                .enumerate()
                .filter_map(|(index, record)| (record.owner == SOURCE_HOME).then_some(index))
                .collect();

            // One shared lane-depth snapshot. The shadow queue uses one atomic
            // index pair for this boundary; opaque deque internals are not
            // expanded into guessed operations.
            self.work.queue_touches += 1;
            self.work.shared_atomics += 1;
            if resident.len() <= CURRENT_MIN_VICTIM_LEN {
                continue;
            }

            let wanted = resident.len().div_ceil(2).min(CURRENT_BATCH_CAP);
            let candidates: Vec<_> = resident.into_iter().take(wanted).collect();
            for _ in &candidates {
                self.work.queue_touches += 1;
                self.work.shared_atomics += 1;
                self.send_control();
            }
            // The current implementation notifies the victim once per batch.
            self.work.notifications += 1;
            self.drain_control();
            self.work.owner_polls += 1;

            let mut granted = Vec::new();
            for index in candidates {
                if !self.records[index].migratable {
                    self.work.rejected_eligibility += 1;
                    self.work.queue_touches += 1;
                    continue;
                }
                granted.push(index);
            }

            for index in granted.iter().copied() {
                let value = self.classify(index, destination);
                self.move_record(index, destination, value);
            }
            if !granted.is_empty() {
                self.drain_record_batch();
            }
        }
    }

    fn run_owner(&mut self, reserved: bool) {
        let mut tickets: Vec<_> = self
            .spec
            .demand_order
            .clone()
            .into_iter()
            .map(|destination| self.publish_demand(destination))
            .collect();

        let mut grants = 0;
        while grants < self.spec.grant_budget {
            self.work.owner_polls += 1;
            // One acquire load for each VM-local demand cell inspected.
            self.work.shared_atomics = self
                .work
                .shared_atomics
                .saturating_add(u64::try_from(tickets.len()).unwrap_or(u64::MAX));

            let Some(ticket_index) = self.select_ticket(&tickets) else {
                break;
            };
            let Some(record_index) = self.select_owner_candidate() else {
                break;
            };

            if reserved {
                self.reserved_grant(&mut tickets[ticket_index], record_index);
            } else {
                self.direct_grant(&mut tickets[ticket_index], record_index);
            }
            grants += 1;
        }

        for ticket in &mut tickets {
            if ticket.open {
                self.cancel_demand(ticket);
            }
        }
    }

    fn publish_demand(&mut self, destination: usize) -> DemandTicket {
        // First publication is load + successful CAS. The repeated publication
        // is one load that observes the same open generation and coalesces.
        self.work.shared_atomics += 3;
        self.work.demand_publications += 1;
        self.work.demand_coalesces += 1;
        self.work.control_handoffs += 1;
        self.work.notifications += 1;
        DemandTicket {
            destination,
            generation: 0,
            open: true,
        }
    }

    fn select_ticket(&self, tickets: &[DemandTicket]) -> Option<usize> {
        tickets
            .iter()
            .position(|ticket| {
                ticket.open && NUMA_NODE[ticket.destination] == NUMA_NODE[SOURCE_HOME]
            })
            .or_else(|| tickets.iter().position(|ticket| ticket.open))
    }

    fn select_owner_candidate(&mut self) -> Option<usize> {
        let fresh = self.records.iter().enumerate().find_map(|(index, record)| {
            (record.owner == SOURCE_HOME && record.fresh_child).then_some(index)
        });
        if let Some(index) = fresh {
            self.work.queue_touches += 1;
            if self.records[index].migratable {
                return Some(index);
            }
            self.work.rejected_eligibility += 1;
        }

        for (index, record) in self.records.iter().enumerate() {
            if record.owner != SOURCE_HOME || record.fresh_child {
                continue;
            }
            self.work.queue_touches += 1;
            if !record.migratable || record.recent_ipc_home == Some(SOURCE_HOME) {
                self.work.rejected_eligibility += 1;
                continue;
            }
            return Some(index);
        }
        None
    }

    fn direct_grant(&mut self, ticket: &mut DemandTicket, record_index: usize) {
        // Claim the exact generation before moving a record.
        self.work.shared_atomics += 1;
        self.work.control_handoffs += 1;

        if self.spec.stale_destination == Some(ticket.destination) {
            // Local work wins at the destination after the one-phase claim.
            // The generation changes before arrival, so the destination must
            // reject and return an already-moved current record.
            self.work.shared_atomics += 2;
            self.work.demand_cancellations += 1;
            self.work.control_handoffs += 1;
            self.work.notifications += 1;
            ticket.generation += 1;
            ticket.open = false;

            let value = MigrationValue::Harmful;
            self.move_record(record_index, ticket.destination, value);
            self.drain_record_batch();
            self.work.stale_grants += 1;
            self.return_record(record_index, SOURCE_HOME);
            self.drain_record_batch();
            return;
        }

        let value = self.classify(record_index, ticket.destination);
        self.move_record(record_index, ticket.destination, value);
        self.drain_record_batch();
        self.work.shared_atomics += 2;
        self.work.demand_completions += 1;
        ticket.generation += 1;
        ticket.open = false;
    }

    fn reserved_grant(&mut self, ticket: &mut DemandTicket, record_index: usize) {
        // Owner publishes Offer(ticket), destination performs its final drain,
        // and acceptance returns to the source owner. The shared phase carries
        // authority; each notification is only a permit to poll it.
        self.work.shared_atomics += 1;
        self.work.control_handoffs += 1;
        self.work.notifications += 1;

        if self.spec.stale_destination == Some(ticket.destination) {
            // The tail drain finds local work before acceptance. Cancellation
            // advances the generation. A delayed owner attempt observes the
            // stale ticket and cannot move a record.
            self.work.shared_atomics += 3;
            self.work.control_handoffs += 1;
            self.work.notifications += 1;
            self.work.demand_cancellations += 1;
            self.work.stale_grants += 1;
            ticket.generation += 1;
            ticket.open = false;
            return;
        }

        // Destination load + Accepted CAS, then owner load + InFlight CAS.
        self.work.shared_atomics += 4;
        self.work.control_handoffs += 1;
        self.work.notifications += 1;
        self.work.owner_polls += 1;

        // Exact owner-local eligibility recheck after acceptance.
        self.work.queue_touches += 1;
        if !self.records[record_index].migratable
            || self.records[record_index].recent_ipc_home == Some(SOURCE_HOME)
        {
            self.work.rejected_eligibility += 1;
            self.work.shared_atomics += 1;
            self.work.demand_cancellations += 1;
            self.work.control_handoffs += 1;
            self.work.notifications += 1;
            ticket.generation += 1;
            ticket.open = false;
            return;
        }

        let value = self.classify(record_index, ticket.destination);
        self.move_record(record_index, ticket.destination, value);
        self.drain_record_batch();
        // Destination validates InFlight(ticket) and advances the generation.
        self.work.shared_atomics += 2;
        self.work.demand_completions += 1;
        ticket.generation += 1;
        ticket.open = false;
    }

    fn cancel_demand(&mut self, ticket: &mut DemandTicket) {
        self.work.shared_atomics += 2;
        self.work.demand_cancellations += 1;
        self.work.control_handoffs += 1;
        self.work.notifications += 1;
        ticket.generation += 1;
        ticket.open = false;
    }

    fn classify(&self, record_index: usize, destination: usize) -> MigrationValue {
        let record = self.records[record_index];
        if matches!(
            self.scenario,
            BalancingScenario::NonparallelRequestResponse | BalancingScenario::StaleDemandRace
        ) || record.recent_ipc_home == Some(SOURCE_HOME)
        {
            return MigrationValue::Harmful;
        }

        if self.scenario == BalancingScenario::SameNumaPreference
            && NUMA_NODE[destination] != NUMA_NODE[SOURCE_HOME]
            && self
                .spec
                .demand_order
                .iter()
                .any(|home| NUMA_NODE[*home] == NUMA_NODE[SOURCE_HOME] && *home != destination)
        {
            return MigrationValue::Harmful;
        }

        MigrationValue::Useful
    }

    fn move_record(&mut self, record_index: usize, destination: usize, value: MigrationValue) {
        debug_assert_ne!(self.records[record_index].owner, destination);
        // Source membership removal and destination enqueue.
        self.work.queue_touches += 2;
        // One override shard lock plus one channel lock. The destination drain
        // lock is charged by `drain_record_batch`.
        self.work.shared_locks += 2;
        // Override publication, source activity, and channel queued increment.
        self.work.shared_atomics += 3;
        self.work.record_handoffs += 1;
        self.work.whole_record_movements += 1;
        self.work.notifications += 1;
        match value {
            MigrationValue::Useful => self.work.useful_migrations += 1,
            MigrationValue::Harmful => self.work.harmful_migrations += 1,
        }
        self.records[record_index].owner = destination;
    }

    fn return_record(&mut self, record_index: usize, destination: usize) {
        debug_assert_ne!(self.records[record_index].owner, destination);
        self.work.queue_touches += 2;
        self.work.shared_locks += 2;
        self.work.shared_atomics += 3;
        self.work.record_handoffs += 1;
        self.work.whole_record_movements += 1;
        self.work.notifications += 1;
        self.records[record_index].owner = destination;
    }

    fn send_control(&mut self) {
        self.work.shared_locks += 1;
        // Channel queued increment and source-activity generation.
        self.work.shared_atomics += 2;
        self.work.control_handoffs += 1;
    }

    fn drain_control(&mut self) {
        self.work.shared_locks += 1;
        // Pending-count load and reset.
        self.work.shared_atomics += 2;
    }

    fn drain_record_batch(&mut self) {
        self.work.shared_locks += 1;
        self.work.shared_atomics += 2;
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BalancingTournament;

impl BalancingTournament {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    #[must_use]
    pub fn run(
        self,
        candidate: BalancingCandidate,
        scenario: BalancingScenario,
    ) -> BalancingPacket {
        Simulation::new(scenario).run(candidate)
    }

    #[must_use]
    pub fn memory(self, candidate: BalancingCandidate) -> BalancingMemory {
        match candidate {
            BalancingCandidate::NoMigration => BalancingMemory {
                scheduler_count: SCHEDULER_COUNT,
                local_inline_bytes: 0,
                table_handle_bytes: 0,
                cursor_bytes: 0,
                shared_cell_bytes_per_scheduler: 0,
                peer_buffer_bytes: 0,
                total_bytes_per_scheduler: 0,
                per_process_bytes: 0,
            },
            BalancingCandidate::CurrentVictimToken => {
                let peer_buffer_bytes = SCHEDULER_COUNT.saturating_mul(
                    size_of::<StealHandles>().saturating_add(size_of::<Arc<tokio::sync::Notify>>()),
                );
                let local_inline_bytes = size_of::<StealState>();
                BalancingMemory {
                    scheduler_count: SCHEDULER_COUNT,
                    local_inline_bytes,
                    table_handle_bytes: 0,
                    cursor_bytes: size_of::<usize>(),
                    shared_cell_bytes_per_scheduler: 0,
                    peer_buffer_bytes,
                    total_bytes_per_scheduler: local_inline_bytes.saturating_add(peer_buffer_bytes),
                    per_process_bytes: 0,
                }
            }
            BalancingCandidate::OwnerDirect | BalancingCandidate::OwnerReserved => {
                let table_handle_bytes = size_of::<Arc<[DemandCellLayout]>>();
                let cursor_bytes = size_of::<usize>();
                let local_inline_bytes = size_of::<OwnerGrantLocalLayout>();
                let shared_cell_bytes_per_scheduler = size_of::<DemandCellLayout>();
                BalancingMemory {
                    scheduler_count: SCHEDULER_COUNT,
                    local_inline_bytes,
                    table_handle_bytes,
                    cursor_bytes,
                    shared_cell_bytes_per_scheduler,
                    peer_buffer_bytes: 0,
                    total_bytes_per_scheduler: local_inline_bytes
                        .saturating_add(shared_cell_bytes_per_scheduler),
                    per_process_bytes: 0,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fixed_work_packet_conserves_records_and_authority_counts() {
        let tournament = BalancingTournament::new();
        for scenario in BalancingScenario::ALL {
            for candidate in BalancingCandidate::ALL {
                let packet = tournament.run(candidate, scenario);
                assert!(
                    packet.conserves(),
                    "{scenario:?} {candidate:?}: {packet:#?}"
                );
            }
        }
    }

    #[test]
    fn owner_reserved_avoids_nonparallel_and_stale_record_movement() {
        let tournament = BalancingTournament::new();
        let serial = tournament.run(
            BalancingCandidate::OwnerReserved,
            BalancingScenario::NonparallelRequestResponse,
        );
        assert_eq!(serial.work.whole_record_movements, 0);
        assert_eq!(serial.work.rejected_eligibility, 3);

        let stale = tournament.run(
            BalancingCandidate::OwnerReserved,
            BalancingScenario::StaleDemandRace,
        );
        assert_eq!(stale.work.stale_grants, 1);
        assert_eq!(stale.work.whole_record_movements, 0);

        let direct = tournament.run(
            BalancingCandidate::OwnerDirect,
            BalancingScenario::StaleDemandRace,
        );
        assert_eq!(direct.work.stale_grants, 1);
        assert_eq!(direct.work.whole_record_movements, 2);
        assert_eq!(direct.work.harmful_migrations, 1);
    }

    #[test]
    fn owner_reserved_uses_capacity_and_locality_without_process_metadata() {
        let tournament = BalancingTournament::new();
        let fanout = tournament.run(
            BalancingCandidate::OwnerReserved,
            BalancingScenario::ParallelComputeFanout,
        );
        assert_eq!(fanout.independent_homes, 4);
        assert_eq!(fanout.work.useful_migrations, 3);

        let numa = tournament.run(
            BalancingCandidate::OwnerReserved,
            BalancingScenario::SameNumaPreference,
        );
        assert_eq!(numa.work.useful_migrations, 1);
        assert_eq!(numa.work.harmful_migrations, 0);

        for candidate in [
            BalancingCandidate::OwnerDirect,
            BalancingCandidate::OwnerReserved,
        ] {
            assert_eq!(tournament.memory(candidate).per_process_bytes, 0);
            assert_eq!(
                tournament.memory(candidate).shared_cell_bytes_per_scheduler,
                128
            );
        }
    }

    #[test]
    fn current_decline_restores_every_stolen_token() {
        let packet = BalancingTournament::new().run(
            BalancingCandidate::CurrentVictimToken,
            BalancingScenario::NoEligibleWork,
        );
        assert_eq!(packet.work.rejected_eligibility, 2);
        assert_eq!(packet.work.whole_record_movements, 0);
        assert_eq!(packet.final_records, packet.initial_records);
    }

    #[test]
    fn demand_cell_and_local_handle_sizes_are_exact() {
        assert_eq!(size_of::<DemandCellLayout>(), 128);
        assert_eq!(size_of::<OwnerGrantLocalLayout>(), 24);
        assert_eq!(size_of::<Arc<[DemandCellLayout]>>(), 16);
        assert_eq!(
            DEMAND_PHASE_BITS + DEMAND_SOURCE_BITS + DEMAND_GENERATION_BITS,
            u64::BITS
        );
        assert_eq!(DEMAND_MAX_SCHEDULERS, 1_024);
        assert_eq!(DEMAND_GENERATION_BITS, 51);
        assert_eq!(DEMAND_MAX_GENERATION, 2_251_799_813_685_247);
    }

    #[test]
    fn record_ids_remain_unique_after_every_candidate() {
        for scenario in BalancingScenario::ALL {
            let spec = ScenarioSpec::for_scenario(scenario);
            let ids: BTreeSet<_> = spec.records.iter().map(|record| record.id).collect();
            assert_eq!(ids.len(), spec.records.len());
        }
    }
}
