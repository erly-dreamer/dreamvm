//! Print the deterministic RA-3 balancing protocol packet.

use dreamvm_sched::balancing_tournament::{
    BalancingCandidate, BalancingScenario, BalancingTournament, BalancingWork,
    DEMAND_GENERATION_BITS, DEMAND_MAX_GENERATION, DEMAND_MAX_SCHEDULERS, DEMAND_PHASE_BITS,
    DEMAND_SOURCE_BITS,
};

fn main() {
    let tournament = BalancingTournament::new();

    println!(
        "ticket_layout state_bits={} phase_bits={} source_bits={} generation_bits={} max_schedulers={} max_generation={} terminal_before_wrap=exhausted",
        u64::BITS,
        DEMAND_PHASE_BITS,
        DEMAND_SOURCE_BITS,
        DEMAND_GENERATION_BITS,
        DEMAND_MAX_SCHEDULERS,
        DEMAND_MAX_GENERATION,
    );

    for candidate in BalancingCandidate::ALL {
        let memory = tournament.memory(candidate);
        println!(
            "memory candidate={} schedulers={} local_inline_bytes={} table_handle_bytes={} cursor_bytes={} shared_cell_bytes_per_scheduler={} peer_buffer_bytes={} total_bytes_per_scheduler={} per_process_bytes={}",
            candidate.name(),
            memory.scheduler_count,
            memory.local_inline_bytes,
            memory.table_handle_bytes,
            memory.cursor_bytes,
            memory.shared_cell_bytes_per_scheduler,
            memory.peer_buffer_bytes,
            memory.total_bytes_per_scheduler,
            memory.per_process_bytes,
        );
    }

    for candidate in BalancingCandidate::ALL {
        let mut total = BalancingWork::default();
        for scenario in BalancingScenario::ALL {
            total.merge_from(tournament.run(candidate, scenario).work);
        }
        println!(
            "aggregate candidate={} demand_publications={} demand_coalesces={} demand_completions={} demand_cancellations={} owner_polls={} shared_locks={} shared_atomics={} queue_touches={} control_handoffs={} record_handoffs={} handoffs={} whole_record_movements={} notifications={} stale_grants={} rejected_eligibility={} useful_migrations={} harmful_migrations={} conserves={}",
            candidate.name(),
            total.demand_publications,
            total.demand_coalesces,
            total.demand_completions,
            total.demand_cancellations,
            total.owner_polls,
            total.shared_locks,
            total.shared_atomics,
            total.queue_touches,
            total.control_handoffs,
            total.record_handoffs,
            total.handoffs(),
            total.whole_record_movements,
            total.notifications,
            total.stale_grants,
            total.rejected_eligibility,
            total.useful_migrations,
            total.harmful_migrations,
            total.conserves(),
        );
    }

    for scenario in BalancingScenario::ALL {
        for candidate in BalancingCandidate::ALL {
            let packet = tournament.run(candidate, scenario);
            let work = packet.work;
            println!(
                "scenario={} candidate={} logical_units={} completed_units={} records={} final_records={} independent_homes={} demand_publications={} demand_coalesces={} demand_completions={} demand_cancellations={} owner_polls={} shared_locks={} shared_atomics={} queue_touches={} control_handoffs={} record_handoffs={} handoffs={} whole_record_movements={} notifications={} stale_grants={} rejected_eligibility={} useful_migrations={} harmful_migrations={} conserves={}",
                scenario.name(),
                candidate.name(),
                packet.logical_units,
                packet.completed_units,
                packet.initial_records,
                packet.final_records,
                packet.independent_homes,
                work.demand_publications,
                work.demand_coalesces,
                work.demand_completions,
                work.demand_cancellations,
                work.owner_polls,
                work.shared_locks,
                work.shared_atomics,
                work.queue_touches,
                work.control_handoffs,
                work.record_handoffs,
                work.handoffs(),
                work.whole_record_movements,
                work.notifications,
                work.stale_grants,
                work.rejected_eligibility,
                work.useful_migrations,
                work.harmful_migrations,
                packet.conserves(),
            );
        }
    }
}
