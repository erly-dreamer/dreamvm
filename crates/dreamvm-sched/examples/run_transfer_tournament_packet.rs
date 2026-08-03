//! Print the deterministic RA-3/RA-4 run-transfer lease packet.

use dreamvm_sched::run_transfer_tournament::{
    RunTransferTournament, TransferCandidate, TransferScenario, TransferWork,
};

fn main() {
    let tournament = RunTransferTournament::new();
    let sizes = tournament.sizes();
    println!(
        "sizes process={} task={} resident_body={} resident_body_alignment={} box_pointer={} resident_identity={} grant_capability={} transfer_capability={} ingress_frontier={} run_lease={} activation_quiescence={} current_by_value_envelope={} boxed_pointer_envelope={} persistent_per_process_bridge_bytes={}",
        sizes.process,
        sizes.task,
        sizes.resident_body,
        sizes.resident_body_alignment,
        sizes.box_pointer,
        sizes.resident_identity,
        sizes.grant_capability,
        sizes.transfer_capability,
        sizes.ingress_frontier,
        sizes.run_lease,
        sizes.activation_quiescence,
        sizes.current_by_value_envelope,
        sizes.boxed_pointer_envelope,
        sizes.persistent_per_process_bridge_bytes,
    );

    for candidate in TransferCandidate::ALL {
        let mut aggregate = TransferWork::default();
        for scenario in TransferScenario::ALL {
            aggregate.merge_from(tournament.run(candidate, scenario).work);
        }
        print_work("aggregate", candidate.name(), "all", aggregate);
    }

    for scenario in TransferScenario::ALL {
        for candidate in TransferCandidate::ALL {
            let packet = tournament.run(candidate, scenario);
            print_work("scenario", candidate.name(), scenario.name(), packet.work);
            println!(
                "result scenario={} candidate={} outcome={:?} logical_units={} completed_units={} initial_residents={} final_resident_owners={} resident_drops={} duplicate_drops={} final_grant_phase={:?} final_resident_phase={:?} final_location={:?} ingress_published={} ingress_observed={} ingress_owner_epoch={} ingress_reconciled_before_runnable={} conserves={}",
                scenario.name(),
                candidate.name(),
                packet.outcome,
                packet.logical_units,
                packet.completed_units,
                packet.initial_residents,
                packet.final_resident_owners,
                packet.resident_drops,
                packet.duplicate_drops,
                packet.final_state.grant_phase,
                packet.final_state.resident_phase,
                packet.final_state.location,
                packet.final_ingress.published,
                packet.final_ingress.observed,
                packet.final_ingress.owner_epoch,
                packet.ingress_reconciled_before_runnable,
                packet.conserves(),
            );
            for (index, state) in packet.trace.iter().enumerate() {
                println!(
                    "trace scenario={} candidate={} index={} grant_phase={:?} resident_phase={:?} location={:?} reachable={}",
                    scenario.name(),
                    candidate.name(),
                    index,
                    state.grant_phase,
                    state.resident_phase,
                    state.location,
                    state.is_reachable(),
                );
            }
        }
    }
}

fn print_work(kind: &str, candidate: &str, scenario: &str, work: TransferWork) {
    println!(
        "work kind={} candidate={} scenario={} local_run_turns={} run_lease_acquires={} run_lease_releases={} transfer_lease_acquires={} transfer_lease_releases={} quiescence_checks={} identity_checks={} generation_checks={} resident_lookups={} shared_atomics={} shared_locks={} recovery_coordinator_locks={} queue_operations={} control_handoffs={} ownership_handoffs={} pointer_handoffs={} pointer_dereferences={} resident_pointer_moves={} declared_resident_extent_bytes_moved={} notifications={} empty_in_flight_drains={} ingress_entries_classified={} ingress_drains={} route_reconciliations={} runnable_publications={} first_destination_body_touches={} first_destination_queue_touches={} first_destination_heap_touches={} rejected_grants={} expired_grants={} quiescence_rejections={} pre_send_refusals={} unwind_recoveries={} channel_payload_drops={} rollbacks={} recovery_rehomes={} terminal_cleanups={}",
        kind,
        candidate,
        scenario,
        work.local_run_turns,
        work.run_lease_acquires,
        work.run_lease_releases,
        work.transfer_lease_acquires,
        work.transfer_lease_releases,
        work.quiescence_checks,
        work.identity_checks,
        work.generation_checks,
        work.resident_lookups,
        work.shared_atomics,
        work.shared_locks,
        work.recovery_coordinator_locks,
        work.queue_operations,
        work.control_handoffs,
        work.ownership_handoffs,
        work.pointer_handoffs,
        work.pointer_dereferences,
        work.resident_pointer_moves,
        work.declared_resident_extent_bytes_moved,
        work.notifications,
        work.empty_in_flight_drains,
        work.ingress_entries_classified,
        work.ingress_drains,
        work.route_reconciliations,
        work.runnable_publications,
        work.first_destination_body_touches,
        work.first_destination_queue_touches,
        work.first_destination_heap_touches,
        work.rejected_grants,
        work.expired_grants,
        work.quiescence_rejections,
        work.pre_send_refusals,
        work.unwind_recoveries,
        work.channel_payload_drops,
        work.rollbacks,
        work.recovery_rehomes,
        work.terminal_cleanups,
    );
}
