//! Print the load-tolerant RA-2 fragment ownership and retained-slack packet.

use dreamvm_term::fragment_tournament::{
    ConstructionCandidate, DeliveryCandidate, MessageShape, construction_packet, delivery_packet,
    failed_builder_packet,
};

fn main() {
    for shape in MessageShape::ALL {
        for candidate in ConstructionCandidate::ALL {
            let packet = construction_packet(shape, candidate);
            let logical = packet.logical;
            let work = packet.work;
            let authority = packet.authority;
            let memory = packet.memory;
            let value = packet.value;
            let releases = packet.releases;
            println!(
                "kind=construction shape={} candidate={} nodes={} fields={} words={} internal_refs={} external_refs={} manifests={} aliases={} escaped_words={} sizing_nodes={} sizing_fields={} source_nodes={} source_fields={} seal_nodes={} seal_fields={} source_copy_passes={} source_words_copied={} allocations={} words_written={} temp_words={} seal_words_copied={} temp_handles={} offset_refs={} swizzles={} root_offsets={} manifest_records={} edges_validated={} mutable_unique={} unique_retired={} stale_checks={} stale_rejections={} live_bytes={} retained_bytes={} slack_bytes={} peak_bytes={} segments={} segment_metadata_bytes={} root_offset_bytes={} manifest_metadata_bytes={} owner_ticket_bytes={} equality_digest={} ordering_digest={} hash_digest={} formatting_digest={} format_bytes={} provenance_digest={} releases={} release_attempts={} duplicate_releases={} binary_releases={} resource_releases={} literal_releases={} flat_exact_words={} identity_words={} conserves={}",
                shape.name(),
                candidate.name(),
                logical.nodes,
                logical.fields,
                logical.words,
                logical.internal_references,
                logical.external_references,
                logical.manifest_entries,
                logical.alias_relations,
                logical.escaped_words,
                work.sizing_node_visits,
                work.sizing_field_visits,
                work.source_node_visits,
                work.source_field_visits,
                work.seal_node_visits,
                work.seal_field_visits,
                work.source_copy_passes,
                work.source_words_copied,
                work.payload_allocations,
                work.payload_words_written,
                work.temporary_words_retained,
                work.seal_words_copied,
                work.temporary_handles_written,
                work.offset_references_written,
                work.seal_swizzles,
                work.root_offsets_written,
                work.manifest_entries_recorded,
                work.directed_edges_validated,
                authority.mutable_to_unique,
                authority.unique_to_retired,
                authority.stale_owner_checks,
                authority.stale_owner_rejections,
                memory.live_payload_bytes,
                memory.retained_payload_bytes,
                memory.retained_slack_bytes,
                memory.peak_payload_bytes,
                memory.segment_count,
                memory.segment_metadata_bytes,
                memory.root_offset_bytes,
                memory.manifest_metadata_bytes,
                memory.owner_ticket_bytes,
                value.equality_digest,
                value.ordering_digest,
                value.hash_digest,
                value.formatting_digest,
                value.formatted_bytes,
                value.provenance_digest,
                releases.release_successes,
                releases.release_attempts,
                releases.duplicate_release_attempts,
                releases.binary_releases,
                releases.resource_releases,
                releases.literal_releases,
                packet.flat_word_identity_with_exact,
                packet.representation_independent_identity_words,
                packet.conserves()
            );
        }
    }

    for candidate in DeliveryCandidate::ALL {
        let packet = delivery_packet(candidate);
        let construction = packet.construction_work;
        let authority = packet.authority;
        let delivery = packet.delivery;
        let memory = packet.memory;
        let value = packet.escaped_after;
        let releases = packet.releases;
        println!(
            "kind=delivery candidate={} shape={} construction={} destination_vm={} source_copy_passes={} source_words_copied={} allocations={} seal_copies={} seal_swizzles={} envelope_allocations={} receiver_allocations={} receiver_copies={} receiver_swizzles={} fragments_attached={} attached_bytes={} segments_adopted={} segments_retired={} words_integrated={} manifests_transferred={} boundary_copy_words={} boundary_manifests={} mailbox_roots_removed={} escaped_subterms={} mutable_unique={} mutable_integrated={} unique_shared={} unique_attached={} shared_attached={} attached_integrated={} attached_retired={} integrated_retired={} stale_checks={} stale_rejections={} vm_checks={} vm_accepts={} vm_rejections={} shared_integration_rejections={} direct_accepts={} direct_sender_rejections={} direct_alias_rejections={} atomic_refcount_init={} atomic_refcount_increments={} atomic_refcount_decrements={} initial_live_bytes={} initial_retained_bytes={} initial_slack_bytes={} escaped_live_bytes={} escaped_retained_bytes={} escaped_slack_bytes={} final_receiver_bytes={} final_receiver_slack_bytes={} peak_bytes={} message_metadata_bytes={} process_metadata_bytes={} root_offset_bytes={} manifest_metadata_bytes={} equality_digest={} ordering_digest={} hash_digest={} formatting_digest={} provenance_digest={} aliases={} manifests={} releases={} release_attempts={} duplicate_releases={} live_releases={} dead_releases={} binary_releases={} resource_releases={} literal_releases={} sender_preserved={} conserves={}",
            candidate.name(),
            packet.shape.name(),
            packet.construction.name(),
            packet.destination_vm.0,
            construction.source_copy_passes,
            construction.source_words_copied,
            construction.payload_allocations,
            construction.seal_words_copied,
            construction.seal_swizzles,
            delivery.message_envelopes_allocated,
            delivery.receiver_allocations,
            delivery.receiver_words_copied,
            delivery.receiver_references_swizzled,
            delivery.fragments_attached,
            delivery.fragment_bytes_attached,
            delivery.segments_adopted,
            delivery.segments_retired,
            delivery.words_integrated,
            delivery.manifest_entries_transferred,
            delivery.boundary_copy_words,
            delivery.boundary_manifest_entries_acquired,
            delivery.mailbox_roots_removed,
            delivery.escaped_subterms_retained,
            authority.mutable_to_unique,
            authority.mutable_to_integrated,
            authority.unique_to_shared,
            authority.unique_to_attached,
            authority.shared_to_attached,
            authority.attached_to_integrated,
            authority.attached_to_retired,
            authority.integrated_to_retired,
            authority.stale_owner_checks,
            authority.stale_owner_rejections,
            authority.vm_checks,
            authority.vm_accepts,
            authority.vm_rejections,
            authority.shared_integration_rejections,
            authority.direct_construction_accepts,
            authority.direct_sender_rejections,
            authority.direct_alias_rejections,
            authority.atomic_refcount_initializations,
            authority.atomic_refcount_increments,
            authority.atomic_refcount_decrements,
            memory.initial_live_bytes,
            memory.initial_retained_bytes,
            memory.initial_slack_bytes,
            memory.escaped_live_bytes,
            memory.escaped_retained_bytes,
            memory.escaped_slack_bytes,
            memory.final_receiver_retained_bytes,
            memory.final_receiver_slack_bytes,
            memory.peak_retained_bytes,
            memory.message_metadata_bytes,
            memory.process_metadata_bytes,
            memory.root_offset_bytes,
            memory.manifest_metadata_bytes,
            value.equality_digest,
            value.ordering_digest,
            value.hash_digest,
            value.formatting_digest,
            value.provenance_digest,
            value.alias_relations,
            releases.manifest_entries,
            releases.release_successes,
            releases.release_attempts,
            releases.duplicate_release_attempts,
            releases.live_entry_releases,
            releases.dead_entry_releases,
            releases.binary_releases,
            releases.resource_releases,
            releases.literal_releases,
            packet.sender_observation_preserved,
            packet.conserves()
        );
    }

    let failure = failed_builder_packet();
    println!(
        "kind=failed_builder entries={} mutable_retired={} stale_checks={} stale_rejections={} releases={} release_attempts={} duplicate_releases={}",
        failure.entries_recorded,
        failure.authority.mutable_to_retired,
        failure.authority.stale_owner_checks,
        failure.authority.stale_owner_rejections,
        failure.releases.release_successes,
        failure.releases.release_attempts,
        failure.releases.duplicate_release_attempts,
    );
}
