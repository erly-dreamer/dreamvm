//! Print the load-tolerant RA-1 address packet.

use dreamvm_term::address_tournament::{
    AddressCandidate, AddressTournament, current_representation_footprint,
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
}
