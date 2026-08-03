//! Print the load-tolerant RA-1 address and lifecycle packets.

use dreamvm_term::address_tournament::{
    AddressCandidate, AddressTournament, current_representation_footprint, lifecycle_packet,
};

fn main() {
    let current = current_representation_footprint();
    println!(
        "current execution_word_bytes={} cons_payload_bytes={} boxed_payload_bytes={} tuple_element_store_bytes={} tuple_inline_slots={}",
        current.execution_word_bytes,
        current.cons_payload_bytes,
        current.boxed_payload_bytes,
        current.tuple_element_store_bytes,
        current.tuple_inline_slots
    );

    let tournament = AddressTournament::common_graph();
    for candidate in AddressCandidate::ALL {
        let packet = tournament.packet(candidate);
        let work = packet.access_work;
        let build = packet.build_work;
        let memory = packet.footprint;
        println!(
            "candidate={} checksum={} digest={} small_values={} storage_words={} heap_refs={} pointer_refs={} relative_refs={} classifications={} object_resolutions={} pointer_resolutions={} pointer_unclassified={} relative_resolutions={} base_selections={} bounds_validations={} word_loads={} pointer_loads={} relative_loads={} cons={} tuples={} word_bytes={} owner_inline_bytes={} context_bytes={} process_bytes={} literal_bytes={} fragment_bytes={} payload_bytes={} conserves={}",
            candidate.name(),
            packet.result.checksum,
            packet.result.ordered_digest,
            packet.result.small_values,
            build.storage_payload_words,
            build.heap_reference_words,
            build.pointer_reference_words,
            build.relative_reference_words,
            work.term_classifications,
            work.object_resolutions,
            work.pointer_resolutions,
            work.pointer_unclassified_resolutions,
            work.relative_resolutions,
            work.base_selections,
            work.bounds_validations,
            work.word_loads,
            work.pointer_word_loads,
            work.relative_word_loads,
            work.cons_projections,
            work.tuple_projections,
            memory.execution_word_bytes,
            memory.graph_owner_inline_bytes,
            memory.active_context_bytes,
            memory.process_storage_bytes,
            memory.literal_storage_bytes,
            memory.fragment_storage_bytes,
            memory.storage_payload_bytes,
            packet.conserves()
        );
    }

    for candidate in AddressCandidate::ALL {
        let packet = lifecycle_packet(candidate);
        let work = packet.work;
        let memory = packet.memory;
        println!(
            "lifecycle_candidate={} checksum={} digest={} detached_checksum={} detached_digest={} full_folds={} detached_folds={} relocations={} process_words_copied={} process_words_scanned={} relocation_refs={} relocation_rewritten={} relocation_preserved={} relocation_pointer_checks={} root_scanned={} root_rewritten={} root_preserved={} root_pointer_checks={} literal_retirements={} literal_words_scanned={} literal_words_evacuated={} literal_ref_rewritten={} literal_pointer_checks={} literal_relative_decodes={} fragment_detaches={} fragment_reattaches={} fragment_words_copied={} process_generation_validations={} literal_generation_validations={} fragment_state_validations={} fragment_attachment_validations={} stale_checks={} stale_rejections={} ticket_bytes={} detached_owner_bytes={} initial_live_bytes={} initial_retained_bytes={} initial_reserve_bytes={} retired_process_peak_bytes={} retired_literal_peak_bytes={} detached_fragment_peak_bytes={} peak_retained_bytes={} final_live_bytes={} final_retained_bytes={} final_reserve_bytes={} final_retired_bytes={} stale_outcomes={:?} conserves={}",
            candidate.name(),
            packet.values.initial.checksum,
            packet.values.initial.ordered_digest,
            packet.values.detached_fragment.checksum,
            packet.values.detached_fragment.ordered_digest,
            work.full_graph_folds,
            work.detached_fragment_folds,
            work.process_relocations,
            work.process_live_words_copied,
            work.process_words_scanned,
            work.relocation_references_scanned,
            work.relocation_references_rewritten,
            work.relocation_references_preserved,
            work.relocation_pointer_range_checks,
            work.root_slots_scanned,
            work.root_slots_rewritten,
            work.root_slots_preserved,
            work.root_pointer_range_checks,
            work.literal_generation_retirements,
            work.literal_words_scanned,
            work.literal_words_evacuated,
            work.literal_reference_slots_rewritten,
            work.literal_pointer_range_checks,
            work.literal_relative_decodes,
            work.fragment_detaches,
            work.fragment_reattaches,
            work.fragment_words_copied,
            work.process_generation_validations,
            work.literal_generation_validations,
            work.fragment_state_validations,
            work.fragment_attachment_validations,
            work.stale_owner_checks,
            work.stale_owner_rejections,
            memory.access_ticket_bytes,
            memory.detached_owner_inline_bytes,
            memory.initial_live_payload_bytes,
            memory.initial_retained_storage_bytes,
            memory.initial_process_reserve_bytes,
            memory.process_relocation_retired_peak_bytes,
            memory.literal_retirement_retired_peak_bytes,
            memory.detached_fragment_peak_bytes,
            memory.peak_retained_storage_bytes,
            memory.final_live_payload_bytes,
            memory.final_retained_storage_bytes,
            memory.final_process_reserve_bytes,
            memory.final_retired_storage_bytes,
            packet.stale_rejections,
            packet.conserves()
        );
    }
}
