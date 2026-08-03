//! Print the deterministic RA-4 PID-directory and resident-layout packet.

use dreamvm_sched::pid_layout_tournament::{
    AuthorityWork, DENSE_POPULATIONS, LayoutCandidate, LayoutWorkload, MAX_PID_ID,
    MEMORY_BUDGET_BYTES, PidLayoutTournament, SEGMENT_SLOTS,
};

fn main() {
    let tournament = PidLayoutTournament::new();
    let sizes = tournament.sizes();
    println!(
        "domain pid_id_bits=28 max_pid_id={} segment_slots={} memory_budget_bytes={}",
        MAX_PID_ID, SEGMENT_SLOTS, MEMORY_BUDGET_BYTES
    );
    println!(
        "sizes process={} task={} resident_body={} inbox_producer={} current_lifecycle_entry={} current_task_entry={} current_directory_entry={} current_table_handles={} segmented_table={} segment_table_entry={} directory_slot={} directory_segment={} arrival_cell={} boxed_resident_entry={} stable_leased_cell={} stable_cell_cache_entry={} split_hot_slot={} split_hot_segment={} split_resident_index={}",
        sizes.process,
        sizes.task,
        sizes.resident_body,
        sizes.inbox_producer,
        sizes.current_lifecycle_entry,
        sizes.current_task_entry,
        sizes.current_directory_entry,
        sizes.current_table_handles,
        sizes.segmented_table,
        sizes.segment_table_entry,
        sizes.directory_slot,
        sizes.directory_segment,
        sizes.arrival_cell,
        sizes.boxed_resident_entry,
        sizes.stable_leased_cell,
        sizes.stable_cell_cache_entry,
        sizes.split_hot_slot,
        sizes.split_hot_segment,
        sizes.split_resident_index,
    );
    for (name, align) in tournament.alignments() {
        println!("alignment layout={name} bytes={align}");
    }

    for candidate in LayoutCandidate::ALL {
        for active in DENSE_POPULATIONS {
            print_memory(tournament.dense_memory(candidate, active), "dense");
        }
        print_memory(
            tournament.sparse_high_id_memory(candidate),
            "sparse_high_id",
        );
    }

    for candidate in LayoutCandidate::ALL {
        let mut total = AuthorityWork::default();
        for workload in LayoutWorkload::ALL {
            total.merge_from(tournament.run(candidate, workload).work);
        }
        print_work("aggregate", candidate.name(), "all", total);
    }

    for workload in LayoutWorkload::ALL {
        for candidate in LayoutCandidate::ALL {
            let packet = tournament.run(candidate, workload);
            print_work("scenario", candidate.name(), workload.name(), packet.work);
            println!(
                "result workload={} candidate={} logical_units={} completed_units={} admitted_attempts={} rejected_attempts={} final_state={:?} conserves={}",
                workload.name(),
                candidate.name(),
                packet.logical_units,
                packet.completed_units,
                packet.admitted_attempts,
                packet.rejected_attempts,
                packet.final_state,
                packet.conserves(),
            );
        }
    }
}

fn print_memory(packet: dreamvm_sched::pid_layout_tournament::MemoryPacket, shape: &str) {
    println!(
        "memory shape={} candidate={} active={} highest_pid_id={} allocated_segments={} segment_slots={} segment_slack_slots={} table_inline_bytes={} segment_index_bytes={} segment_bytes={} arrival_cell_bytes={} resident_index_bytes={} resident_body_bytes={} known_total_bytes={} known_bytes_per_active_ceil={} declared_object_allocations={} allocator_metadata_excluded={} arc_control_blocks_excluded={} hash_table_buckets_excluded={} known_layout_capacity_under_one_gib={}",
        shape,
        packet.candidate.name(),
        packet.active_processes,
        packet.highest_pid_id,
        packet.allocated_segments,
        packet.segment_slots,
        packet.segment_slack_slots,
        packet.table_inline_bytes,
        packet.segment_index_bytes,
        packet.segment_bytes,
        packet.arrival_cell_bytes,
        packet.resident_index_bytes,
        packet.resident_body_bytes,
        packet.known_total_bytes,
        packet.known_bytes_per_active_ceil,
        packet.declared_object_allocations,
        packet.allocator_metadata_excluded,
        packet.arc_control_blocks_excluded,
        packet.hash_table_buckets_excluded,
        packet
            .known_layout_capacity_under_one_gib
            .map_or_else(|| "unknown".to_owned(), |value| value.to_string()),
    );
}

fn print_work(kind: &str, candidate: &str, workload: &str, work: AuthorityWork) {
    println!(
        "work kind={} candidate={} workload={} directory_lookups={} directory_shard_lookups={} resident_lookups={} generation_checks={} route_generation_checks={} shared_atomics={} shared_locks={} local_cache_line_touches={} remote_cache_line_touches={} pointer_hops={} record_pointer_moves={} record_bytes_copied={} stable_owner_accesses={} queue_operations={} wake_operations={} allocations={} deallocations={} post_migration_body_touches={} post_migration_queue_touches={} post_migration_heap_touches={} stale_route_repairs={} stale_route_rejections={} stale_pid_rejections={} admissions={} reclamations={}",
        kind,
        candidate,
        workload,
        work.directory_lookups,
        work.directory_shard_lookups,
        work.resident_lookups,
        work.generation_checks,
        work.route_generation_checks,
        work.shared_atomics,
        work.shared_locks,
        work.local_cache_line_touches,
        work.remote_cache_line_touches,
        work.pointer_hops,
        work.record_pointer_moves,
        work.record_bytes_copied,
        work.stable_owner_accesses,
        work.queue_operations,
        work.wake_operations,
        work.allocations,
        work.deallocations,
        work.post_migration_body_touches,
        work.post_migration_queue_touches,
        work.post_migration_heap_touches,
        work.stale_route_repairs,
        work.stale_route_rejections,
        work.stale_pid_rejections,
        work.admissions,
        work.reclamations,
    );
}
